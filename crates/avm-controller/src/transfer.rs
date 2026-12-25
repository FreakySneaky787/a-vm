// SPDX-License-Identifier: Apache-2.0

//! File transfer between the host and a guest (Phase 2 slice 5, ADR-0021).
//!
//! `guest.upload` copies a host file or directory into a guest and
//! `guest.download` copies one out. Both move one tar stream over the VM's
//! SSH channel: the guest runs GNU tar (Linux) or its own `tar.exe`
//! (bsdtar, Windows guests, slice 7, [`avm_guest::windows_upload_op`]), and
//! `avmd` writes or reads the stream itself ([`avm_guest::tar`]), so the host side needs no `tar` and
//! every path that lands on the host is checked here.
//!
//! The rules (ADR-0021, D5):
//! - Host paths are absolute and read or written on behalf of the caller.
//! - The target path becomes the copy: `dest` is the new file or directory.
//! - A download goes to a new path or into an empty directory; anything
//!   else needs `force`, which merges into a directory or replaces a file.
//!   A download that fails removes what it created.
//! - Symlinks and special files are skipped and reported, never followed;
//!   on the host, a symlink inside the target refuses the download.
//! - Uploads take `exclude` globs; there is no `.gitignore` handling.
//! - The audit log gets the counts, the bytes and the duration of a
//!   transfer that worked, and the error of one that failed (which may
//!   name a path); never file contents.

use std::fs;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, UNIX_EPOCH};

use avm_domain::GuestProfile;
use avm_guest::tar::{self, EntryKind};
use avm_guest::{
    GuestCommand, linux_download_command, linux_upload_command, split_guest_path,
    split_windows_guest_path, windows_download_op, windows_upload_op,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::Caller;
use crate::exec::GuestProcess;
use crate::guest::GuestTarget;
use crate::{Controller, ControllerError, Result, ssh_failure_reason, vm_target};

/// Default and longest timeout of a transfer.
pub const DEFAULT_TRANSFER_TIMEOUT_SECS: u32 = 3600;
pub const MAX_TRANSFER_TIMEOUT_SECS: u32 = 24 * 3600;
/// At most this many exclude patterns, each at most this long.
pub const MAX_EXCLUDES: usize = 64;
const MAX_PATTERN: usize = 256;
/// Skipped paths named in a result; the rest are only counted.
const MAX_SKIPPED_NAMED: usize = 20;
/// How often the caller hears about progress.
const PROGRESS_EVERY: Duration = Duration::from_secs(5);
/// The least time `ssh` gets to end after the stream is written.
const END_GRACE: Duration = Duration::from_millis(if cfg!(test) { 300 } else { 10_000 });
/// Guest stderr kept for error messages.
const MAX_STDERR: usize = 64 << 10;

/// `guest.upload` parameters.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuestUpload {
    pub vm: String,
    /// Absolute host path of a file or directory.
    pub source: PathBuf,
    /// Guest path the copy gets; relative to the account's home unless
    /// absolute. Its parent directories are created.
    pub dest: String,
    /// Globs of paths to leave out (see [`glob_match`]).
    #[serde(default)]
    pub exclude: Vec<String>,
    #[serde(default)]
    pub timeout_secs: Option<u32>,
}

/// `guest.download` parameters.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuestDownload {
    pub vm: String,
    /// Guest path of a file or directory.
    pub source: String,
    /// Absolute host path the copy gets. Its parent must exist.
    pub dest: PathBuf,
    /// Merge into a non-empty directory or replace a file.
    #[serde(default)]
    pub force: bool,
    #[serde(default)]
    pub timeout_secs: Option<u32>,
}

/// How a transfer went.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TransferResult {
    pub vm_id: String,
    /// `file` or `directory`.
    pub kind: &'static str,
    pub files: u64,
    pub directories: u64,
    pub bytes: u64,
    /// Symlinks and special files that were left out (or excluded files,
    /// for uploads, which are not listed).
    pub skipped: u64,
    /// The first skipped paths, relative to the source.
    pub skipped_paths: Vec<String>,
    pub excluded: u64,
    pub seconds: f64,
    /// For an upload, what [`write_tar`] says about what was sent.
    #[serde(skip)]
    pub(crate) content_sha256: Option<String>,
}

/// Progress for a caller; returning `false` from the callback means the
/// caller is gone and the transfer is ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransferProgress {
    pub bytes: u64,
    pub files: u64,
    pub seconds: u64,
}

/// Matches a relative `/`-separated path against an exclude glob. `*` and
/// `?` stay within one component; a component that is exactly `**` spans
/// any number of components, including none (elsewhere `**` is a `*`). A
/// pattern without `/` matches any single component (so `target` and
/// `*.o` work at every depth); one with `/` matches from the source root.
/// The time is linear in the pattern and the path: no backtracking.
pub fn glob_match(pattern: &str, path: &str) -> bool {
    let pattern = pattern.trim_start_matches("./").trim_end_matches('/');
    if pattern.contains('/') {
        let pattern: Vec<&str> = pattern.split('/').collect();
        let path: Vec<&str> = path.split('/').collect();
        components_match(&pattern, &path)
    } else {
        path.split('/').any(|c| component_match(pattern, c))
    }
}

/// Whether the pattern components match the path components, one by one
/// except `**`. `reach[j]`: the pattern so far matches the first `j` path
/// components.
fn components_match(pattern: &[&str], path: &[&str]) -> bool {
    let mut reach = vec![false; path.len() + 1];
    reach[0] = true;
    for part in pattern {
        let mut next = vec![false; path.len() + 1];
        if *part == "**" {
            let mut any = false;
            for (j, r) in reach.iter().enumerate() {
                any |= *r;
                next[j] = any;
            }
        } else {
            for (j, c) in path.iter().enumerate() {
                next[j + 1] = reach[j] && component_match(part, c);
            }
        }
        reach = next;
    }
    reach[path.len()]
}

/// One component against one pattern component: `*` is any run of
/// characters, `?` one character. Greedy with a single backtrack point,
/// so a pattern of many `*` cannot take exponential time.
fn component_match(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let s: Vec<char> = name.chars().collect();
    let (mut pi, mut si) = (0, 0);
    // The last `*` seen, and where in `s` its match would grow next.
    let mut star: Option<(usize, usize)> = None;
    while si < s.len() {
        if pi < p.len() && p[pi] == '*' {
            star = Some((pi, si));
            pi += 1;
        } else if pi < p.len() && (p[pi] == '?' || p[pi] == s[si]) {
            pi += 1;
            si += 1;
        } else if let Some((sp, ss)) = star {
            pi = sp + 1;
            si = ss + 1;
            star = Some((sp, ss + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

pub(crate) fn check_timeout(t: Option<u32>) -> Result<Duration> {
    let t = t.unwrap_or(DEFAULT_TRANSFER_TIMEOUT_SECS);
    if t == 0 || t > MAX_TRANSFER_TIMEOUT_SECS {
        return Err(ControllerError::invalid(format!(
            "timeout_secs must be 1 to {MAX_TRANSFER_TIMEOUT_SECS}"
        )));
    }
    Ok(Duration::from_secs(t.into()))
}

fn absolute(p: &Path, what: &str) -> Result<()> {
    if p.is_absolute() {
        Ok(())
    } else {
        Err(ControllerError::invalid(format!(
            "{what} {} must be an absolute host path",
            p.display()
        )))
    }
}

fn mtime_of(m: &fs::Metadata) -> u64 {
    m.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

#[cfg(unix)]
fn mode_of(m: &fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    m.permissions().mode() & 0o7777
}

/// Windows has no mode bits: files are not executable in the guest.
#[cfg(not(unix))]
fn mode_of(m: &fs::Metadata) -> u32 {
    if m.is_dir() { 0o755 } else { 0o644 }
}

/// One entry of an upload, relative to the source's parent.
#[derive(Debug)]
pub(crate) struct Planned {
    pub(crate) path: String,
    host: PathBuf,
    dir: bool,
    pub(crate) size: u64,
    mode: u32,
    mtime: u64,
}

#[derive(Debug, Default)]
pub(crate) struct UploadPlan {
    pub(crate) entries: Vec<Planned>,
    files: u64,
    dirs: u64,
    pub(crate) bytes: u64,
    skipped: u64,
    skipped_paths: Vec<String>,
    excluded: u64,
}

impl UploadPlan {
    fn skip(&mut self, rel: &str) {
        self.skipped += 1;
        if self.skipped_paths.len() < MAX_SKIPPED_NAMED {
            self.skipped_paths.push(rel.to_owned());
        }
    }

    /// `content` is the digest that [`write_tar`] returned.
    pub(crate) fn into_result(
        self,
        vm_id: String,
        content: String,
        seconds: f64,
    ) -> TransferResult {
        TransferResult {
            content_sha256: Some(content),
            vm_id,
            kind: if self.dirs > 0 { "directory" } else { "file" },
            files: self.files,
            directories: self.dirs,
            bytes: self.bytes,
            skipped: self.skipped,
            skipped_paths: self.skipped_paths,
            excluded: self.excluded,
            seconds,
        }
    }
}

/// Checks what does not depend on the guest: the timeout, the source and
/// the exclude patterns.
pub(crate) fn check_upload(req: &GuestUpload) -> Result<Duration> {
    let timeout = check_timeout(req.timeout_secs)?;
    absolute(&req.source, "source")?;
    if req.exclude.len() > MAX_EXCLUDES
        || req
            .exclude
            .iter()
            .any(|p| p.is_empty() || p.len() > MAX_PATTERN)
    {
        return Err(ControllerError::invalid(format!(
            "at most {MAX_EXCLUDES} exclude patterns of 1 to {MAX_PATTERN} bytes"
        )));
    }
    Ok(timeout)
}

/// Walks the upload source without following symlinks. Entry names start
/// with `name`, the last component of the guest target.
pub(crate) fn plan_upload(source: &Path, name: &str, exclude: &[String]) -> Result<UploadPlan> {
    let meta = fs::symlink_metadata(source)
        .map_err(|e| ControllerError::invalid(format!("cannot read {}: {e}", source.display())))?;
    let mut plan = UploadPlan::default();
    if meta.is_file() {
        plan.files = 1;
        plan.bytes = meta.len();
        plan.entries.push(Planned {
            path: name.to_owned(),
            host: source.to_owned(),
            dir: false,
            size: meta.len(),
            mode: mode_of(&meta),
            mtime: mtime_of(&meta),
        });
        return Ok(plan);
    }
    if !meta.is_dir() {
        return Err(ControllerError::invalid(format!(
            "{} is not a regular file or a directory",
            source.display()
        )));
    }
    plan.dirs = 1;
    plan.entries.push(Planned {
        path: name.to_owned(),
        host: source.to_owned(),
        dir: true,
        size: 0,
        mode: mode_of(&meta),
        mtime: mtime_of(&meta),
    });
    walk(source, "", name, exclude, &mut plan)?;
    Ok(plan)
}

fn walk(
    dir: &Path,
    rel: &str,
    name: &str,
    exclude: &[String],
    plan: &mut UploadPlan,
) -> Result<()> {
    let read =
        |e: io::Error| ControllerError::invalid(format!("cannot read {}: {e}", dir.display()));
    let mut children: Vec<_> = fs::read_dir(dir)
        .map_err(read)?
        .collect::<io::Result<Vec<_>>>()
        .map_err(read)?;
    children.sort_by_key(|c| c.file_name());
    for child in children {
        let file_name = child.file_name();
        let Some(file_name) = file_name.to_str() else {
            return Err(ControllerError::invalid(format!(
                "{}: a name that is not UTF-8 cannot be uploaded",
                child.path().display()
            )));
        };
        let child_rel = if rel.is_empty() {
            file_name.to_owned()
        } else {
            format!("{rel}/{file_name}")
        };
        if tar::check_relative(&child_rel).is_err() {
            plan.skip(&child_rel);
            continue;
        }
        if exclude.iter().any(|p| glob_match(p, &child_rel)) {
            plan.excluded += 1;
            continue;
        }
        let meta = fs::symlink_metadata(child.path()).map_err(read)?;
        let entry = Planned {
            path: format!("{name}/{child_rel}"),
            host: child.path(),
            dir: meta.is_dir(),
            size: if meta.is_file() { meta.len() } else { 0 },
            mode: mode_of(&meta),
            mtime: mtime_of(&meta),
        };
        if meta.is_dir() {
            plan.dirs += 1;
            plan.entries.push(entry);
            walk(&child.path(), &child_rel, name, exclude, plan)?;
        } else if meta.is_file() {
            plan.files += 1;
            plan.bytes += meta.len();
            plan.entries.push(entry);
        } else {
            plan.skip(&child_rel);
        }
    }
    Ok(())
}

/// Counts the bytes that pass.
struct Counting<T> {
    inner: T,
    bytes: Arc<AtomicU64>,
}

impl<T: Write> Write for Counting<T> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.bytes.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl<T: Read> Read for Counting<T> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.bytes.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

/// What the stream worker reports while it runs.
#[derive(Default)]
struct Counters {
    bytes: Arc<AtomicU64>,
    files: Arc<AtomicU64>,
}

/// Where a download goes and what it found.
pub(crate) struct Extract {
    dest: PathBuf,
    /// The last component of the guest source; every entry starts with it.
    name: String,
    existed: bool,
    force: bool,
    kind: Option<EntryKind>,
    files: u64,
    dirs: u64,
    bytes: u64,
    skipped: u64,
    skipped_paths: Vec<String>,
}

fn host_error(path: &Path, e: impl std::fmt::Display) -> String {
    format!("{}: {e}", path.display())
}

impl Extract {
    /// `existed` as [`check_download_dest`] found it.
    pub(crate) fn new(dest: &Path, name: String, existed: bool, force: bool) -> Extract {
        Extract {
            dest: dest.to_path_buf(),
            name,
            existed,
            force,
            kind: None,
            files: 0,
            dirs: 0,
            bytes: 0,
            skipped: 0,
            skipped_paths: Vec::new(),
        }
    }

    /// Unpacks a whole tar stream; `on_entry` hears about each entry.
    pub(crate) fn unpack<R: Read>(
        &mut self,
        input: R,
        on_entry: &mut dyn FnMut(&Extract),
    ) -> WorkerResult<()> {
        // Errors of the extraction are the host's; the reader's own are
        // the stream's.
        let mut on_host = false;
        let read = tar::Reader::new(input).for_each(&mut |e, data| {
            self.entry(e, data).inspect_err(|_| on_host = true)?;
            on_entry(self);
            Ok(())
        });
        match read {
            Err(e) if on_host => Err(WorkerError::Host(e)),
            Err(e) => Err(WorkerError::Stream(e)),
            Ok(_) if self.kind.is_none() => {
                Err(WorkerError::Stream("the guest sent an empty stream".into()))
            }
            Ok(_) => Ok(()),
        }
    }

    pub(crate) fn into_result(self, vm_id: String, seconds: f64) -> TransferResult {
        TransferResult {
            content_sha256: None,
            vm_id,
            kind: if self.kind == Some(EntryKind::Dir) {
                "directory"
            } else {
                "file"
            },
            files: self.files,
            directories: self.dirs,
            bytes: self.bytes,
            skipped: self.skipped,
            skipped_paths: self.skipped_paths,
            excluded: 0,
            seconds,
        }
    }

    /// Creates `dir` (inside `dest`) and its missing parents, refusing any
    /// existing component that is a symlink or not a directory.
    fn ensure_dir(&self, rel: &str) -> std::result::Result<PathBuf, String> {
        let mut path = self.dest.clone();
        for part in std::iter::once("").chain(rel.split('/').filter(|p| !p.is_empty())) {
            if !part.is_empty() {
                path.push(part);
            }
            match fs::symlink_metadata(&path) {
                Ok(m) if m.file_type().is_symlink() => {
                    return Err(host_error(
                        &path,
                        "is a symlink; refusing to write through it",
                    ));
                }
                Ok(m) if m.is_dir() => {}
                Ok(_) => return Err(host_error(&path, "exists and is not a directory")),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    fs::create_dir(&path).map_err(|e| host_error(&path, e))?;
                }
                Err(e) => return Err(host_error(&path, e)),
            }
        }
        Ok(path)
    }

    fn entry(&mut self, e: &tar::Entry, data: &mut dyn Read) -> std::result::Result<(), String> {
        // `name` or `name/rest`; nothing else belongs to this download.
        let rest = if e.path == self.name {
            ""
        } else if let Some(rest) = e.path.strip_prefix(&format!("{}/", self.name)) {
            rest
        } else {
            return Err(format!(
                "unexpected path {:?} in the guest's stream",
                e.path
            ));
        };
        if rest.is_empty() {
            if self.kind.is_some() {
                return Err("the guest's stream names its root twice".into());
            }
            self.kind = Some(e.kind);
            self.check_target(e.kind)?;
        } else if self.kind != Some(EntryKind::Dir) {
            return Err("the guest's stream does not start with its root".into());
        }
        match e.kind {
            EntryKind::Dir => {
                self.ensure_dir(rest)?;
                self.dirs += 1;
            }
            EntryKind::File => {
                let (parent, file) = match rest.rsplit_once('/') {
                    Some((p, f)) => (p, Some(f)),
                    None if rest.is_empty() => ("", None),
                    None => ("", Some(rest)),
                };
                let path = match file {
                    // The source is a file: `dest` itself.
                    None => self.dest.clone(),
                    Some(f) => self.ensure_dir(parent)?.join(f),
                };
                write_file(&path, e, data)?;
                self.files += 1;
                self.bytes += e.size;
            }
            EntryKind::Other => {
                self.skipped += 1;
                if self.skipped_paths.len() < MAX_SKIPPED_NAMED {
                    self.skipped_paths.push(if rest.is_empty() {
                        self.name.clone()
                    } else {
                        rest.to_owned()
                    });
                }
                if rest.is_empty() {
                    return Err(format!(
                        "the guest path is not a regular file or a directory ({:?})",
                        self.name
                    ));
                }
            }
        }
        Ok(())
    }

    /// The first entry decides whether `dest` may take it.
    fn check_target(&self, kind: EntryKind) -> std::result::Result<(), String> {
        if !self.existed {
            return Ok(());
        }
        let meta = fs::symlink_metadata(&self.dest).map_err(|e| host_error(&self.dest, e))?;
        match kind {
            EntryKind::Dir if meta.is_dir() => Ok(()),
            EntryKind::File if meta.is_file() && self.force => Ok(()),
            EntryKind::File if meta.is_file() => {
                Err(host_error(&self.dest, "exists; pass force to replace it"))
            }
            EntryKind::File => Err(host_error(
                &self.dest,
                "is a directory, but the guest path is a file",
            )),
            _ => Err(host_error(
                &self.dest,
                "is a file, but the guest path is a directory",
            )),
        }
    }
}

fn write_file(path: &Path, e: &tar::Entry, data: &mut dyn Read) -> std::result::Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => {
            return Err(host_error(
                path,
                "is a symlink; refusing to write through it",
            ));
        }
        Ok(m) if m.is_dir() => return Err(host_error(path, "is a directory")),
        _ => {}
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(e.mode & 0o777);
    }
    let file = options.open(path).map_err(|err| host_error(path, err))?;
    let mut out = BufWriter::with_capacity(256 << 10, file);
    io::copy(data, &mut out).map_err(|err| host_error(path, err))?;
    let file = out
        .into_inner()
        .map_err(|err| host_error(path, err.error()))?;
    let _ = file.set_modified(UNIX_EPOCH + Duration::from_secs(e.mtime));
    Ok(())
}

/// The error of a failed download, after removing what it created.
pub(crate) fn discard_partial(dest: &Path, existed: bool, e: String) -> ControllerError {
    let e = if existed {
        format!("{e}; {} may hold a partial copy", dest.display())
    } else {
        // Remove only what this download created.
        let removed = match fs::symlink_metadata(dest) {
            Ok(m) if m.is_dir() => fs::remove_dir_all(dest),
            Ok(_) => fs::remove_file(dest),
            Err(_) => Ok(()),
        };
        match removed {
            Ok(()) => e,
            Err(r) => format!(
                "{e}; the partial copy {} could not be removed: {r}",
                dest.display()
            ),
        }
    };
    ControllerError::Failed(e)
}

/// The state of `dest` before a download.
pub(crate) fn check_download_dest(dest: &Path, force: bool) -> Result<bool> {
    absolute(dest, "dest")?;
    match fs::symlink_metadata(dest) {
        Ok(m) if m.file_type().is_symlink() => Err(ControllerError::invalid(format!(
            "{} is a symlink; give the real path",
            dest.display()
        ))),
        Ok(m) if m.is_dir() => {
            let empty = fs::read_dir(dest)
                .map_err(|e| ControllerError::invalid(host_error(dest, e)))?
                .next()
                .is_none();
            if empty || force {
                Ok(true)
            } else {
                Err(ControllerError::invalid(format!(
                    "{} is not empty; pass force to merge into it",
                    dest.display()
                )))
            }
        }
        Ok(_) if force => Ok(true),
        Ok(_) => Err(ControllerError::invalid(format!(
            "{} exists; pass force to replace it",
            dest.display()
        ))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if dest.parent().is_some_and(Path::is_dir) {
                Ok(false)
            } else {
                Err(ControllerError::invalid(format!(
                    "the parent directory of {} does not exist",
                    dest.display()
                )))
            }
        }
        Err(e) => Err(ControllerError::invalid(host_error(dest, e))),
    }
}

/// Why a transfer's stream worker stopped.
#[derive(Debug)]
pub(crate) enum WorkerError {
    /// On the host: a file that cannot be read or written, a symlink in
    /// the target, a file that changed while it was sent. This is the
    /// reason, whatever the guest's side says afterwards.
    Host(String),
    /// The stream to or from the guest broke or was damaged. The guest's
    /// exit code and stderr usually say why, so they come first.
    Stream(String),
}

impl WorkerError {
    pub(crate) fn into_message(self) -> String {
        match self {
            WorkerError::Host(e) | WorkerError::Stream(e) => e,
        }
    }
}

pub(crate) type WorkerResult<T> = std::result::Result<T, WorkerError>;

/// A host file being sent; remembers whether reading it failed, so that a
/// read error is told apart from a write error into the session.
struct HostFile<'a, R> {
    inner: R,
    failed: bool,
    /// Gets what was read, too.
    digest: Option<&'a mut Sha256>,
}

impl<R: Read> Read for HostFile<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf).inspect_err(|_| self.failed = true)?;
        if let Some(digest) = &mut self.digest {
            digest.update(&buf[..n]);
        }
        Ok(n)
    }
}

/// Whether an entry is Git's own: every checkout of a commit has other
/// files there.
fn is_git(path: &str) -> bool {
    path.split('/').any(|part| part == ".git")
}

/// Writes the planned entries as a tar stream to `out`. Also returns the
/// SHA-256 of what was sent (hex): the names, modes and contents, without
/// the times and Git's own files, so that two runs on the same project can
/// be told from runs on a changed one (ADR-0040).
pub(crate) fn write_tar<W: Write>(
    entries: &[Planned],
    out: W,
    on_file: &mut dyn FnMut(),
) -> WorkerResult<(W, String)> {
    let mut w = tar::Writer::new(out);
    let mut sent = Sha256::new();
    let send = |e: io::Error| WorkerError::Stream(format!("sending to the guest failed: {e}"));
    for e in entries {
        let counts = !is_git(&e.path);
        if counts {
            let kind = if e.dir { "dir" } else { "file" };
            // Lengths first: no two trees give the same bytes.
            sent.update(format!("{kind} {:o} {} {}\n", e.mode, e.size, e.path.len()));
            sent.update(&e.path);
        }
        if e.dir {
            w.dir(&e.path, e.mode, e.mtime).map_err(send)?;
        } else {
            let f = fs::File::open(&e.host)
                .map_err(|err| WorkerError::Host(host_error(&e.host, err)))?;
            let mut data = HostFile {
                inner: BufReader::new(f),
                failed: false,
                digest: counts.then_some(&mut sent),
            };
            if let Err(err) = w.file(&e.path, e.mode, e.mtime, e.size, &mut data) {
                // A short file is reported by the writer itself.
                return Err(
                    if data.failed || err.kind() == io::ErrorKind::UnexpectedEof {
                        WorkerError::Host(host_error(&e.host, err))
                    } else {
                        send(err)
                    },
                );
            }
            on_file();
        }
    }
    let out = w.finish().map_err(send)?;
    Ok((out, hex(&sent.finalize())))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Runs `worker` against a started session and watches the timeout and
/// the caller. Returns the worker's result, or why the session failed. A
/// host-side error of the worker ends the session at once and is the
/// error: the guest's tar only fails because its stream was cut.
fn supervise<T: Send + 'static>(
    mut process: Box<dyn GuestProcess>,
    worker: std::thread::JoinHandle<WorkerResult<T>>,
    stderr: std::thread::JoinHandle<Vec<u8>>,
    counters: &Counters,
    timeout: Duration,
    on_progress: &mut dyn FnMut(TransferProgress) -> bool,
    user: &str,
) -> std::result::Result<T, String> {
    let started = Instant::now();
    let mut last = Instant::now();
    let mut ended: Option<&str> = None;
    while !worker.is_finished() {
        std::thread::sleep(Duration::from_millis(50));
        if started.elapsed() >= timeout {
            ended = Some("timed out");
        } else if last.elapsed() >= PROGRESS_EVERY {
            last = Instant::now();
            let alive = on_progress(TransferProgress {
                bytes: counters.bytes.load(Ordering::Relaxed),
                files: counters.files.load(Ordering::Relaxed),
                seconds: started.elapsed().as_secs(),
            });
            if !alive {
                ended = Some("ended: the caller went away");
            }
        }
        if ended.is_some() {
            process.kill();
            break;
        }
    }
    let worked = worker
        .join()
        .unwrap_or_else(|_| Err(WorkerError::Host("the transfer thread panicked".into())));
    if ended.is_none()
        && let Err(WorkerError::Host(_)) = &worked
    {
        process.kill();
        let _ = stderr.join();
        return worked.map_err(WorkerError::into_message);
    }
    // The stream is written, but the guest may still be reading it: a small
    // upload fits into the pipes before the guest's tar even started (a
    // Windows guest right after boot takes several seconds to start
    // PowerShell). So the session gets the rest of the transfer's time, at
    // least END_GRACE, and the caller can still end it.
    let deadline = (started + timeout).max(Instant::now() + END_GRACE);
    let code = if ended.is_some() {
        None
    } else {
        loop {
            match process.try_wait()? {
                Some(code) => break code,
                None if Instant::now() >= deadline => {
                    ended = Some("timed out");
                    process.kill();
                    break None;
                }
                None => {
                    std::thread::sleep(Duration::from_millis(10));
                    if last.elapsed() >= PROGRESS_EVERY {
                        last = Instant::now();
                        let alive = on_progress(TransferProgress {
                            bytes: counters.bytes.load(Ordering::Relaxed),
                            files: counters.files.load(Ordering::Relaxed),
                            seconds: started.elapsed().as_secs(),
                        });
                        if !alive {
                            ended = Some("ended: the caller went away");
                            process.kill();
                            break None;
                        }
                    }
                }
            }
        }
    };
    let err = stderr.join().unwrap_or_default();
    let err = String::from_utf8_lossy(&err);
    if let Some(why) = ended {
        return Err(format!(
            "the transfer {why} after {} s",
            started.elapsed().as_secs()
        ));
    }
    if code == Some(255) {
        return Err(ssh_failure_reason(&err, user));
    }
    if code != Some(0) {
        // The guest's tar says why, e.g. a missing path or no permission.
        let text = err.trim();
        let code = code.map_or("killed".to_owned(), |c| format!("exit code {c}"));
        return Err(if text.is_empty() {
            format!("the guest's tar failed ({code})")
        } else {
            format!("the guest's tar failed ({code}): {text}")
        });
    }
    worked.map_err(WorkerError::into_message)
}

fn stderr_reader(mut pipe: Box<dyn Read + Send>) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut kept = Vec::new();
        let mut buf = [0u8; 8192];
        while let Ok(n) = pipe.read(&mut buf) {
            if n == 0 {
                break;
            }
            let room = MAX_STDERR.saturating_sub(kept.len());
            kept.extend_from_slice(&buf[..n.min(room)]);
        }
        kept
    })
}

/// The input of a guest session.
type SessionInput = Box<dyn Write + Send>;

impl Controller {
    /// The VM's SSH target for a transfer, and the guest path split into
    /// parent and name by the guest's rules.
    fn transfer_target(
        &self,
        vm: &str,
        guest_path: &str,
        actor: crate::Actor<'_>,
    ) -> Result<(String, GuestTarget, String, String)> {
        let (vm_id, _, target, _) = self.guest_target(vm, Some(actor))?;
        let split = if target.profile == GuestProfile::Windows {
            split_windows_guest_path(guest_path)
        } else {
            split_guest_path(guest_path)
        };
        let (parent, name) = split.map_err(ControllerError::invalid)?;
        Ok((vm_id, target, parent, name))
    }

    /// Starts a transfer's guest command. With a `header` (Windows guests),
    /// writes it first and returns the input; without one, returns the
    /// input untouched, if any.
    fn start_transfer(
        &self,
        target: &GuestTarget,
        command: &GuestCommand,
        header: Option<Vec<u8>>,
    ) -> Result<(Box<dyn GuestProcess>, Option<SessionInput>)> {
        let mut process = self
            .channel
            .spawn(target, command)
            .map_err(ControllerError::Failed)?;
        let mut input = process.take_input();
        if let Some(header) = header {
            let sent = match input.as_mut() {
                Some(w) => w.write_all(&header).and_then(|()| w.flush()),
                None => Err(io::Error::other("the SSH session has no input")),
            };
            if let Err(e) = sent {
                process.kill();
                return Err(ControllerError::Failed(format!(
                    "cannot send the transfer command to the guest: {e}"
                )));
            }
        }
        Ok((process, input))
    }

    pub(crate) fn audit_transfer(
        &self,
        client: &Caller,
        action: &str,
        vm_id: Option<&str>,
        outcome: &Result<TransferResult>,
    ) -> Result<()> {
        let target = vm_id.and_then(vm_target);
        match outcome {
            Ok(r) => {
                let detail = format!(
                    "{}: {} file(s), {} director{}, {} byte(s), {} skipped, {} excluded, {:.1} s",
                    r.kind,
                    r.files,
                    r.directories,
                    if r.directories == 1 { "y" } else { "ies" },
                    r.bytes,
                    r.skipped,
                    r.excluded,
                    r.seconds
                );
                self.audit_result(client, action, target, Ok(()), Some(detail))
            }
            Err(e) => self.audit_result(client, action, target, Err(e), None),
        }
    }

    /// Copies a host file or directory into a guest (`guest.upload`).
    pub fn upload_to_guest(
        &self,
        client: &Caller,
        req: &GuestUpload,
        on_progress: &mut dyn FnMut(TransferProgress) -> bool,
    ) -> Result<TransferResult> {
        match self.host_path(client, &req.source, "the upload source") {
            Ok(source) => {
                let req = GuestUpload {
                    source,
                    ..req.clone()
                };
                self.upload_as(client, crate::Actor::Client, &req, on_progress)
            }
            Err(e) => {
                let refused = Err(e);
                self.audit_transfer(client, "guest.upload", None, &refused)?;
                refused
            }
        }
    }

    /// [`Controller::upload_to_guest`] on behalf of `actor`.
    pub(crate) fn upload_as(
        &self,
        client: &Caller,
        actor: crate::Actor<'_>,
        req: &GuestUpload,
        on_progress: &mut dyn FnMut(TransferProgress) -> bool,
    ) -> Result<TransferResult> {
        let mut vm_id = None;
        let outcome = self.run_upload(req, actor, &mut vm_id, on_progress);
        self.audit_transfer(client, "guest.upload", vm_id.as_deref(), &outcome)?;
        outcome
    }

    fn run_upload(
        &self,
        req: &GuestUpload,
        actor: crate::Actor<'_>,
        vm_id_out: &mut Option<String>,
        on_progress: &mut dyn FnMut(TransferProgress) -> bool,
    ) -> Result<TransferResult> {
        let timeout = check_upload(req)?;
        let (vm_id, target, parent, name) = self.transfer_target(&req.vm, &req.dest, actor)?;
        *vm_id_out = Some(vm_id.clone());
        let mut plan = plan_upload(&req.source, &name, &req.exclude)?;
        let (command, header) = if target.profile == GuestProfile::Windows {
            let op = windows_upload_op(&parent);
            (op.command, Some(op.header))
        } else {
            (linux_upload_command(&parent), None)
        };
        let started = Instant::now();
        let (mut process, input) = self.start_transfer(&target, &command, header)?;
        let input =
            input.ok_or_else(|| ControllerError::Failed("the SSH session has no input".into()))?;
        let (stdout, stderr) = process.take_output();
        std::thread::spawn(move || io::copy(&mut { stdout }, &mut io::sink()));
        let stderr = stderr_reader(stderr);
        let counters = Counters::default();
        let (bytes, files) = (Arc::clone(&counters.bytes), Arc::clone(&counters.files));
        let entries = std::mem::take(&mut plan.entries);
        let worker = std::thread::spawn(move || -> WorkerResult<String> {
            let out = BufWriter::with_capacity(
                256 << 10,
                Counting {
                    inner: input,
                    bytes,
                },
            );
            // Dropping the writer closes the guest's stdin: tar finishes.
            let (_, content) = write_tar(&entries, out, &mut || {
                files.fetch_add(1, Ordering::Relaxed);
            })?;
            Ok(content)
        });
        let content = supervise(
            process,
            worker,
            stderr,
            &counters,
            timeout,
            on_progress,
            &target.user,
        )
        .map_err(ControllerError::Failed)?;
        Ok(plan.into_result(vm_id, content, started.elapsed().as_secs_f64()))
    }

    /// Copies a guest file or directory to the host (`guest.download`).
    pub fn download_from_guest(
        &self,
        client: &Caller,
        req: &GuestDownload,
        on_progress: &mut dyn FnMut(TransferProgress) -> bool,
    ) -> Result<TransferResult> {
        match self.host_path(client, &req.dest, "the download destination") {
            Ok(dest) => {
                let req = GuestDownload {
                    dest,
                    ..req.clone()
                };
                self.download_as(client, crate::Actor::Client, &req, on_progress)
            }
            Err(e) => {
                let refused = Err(e);
                self.audit_transfer(client, "guest.download", None, &refused)?;
                refused
            }
        }
    }

    /// [`Controller::download_from_guest`] on behalf of `actor`.
    pub(crate) fn download_as(
        &self,
        client: &Caller,
        actor: crate::Actor<'_>,
        req: &GuestDownload,
        on_progress: &mut dyn FnMut(TransferProgress) -> bool,
    ) -> Result<TransferResult> {
        let mut vm_id = None;
        let outcome = self.run_download(req, actor, &mut vm_id, on_progress);
        self.audit_transfer(client, "guest.download", vm_id.as_deref(), &outcome)?;
        outcome
    }

    fn run_download(
        &self,
        req: &GuestDownload,
        actor: crate::Actor<'_>,
        vm_id_out: &mut Option<String>,
        on_progress: &mut dyn FnMut(TransferProgress) -> bool,
    ) -> Result<TransferResult> {
        let timeout = check_timeout(req.timeout_secs)?;
        let (vm_id, target, parent, name) = self.transfer_target(&req.vm, &req.source, actor)?;
        *vm_id_out = Some(vm_id.clone());
        let existed = check_download_dest(&req.dest, req.force)?;
        let (command, header) = if target.profile == GuestProfile::Windows {
            let op = windows_download_op(&parent, &name);
            (op.command, Some(op.header))
        } else {
            (linux_download_command(&parent, &name), None)
        };
        let started = Instant::now();
        // A download sends nothing after the header: closing the input
        // ends nothing in the guest.
        let (mut process, _) = self.start_transfer(&target, &command, header)?;
        let (stdout, stderr) = process.take_output();
        let stderr = stderr_reader(stderr);
        let counters = Counters::default();
        let (bytes, files) = (Arc::clone(&counters.bytes), Arc::clone(&counters.files));
        let mut extract = Extract::new(&req.dest, name, existed, req.force);
        let worker = std::thread::spawn(move || -> WorkerResult<Extract> {
            let mut input = BufReader::with_capacity(
                256 << 10,
                Counting {
                    inner: stdout,
                    bytes,
                },
            );
            let unpacked = extract.unpack(&mut input, &mut |x| {
                files.store(x.files, Ordering::Relaxed);
            });
            if unpacked.is_err() {
                return unpacked.map(|()| extract);
            }
            // GNU tar pads its output to a whole record after the end
            // marker; read it so the guest's tar is not cut off.
            let _ = io::copy(&mut input, &mut io::sink());
            Ok(extract)
        });
        let done = supervise(
            process,
            worker,
            stderr,
            &counters,
            timeout,
            on_progress,
            &target.user,
        );
        let extract = done.map_err(|e| discard_partial(&req.dest, existed, e))?;
        Ok(extract.into_result(vm_id, started.elapsed().as_secs_f64()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs_match_components_and_paths() {
        assert!(glob_match("target", "target"));
        assert!(glob_match("target", "crates/a/target"));
        assert!(glob_match("target", "crates/a/target/x"));
        assert!(glob_match("*.o", "src/main.o"));
        assert!(!glob_match("*.o", "src/main.oo"));
        assert!(glob_match("?.txt", "a.txt"));
        assert!(!glob_match("?.txt", "ab.txt"));
        assert!(glob_match("src/*.rs", "src/lib.rs"));
        assert!(!glob_match("src/*.rs", "src/a/lib.rs"));
        assert!(!glob_match("src/*.rs", "x/src/lib.rs"));
        assert!(glob_match("src/**/*.rs", "src/lib.rs"));
        assert!(glob_match("src/**/*.rs", "src/a/b/lib.rs"));
        assert!(glob_match("**/node_modules", "a/b/node_modules"));
        assert!(glob_match("**/node_modules", "node_modules"));
        assert!(glob_match("./build/", "build"));
        assert!(!glob_match("build", "builder"));
        // `**/` stops at component boundaries.
        assert!(!glob_match("**/build", "rebuild"));
        assert!(!glob_match("**/build", "a/rebuild"));
        assert!(glob_match("**/build", "a/b/build"));
        assert!(!glob_match("src/**/test", "src/mytest"));
        assert!(glob_match("src/**/test", "src/a/test"));
        assert!(glob_match("src/**", "src/a/b"));
        assert!(!glob_match("src/**/*.rs", "srcx/lib.rs"));
        assert!(glob_match("a/**/**/b", "a/b"));
        // `?` is one character, also outside ASCII.
        assert!(glob_match("?.txt", "ü.txt"));
        assert!(glob_match("*", "anything"));
        assert!(glob_match("a*b*c", "aXbYc"));
        assert!(!glob_match("a*b*c", "aXbY"));
    }

    #[test]
    fn many_stars_do_not_backtrack_exponentially() {
        let pattern = format!("{}b", "*a".repeat(20));
        let name = "a".repeat(200);
        let started = Instant::now();
        assert!(!glob_match(&pattern, &name));
        assert!(!glob_match(&format!("x/{pattern}"), &format!("x/{name}")));
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn uploads_are_planned_without_symlinks_or_excluded_paths() {
        let dir = std::env::temp_dir().join(format!("avm-plan-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src/deep")).unwrap();
        fs::create_dir_all(dir.join("target/debug")).unwrap();
        fs::write(dir.join("src/deep/a.rs"), b"fn a() {}").unwrap();
        fs::write(dir.join("src/x.o"), b"obj").unwrap();
        fs::write(dir.join("target/debug/big"), vec![0u8; 100]).unwrap();
        fs::write(dir.join("ü.txt"), b"").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc", dir.join("link")).unwrap();
        let plan = plan_upload(&dir, "proj", &["target".into(), "*.o".into()]).unwrap();
        let paths: Vec<_> = plan.entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "proj",
                "proj/src",
                "proj/src/deep",
                "proj/src/deep/a.rs",
                "proj/ü.txt"
            ]
        );
        assert_eq!((plan.files, plan.dirs, plan.bytes), (2, 3, 9));
        assert_eq!(plan.excluded, 2);
        if cfg!(unix) {
            assert_eq!(plan.skipped_paths, ["link"]);
        }
        // What is in the tree decides the digest, not when it was written,
        // and not what Git keeps for itself.
        let digest = || {
            let plan = plan_upload(&dir, "proj", &["target".into()]).unwrap();
            write_tar(&plan.entries, io::sink(), &mut || {}).unwrap().1
        };
        let before = digest();
        assert_eq!(before.len(), 64);
        fs::write(dir.join("src/x.o"), b"obj").unwrap();
        let old = std::time::SystemTime::UNIX_EPOCH;
        let file = fs::File::options().write(true).open(dir.join("src/x.o"));
        file.unwrap().set_modified(old).unwrap();
        fs::create_dir_all(dir.join("src/.git/objects")).unwrap();
        fs::write(dir.join("src/.git/HEAD"), b"ref").unwrap();
        assert_eq!(digest(), before);
        fs::write(dir.join("src/x.o"), b"obk").unwrap();
        let changed = digest();
        assert_ne!(changed, before);
        fs::rename(dir.join("src/x.o"), dir.join("src/y.o")).unwrap();
        assert_ne!(digest(), changed);
        fs::rename(dir.join("src/y.o"), dir.join("src/x.o")).unwrap();
        assert_eq!(digest(), changed);
        fs::create_dir(dir.join("empty")).unwrap();
        assert_ne!(digest(), changed);
        fs::remove_dir(dir.join("empty")).unwrap();
        let file = plan_upload(&dir.join("ü.txt"), "renamed", &[]).unwrap();
        assert_eq!(file.entries[0].path, "renamed");
        assert!(plan_upload(&dir.join("missing"), "x", &[]).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }
}
