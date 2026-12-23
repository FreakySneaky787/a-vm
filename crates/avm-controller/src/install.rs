// SPDX-License-Identifier: Apache-2.0

//! Installing a pinned QEMU runtime (`runtime.install`, ADR-0032; Windows
//! only, `PHASE5_PLAN.md` D6).
//!
//! The steps are the controller's; the two that touch the system, the
//! download and the elevated installer, sit behind [`RuntimeInstaller`] so
//! that everything around them is tested with a fake:
//! 1. the entry comes from the manifest compiled into `avmd`;
//! 2. the caller must be the user, the volume needs room, and the target
//!    directory is claimed by creating it exclusively, so nothing is ever
//!    installed over and two installs cannot race; on any failure after
//!    that the claimed directory is removed again;
//! 3. the installer is downloaded into a private directory of the data
//!    directory (or a verified file from an earlier attempt is reused);
//! 4. it is held open without write or delete sharing from before its
//!    SHA-512 is checked until the installer has exited, and runs as the
//!    user, without elevation;
//! 5. after the install the tree is verified against the manifest, and the
//!    runtime is recorded but not selected.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use avm_domain::host_resources::free_disk_bytes;
pub use avm_qemu::install::InstallerError;
use avm_qemu::{RUNTIME_MANIFEST_JSON, RuntimeEntry, RuntimeManifest, host_platform};
use avm_storage::{VerifiedRuntime, create_private_dir};
use serde::Serialize;
use sha2::{Digest, Sha512};

use crate::runtimes::RuntimeFacts;
use crate::{Caller, Controller, ControllerError, Live, Result};

/// Room the install needs on the managed root's volume: the installer
/// (about 200 MB) and the tree (about 700 MB).
pub const INSTALL_FREE_BYTES: u64 = 1 << 30;

/// The download's size limit when the manifest pins no size.
pub const MAX_INSTALLER_BYTES: u64 = 1 << 30;

/// What the hint says on hosts where A-VM installs nothing.
pub const DISTRIBUTION_HINT: &str = "On Linux, QEMU comes from your distribution: \
     install qemu-kvm (Fedora) or qemu-system-x86 (Debian, Ubuntu); A-VM finds it on PATH";

/// A manifest entry that can be installed here (`runtime.list`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InstallableRuntime {
    pub id: String,
    pub version: String,
    /// The directory it goes to in the managed runtime root.
    pub install_dir_name: String,
    pub source_url: String,
    pub publisher: String,
    pub license: String,
    pub installer_bytes: Option<u64>,
    /// An install of it is running now.
    pub installing: bool,
}

impl InstallableRuntime {
    fn of(entry: &RuntimeEntry, installing: bool) -> Self {
        InstallableRuntime {
            id: entry.id.clone(),
            version: entry.version.clone(),
            install_dir_name: entry.install_dir_name.clone(),
            source_url: entry.source.url.clone(),
            publisher: entry.source.publisher.clone(),
            license: entry.license.clone(),
            installer_bytes: entry.source.installer_bytes,
            installing,
        }
    }
}

/// One `runtime.progress` notification.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InstallProgress {
    /// `download`, `verify`, `install` or `check`.
    pub phase: &'static str,
    pub bytes: Option<u64>,
    pub total_bytes: Option<u64>,
}

/// `runtime.install`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RuntimeInstalled {
    pub manifest_id: String,
    pub dir: PathBuf,
    pub facts: RuntimeFacts,
    /// Whether the installer was downloaded now (`false`: a verified file
    /// from an earlier attempt was used).
    pub downloaded: bool,
    pub installer_sha512: String,
    /// The runtime in use before, selected now because nothing was
    /// selected (so the new one changes nothing until the user selects it).
    pub kept_selection: Option<PathBuf>,
}

/// How long the installer may run (it took 24 s on the spike's host).
pub const INSTALLER_TIMEOUT: Duration = Duration::from_secs(600);

/// A file in a target directory while A-VM installs into it. One that
/// outlives its install (`avmd` died) marks the directory as A-VM's own
/// unfinished install, which the next install removes.
pub const INSTALL_MARKER: &str = ".avm-installing";

/// The two system steps of an install, and the manifest they follow.
pub trait RuntimeInstaller: Send + Sync {
    /// The manifest entries for this host's platform; none on Linux.
    fn entries(&self) -> Vec<RuntimeEntry>;
    /// Downloads `url` to `dest` (which does not exist), at most
    /// `max_bytes`. Calls `progress` with the bytes so far about twice a
    /// second; when it returns `false` the download stops and fails.
    fn download(
        &self,
        url: &str,
        max_bytes: u64,
        dest: &Path,
        progress: &mut dyn FnMut(u64) -> bool,
    ) -> std::result::Result<(), String>;
    /// Runs the verified installer silently into `target` as the user and
    /// waits for it; ends it when `alive` returns `false`.
    fn run(
        &self,
        installer: &Path,
        target: &Path,
        alive: &mut dyn FnMut() -> bool,
    ) -> std::result::Result<(), InstallerError>;
}

/// The real steps (`avm_qemu::install`) and the compiled-in manifest.
pub struct SystemInstaller;

impl RuntimeInstaller for SystemInstaller {
    fn entries(&self) -> Vec<RuntimeEntry> {
        let platform = host_platform();
        // Only Windows hosts install anything (ADR-0032).
        if !platform.starts_with("windows-") {
            return Vec::new();
        }
        match RuntimeManifest::parse(RUNTIME_MANIFEST_JSON) {
            Ok(m) => m
                .runtimes
                .into_iter()
                .filter(|e| e.platform == platform)
                .collect(),
            Err(e) => {
                eprintln!("avm-controller: the runtime manifest does not parse: {e}");
                Vec::new()
            }
        }
    }

    fn download(
        &self,
        url: &str,
        max_bytes: u64,
        dest: &Path,
        progress: &mut dyn FnMut(u64) -> bool,
    ) -> std::result::Result<(), String> {
        avm_qemu::install::download(url, max_bytes, dest, progress)
    }

    fn run(
        &self,
        installer: &Path,
        target: &Path,
        alive: &mut dyn FnMut() -> bool,
    ) -> std::result::Result<(), InstallerError> {
        avm_qemu::install::run_installer(installer, target, INSTALLER_TIMEOUT, alive)
    }
}

/// An installer for hosts without one: lists nothing, refuses everything.
pub struct NoInstaller;

impl RuntimeInstaller for NoInstaller {
    fn entries(&self) -> Vec<RuntimeEntry> {
        Vec::new()
    }

    fn download(
        &self,
        _url: &str,
        _max_bytes: u64,
        _dest: &Path,
        _progress: &mut dyn FnMut(u64) -> bool,
    ) -> std::result::Result<(), String> {
        Err("this host installs no runtime".into())
    }

    fn run(
        &self,
        _installer: &Path,
        _target: &Path,
        _alive: &mut dyn FnMut() -> bool,
    ) -> std::result::Result<(), InstallerError> {
        Err(InstallerError::Failed(
            "this host installs no runtime".into(),
        ))
    }
}

/// A target directory this install created: removed again unless the
/// install succeeded.
struct Claim {
    dir: PathBuf,
    keep: bool,
    live: Arc<Live>,
}

impl Drop for Claim {
    fn drop(&mut self) {
        self.live
            .installing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|d| d != &self.dir);
        if !self.keep
            && let Err(e) = fs::remove_dir_all(&self.dir)
        {
            eprintln!(
                "avm-controller: cannot remove the unfinished install {}: {e}",
                self.dir.display()
            );
        }
    }
}

/// Opens `path` so that nobody can write, rename or delete it while the
/// handle is open (Windows: share read only). Elsewhere a plain open.
fn open_held(path: &Path) -> io::Result<File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 0x1;
        options.share_mode(FILE_SHARE_READ);
    }
    options.open(path)
}

/// SHA-512 of everything `file` holds, from its start.
fn sha512_of(file: &mut File) -> io::Result<String> {
    use std::fmt::Write as _;
    let mut hasher = Sha512::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let mut hex = String::with_capacity(128);
    for b in hasher.finalize().iter() {
        let _ = write!(hex, "{b:02x}");
    }
    Ok(hex)
}

/// The installer's file name: the last segment of its URL, checked to be a
/// plain name.
fn installer_name(url: &str) -> Result<String> {
    let name = url
        .split(['?', '#'])
        .next()
        .and_then(|u| u.rsplit('/').next())
        .unwrap_or("");
    let plain = !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        && !name.starts_with('.');
    if !plain {
        return Err(ControllerError::Internal(format!(
            "the manifest's URL {url:?} does not end in a plain file name"
        )));
    }
    Ok(name.to_owned())
}

impl Controller {
    /// The manifest entries for this host that are not present in the
    /// managed root (`runtime.list`'s `installable`).
    pub(crate) fn installable(&self) -> Vec<InstallableRuntime> {
        let Some(root) = self.runtimes.managed_root() else {
            return Vec::new();
        };
        let installing = self.installing_dirs();
        self.installer
            .entries()
            .iter()
            .filter_map(|e| {
                let dir = root.join(&e.install_dir_name);
                let running = installing.iter().any(|d| avm_qemu::same_dir(d, &dir));
                let left = dir.join(INSTALL_MARKER).is_file();
                (running || left || !dir.exists()).then(|| InstallableRuntime::of(e, running))
            })
            .collect()
    }

    /// The directories of the installs running now.
    pub(crate) fn installing_dirs(&self) -> Vec<PathBuf> {
        self.live
            .installing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// `runtime.install`: downloads, checks and installs a pinned runtime,
    /// then verifies and records it. It is not selected; if nothing was
    /// selected, the runtime in use before is kept as the selection, so the
    /// new one changes nothing until the user selects it.
    pub fn install_runtime(
        &self,
        client: &Caller,
        id: Option<&str>,
        on_progress: &mut dyn FnMut(InstallProgress) -> bool,
    ) -> Result<RuntimeInstalled> {
        let _copying = self.live.copying();
        let picked =
            crate::access::user_only(client, "runtime.install").and_then(|()| self.pick_entry(id));
        let target_ref = match &picked {
            Ok(e) => Some(format!("runtime-manifest:{}", e.id)),
            Err(_) => id.map(|i| format!("runtime-manifest:{i}")),
        };
        let mut step = "check";
        let mut target = None;
        let outcome = picked
            .and_then(|entry| self.install_steps(&entry, on_progress, &mut step, &mut target));
        let mut store = self.store();
        let outcome = outcome.and_then(|installed| {
            store.record_runtime(&VerifiedRuntime {
                dir: installed.dir.clone(),
                version: installed.facts.version.clone(),
                manifest_id: installed.facts.manifest_id.clone(),
                managed: installed.facts.managed,
            })?;
            Ok(installed)
        });
        let detail = match &outcome {
            Ok(i) => format!(
                "{} (QEMU {}) in {}, installer SHA-512 {}{}",
                i.manifest_id,
                i.facts.version,
                i.dir.display(),
                i.installer_sha512,
                i.kept_selection
                    .as_ref()
                    .map(|d| format!("; kept {} as the selected runtime", d.display()))
                    .unwrap_or_default()
            ),
            Err(e) => match &target {
                Some(t) => format!("failed at {step} ({}): {e}", t.display()),
                None => format!("failed at {step}: {e}"),
            },
        };
        let event = avm_storage::AuditEvent {
            client: client.kind,
            client_detail: client.agent.clone(),
            action: "runtime.install".into(),
            target: target_ref,
            ok: outcome.is_ok(),
            detail: Some(detail),
        };
        if let Err(audit) = store.append_audit(&event) {
            return Err(ControllerError::Internal(format!(
                "runtime.install: {} but the audit event could not be written: {audit}",
                if outcome.is_ok() {
                    "the install succeeded"
                } else {
                    "the install failed"
                }
            )));
        }
        outcome
    }

    /// The manifest entry `id` names, or the newest for this host.
    fn pick_entry(&self, id: Option<&str>) -> Result<RuntimeEntry> {
        let entries = self.installer.entries();
        if entries.is_empty() {
            return Err(ControllerError::InvalidState(format!(
                "A-VM installs QEMU only on Windows hosts. {DISTRIBUTION_HINT}"
            )));
        }
        match id {
            Some(id) => entries.iter().find(|e| e.id == id).cloned().ok_or_else(|| {
                ControllerError::NotFound(format!(
                    "no runtime {id:?} in A-VM's manifest for this host; it has {}",
                    entries
                        .iter()
                        .map(|e| e.id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
            }),
            // The newest one not installed yet, as `installable` lists
            // them; else the newest (whose claim then says it exists).
            None => {
                let open = self.installable();
                Ok(open
                    .last()
                    .and_then(|o| entries.iter().find(|e| e.id == o.id))
                    .unwrap_or_else(|| entries.last().expect("not empty"))
                    .clone())
            }
        }
    }

    /// Whether `dir` is an install that runs now or one that never
    /// finished (its marker is still there): not a runtime to list.
    pub(crate) fn unfinished_install(&self, dir: &Path) -> bool {
        self.installing_dirs()
            .iter()
            .any(|d| avm_qemu::same_dir(d, dir))
            || dir.join(INSTALL_MARKER).exists()
    }

    /// With no selection and no `AVM_QEMU_DIR`, selects the runtime the
    /// automatic search uses now, so that a second runtime in the managed
    /// root (which makes the automatic search ask for a selection) or a
    /// half-written one changes nothing. Returns the directory it kept.
    fn keep_current_runtime(&self) -> Result<Option<PathBuf>> {
        if self.runtimes.override_dir().is_some() || self.store().selected_runtime()?.is_some() {
            return Ok(None);
        }
        let Ok(dir) = self.runtimes.active_dir() else {
            return Ok(None);
        };
        // The check runs binaries: not under the store lock.
        let Ok(facts) = self.runtimes.verify(&dir) else {
            return Ok(None);
        };
        let mut store = self.store();
        if store.selected_runtime()?.is_some() {
            return Ok(None);
        }
        let dir = store
            .list_runtimes()?
            .into_iter()
            .find(|r| avm_qemu::same_dir(&r.dir, &dir))
            .map_or(dir, |r| r.dir);
        let record = store.record_runtime(&VerifiedRuntime {
            dir,
            version: facts.version,
            manifest_id: facts.manifest_id,
            managed: facts.managed,
        })?;
        store.select_runtime(&record.id)?;
        self.runtimes.select(Some(record.dir.clone()));
        Ok(Some(record.dir))
    }

    /// The steps after the entry is chosen; `step` and `target` say how far
    /// it got, for the audit.
    fn install_steps(
        &self,
        entry: &RuntimeEntry,
        on_progress: &mut dyn FnMut(InstallProgress) -> bool,
        step: &mut &'static str,
        target_out: &mut Option<PathBuf>,
    ) -> Result<RuntimeInstalled> {
        let cancelled = || ControllerError::Failed("the install was cancelled".into());
        let root = self.runtimes.managed_root().ok_or_else(|| {
            ControllerError::Failed("A-VM has no managed runtime directory on this host".into())
        })?;
        let target = root.join(&entry.install_dir_name);
        *target_out = Some(target.clone());
        fs::create_dir_all(&root)
            .map_err(|e| ControllerError::Failed(format!("{}: {e}", root.display())))?;
        let free = free_disk_bytes(&root).map_err(|e| {
            ControllerError::Failed(format!("free space of {}: {e}", root.display()))
        })?;
        if free < INSTALL_FREE_BYTES {
            return Err(ControllerError::Failed(format!(
                "{} has {} MiB free; installing QEMU needs {} MiB",
                root.display(),
                free >> 20,
                INSTALL_FREE_BYTES >> 20
            )));
        }

        // Before the claim, which the automatic search would see as a second
        // runtime. Selecting the runtime already in use changes nothing.
        let kept_selection = self.keep_current_runtime()?;
        *step = "claim";
        let mut claim = self.claim(&target)?;

        // Download, or reuse a verified file of an earlier attempt.
        *step = "download";
        let downloads = self.layout().root().join("downloads").join(&entry.id);
        create_private_dir(&downloads)
            .map_err(|e| ControllerError::Failed(format!("{}: {e}", downloads.display())))?;
        let file = downloads.join(installer_name(&entry.source.url)?);
        let expected = &entry.source.installer_sha512;
        let total = entry.source.installer_bytes;
        let reusable = file.is_file()
            && open_held(&file)
                .and_then(|mut f| sha512_of(&mut f))
                .is_ok_and(|h| &h == expected);
        let downloaded = !reusable;
        if downloaded {
            let _ = fs::remove_file(&file);
            let part = file.with_extension("part");
            let _ = fs::remove_file(&part);
            let mut gone = false;
            let result = self.installer.download(
                &entry.source.url,
                total.unwrap_or(MAX_INSTALLER_BYTES),
                &part,
                &mut |bytes| {
                    let live = on_progress(InstallProgress {
                        phase: "download",
                        bytes: Some(bytes),
                        total_bytes: total,
                    });
                    gone |= !live;
                    live
                },
            );
            if let Err(e) = result {
                let _ = fs::remove_file(&part);
                return Err(if gone {
                    cancelled()
                } else {
                    ControllerError::Failed(format!("downloading {}: {e}", entry.source.url))
                });
            }
            fs::rename(&part, &file).map_err(|e| {
                let _ = fs::remove_file(&part);
                ControllerError::Failed(format!("{}: {e}", file.display()))
            })?;
        }

        // Held from before the check until the installer has exited.
        *step = "verify";
        if !on_progress(InstallProgress {
            phase: "verify",
            bytes: None,
            total_bytes: None,
        }) {
            return Err(cancelled());
        }
        let mut held = open_held(&file)
            .map_err(|e| ControllerError::Failed(format!("{}: {e}", file.display())))?;
        let actual = sha512_of(&mut held)
            .map_err(|e| ControllerError::Failed(format!("{}: {e}", file.display())))?;
        if &actual != expected {
            drop(held);
            let _ = fs::remove_file(&file);
            return Err(ControllerError::Failed(format!(
                "the downloaded installer does not match A-VM's manifest (SHA-512 {actual}); \
                 it was deleted and nothing was run"
            )));
        }
        *step = "install";
        let mut alive = || {
            on_progress(InstallProgress {
                phase: "install",
                bytes: None,
                total_bytes: None,
            })
        };
        if !alive() {
            return Err(cancelled());
        }
        let ran = self.installer.run(&file, &target, &mut alive);
        drop(held);
        match ran {
            Ok(()) => {}
            Err(InstallerError::Cancelled(why)) => {
                return Err(ControllerError::Failed(format!(
                    "the install was cancelled: {why}"
                )));
            }
            Err(InstallerError::Failed(why)) => {
                return Err(ControllerError::Failed(format!(
                    "the installer failed: {why}"
                )));
            }
        }

        // The installed tree, checked as before every use.
        *step = "check";
        if !on_progress(InstallProgress {
            phase: "check",
            bytes: None,
            total_bytes: None,
        }) {
            return Err(cancelled());
        }
        fs::remove_file(target.join(INSTALL_MARKER))
            .map_err(|e| ControllerError::Failed(format!("{}: {e}", target.display())))?;
        let facts = self.runtimes.verify(&target).map_err(|e| {
            ControllerError::Failed(format!(
                "the installed runtime in {} did not pass its check and will not be used: {e}",
                target.display()
            ))
        })?;
        claim.keep = true;
        let _ = fs::remove_file(&file);
        Ok(RuntimeInstalled {
            manifest_id: entry.id.clone(),
            dir: target,
            facts,
            downloaded,
            installer_sha512: expected.clone(),
            kept_selection,
        })
    }

    /// Claims `target` for this install: creates it exclusively, makes it
    /// private to the user and marks it unfinished. An unfinished install
    /// A-VM left behind (its marker is there, and no install of this
    /// controller runs) is removed first; anything else is never touched.
    fn claim(&self, target: &Path) -> Result<Claim> {
        let mut installing = self
            .live
            .installing
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if installing.iter().any(|d| avm_qemu::same_dir(d, target)) {
            return Err(ControllerError::Conflict(format!(
                "{} is being installed now",
                target.display()
            )));
        }
        if target.join(INSTALL_MARKER).is_file() {
            fs::remove_dir_all(target).map_err(|e| {
                ControllerError::Failed(format!(
                    "cannot remove the unfinished install {}: {e}",
                    target.display()
                ))
            })?;
        }
        match fs::create_dir(target) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                return Err(ControllerError::Conflict(format!(
                    "{} already exists; A-VM never installs over it. Check it with \
                     `avm runtime verify`, or remove it first",
                    target.display()
                )));
            }
            Err(e) => {
                return Err(ControllerError::Failed(format!(
                    "{}: {e}",
                    target.display()
                )));
            }
        }
        installing.push(target.to_path_buf());
        drop(installing);
        let claim = Claim {
            dir: target.to_path_buf(),
            keep: false,
            live: Arc::clone(&self.live),
        };
        // Another local user must not change the tree between its check and
        // its use; the installer's files inherit this.
        #[cfg(windows)]
        avm_storage::restrict_to_user(target)
            .map_err(|e| ControllerError::Failed(format!("{}: {e}", target.display())))?;
        fs::write(
            target.join(INSTALL_MARKER),
            b"A-VM is installing QEMU here.\n",
        )
        .map_err(|e| ControllerError::Failed(format!("{}: {e}", target.display())))?;
        Ok(claim)
    }
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn installer_names_are_plain() {
        assert_eq!(
            installer_name("https://qemu.weilnetz.de/w64/2026/qemu-w64-setup-20260811.exe")
                .unwrap(),
            "qemu-w64-setup-20260811.exe"
        );
        for bad in [
            "https://x/",
            "https://x/..",
            "https://x/a%2f..exe",
            "https://x/.hidden",
            "https://x/a b.exe",
        ] {
            assert!(installer_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_held_file_cannot_be_replaced_on_windows() {
        let dir = std::env::temp_dir().join(format!("avm-held-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let f = dir.join("setup.exe");
        fs::write(&f, b"installer").unwrap();
        let mut held = open_held(&f).unwrap();
        assert_eq!(sha512_of(&mut held).unwrap().len(), 128);
        if cfg!(windows) {
            assert!(fs::write(&f, b"evil").is_err(), "written while held");
            assert!(fs::remove_file(&f).is_err(), "deleted while held");
            assert!(
                fs::rename(&f, dir.join("other.exe")).is_err(),
                "renamed while held"
            );
            // Reading stays possible (the installer is started from it).
            assert_eq!(fs::read(&f).unwrap(), b"installer");
        }
        drop(held);
        fs::remove_dir_all(&dir).unwrap();
    }
}
