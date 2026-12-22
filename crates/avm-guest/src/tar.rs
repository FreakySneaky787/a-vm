// SPDX-License-Identifier: Apache-2.0

//! The tar stream of guest file transfers (Phase 2 slice 5, ADR-0021).
//!
//! `avmd` moves files to and from a guest as one tar stream over the SSH
//! session: the guest runs `tar`, and this module writes and reads the
//! stream on the host. Only regular files and directories are written;
//! reading accepts ustar, pax (`x`/`g`) and GNU long names (`L`) and hands
//! every other entry type to the caller as skipped. Every entry path is
//! checked by [`check_relative`], so a stream from a guest can never name a
//! file outside the target.

use std::io::{self, Read, Write};

const BLOCK: usize = 512;
/// Longest entry path accepted.
pub const MAX_PATH: usize = 4096;
/// Largest pax or GNU long-name record read.
const MAX_META: u64 = 64 << 10;

/// What an entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
    /// Symlink, hard link, device, FIFO, …: skipped.
    Other,
}

/// One entry of a stream being read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Checked relative path with `/` separators; empty for the root
    /// directory entry `./`.
    pub path: String,
    pub kind: EntryKind,
    pub size: u64,
    /// Permission bits from the header.
    pub mode: u32,
    /// Modification time, seconds since the Unix epoch.
    pub mtime: u64,
}

/// Checks a relative path from a stream or a caller: `/`-separated
/// components that are not empty, `.` or `..`, without control characters
/// and, on Windows hosts, without `\` or `:` (a separator and a drive or
/// stream marker there). A leading `./` and a trailing `/` are removed
/// first.
pub fn check_relative(path: &str) -> Result<String, String> {
    let mut p = path;
    while let Some(rest) = p.strip_prefix("./") {
        p = rest;
    }
    let p = p.trim_end_matches('/');
    if p.is_empty() || p == "." {
        return Ok(String::new());
    }
    if p.len() > MAX_PATH {
        return Err(format!("path of {} bytes is too long", p.len()));
    }
    for c in p.split('/') {
        let bad = c.is_empty()
            || c == "."
            || c == ".."
            || c.chars()
                .any(|ch| ch.is_control() || (cfg!(windows) && (ch == '\\' || ch == ':')));
        if bad {
            return Err(format!("unsafe path {path:?} in the stream"));
        }
    }
    Ok(p.to_owned())
}

fn octal(field: &mut [u8], value: u64) {
    let width = field.len() - 1;
    let text = format!("{value:0width$o}");
    field[..width].copy_from_slice(text.as_bytes());
    field[width] = 0;
}

fn header(name: &[u8], kind: u8, size: u64, mode: u32, mtime: u64) -> [u8; BLOCK] {
    let mut h = [0u8; BLOCK];
    h[..name.len()].copy_from_slice(name);
    octal(&mut h[100..108], u64::from(mode & 0o7777));
    octal(&mut h[108..116], 0);
    octal(&mut h[116..124], 0);
    octal(&mut h[124..136], size);
    octal(&mut h[136..148], mtime.min(0o77777777777));
    h[156] = kind;
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    h[148..156].copy_from_slice(b"        ");
    let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
    let text = format!("{sum:06o}\0 ");
    h[148..156].copy_from_slice(text.as_bytes());
    h
}

/// A pax record `"<len> <key>=<value>\n"`, where `<len>` counts itself.
fn pax_record(key: &str, value: &str) -> String {
    let body = format!(" {key}={value}\n");
    let mut len = body.len() + 1;
    loop {
        let total = len.to_string().len() + body.len();
        if total == len {
            return format!("{len}{body}");
        }
        len = total;
    }
}

fn pad<W: Write>(out: &mut W, size: u64) -> io::Result<()> {
    let rest = (size % BLOCK as u64) as usize;
    if rest != 0 {
        out.write_all(&[0u8; BLOCK][..BLOCK - rest])?;
    }
    Ok(())
}

/// Writes a tar stream entry by entry.
pub struct Writer<W: Write> {
    out: W,
}

impl<W: Write> Writer<W> {
    pub fn new(out: W) -> Self {
        Writer { out }
    }

    fn entry_header(
        &mut self,
        path: &str,
        kind: u8,
        size: u64,
        mode: u32,
        mtime: u64,
    ) -> io::Result<()> {
        let name = if kind == b'5' {
            format!("{path}/")
        } else {
            path.to_owned()
        };
        let mut pax = String::new();
        let short = name.len() < 100 && name.is_ascii();
        if !short {
            pax.push_str(&pax_record("path", &name));
        }
        if size >= 0o77777777777 {
            pax.push_str(&pax_record("size", &size.to_string()));
        }
        if !pax.is_empty() {
            self.out
                .write_all(&header(b"././@PaxHeader", b'x', pax.len() as u64, 0o644, 0))?;
            self.out.write_all(pax.as_bytes())?;
            pad(&mut self.out, pax.len() as u64)?;
        }
        let stored: &[u8] = if short {
            name.as_bytes()
        } else {
            b"././@LongPath"
        };
        let stored_size = if size >= 0o77777777777 { 0 } else { size };
        self.out
            .write_all(&header(stored, kind, stored_size, mode, mtime))
    }

    /// A directory; `path` is checked and relative.
    pub fn dir(&mut self, path: &str, mode: u32, mtime: u64) -> io::Result<()> {
        self.entry_header(path, b'5', 0, mode, mtime)
    }

    /// A regular file of exactly `size` bytes read from `data`.
    pub fn file<R: Read>(
        &mut self,
        path: &str,
        mode: u32,
        mtime: u64,
        size: u64,
        data: R,
    ) -> io::Result<()> {
        self.entry_header(path, b'0', size, mode, mtime)?;
        let copied = io::copy(&mut data.take(size), &mut self.out)?;
        if copied != size {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("{path} changed while it was sent ({copied} of {size} bytes)"),
            ));
        }
        pad(&mut self.out, size)
    }

    /// Ends the stream (two zero blocks) and returns the output.
    pub fn finish(mut self) -> io::Result<W> {
        self.out.write_all(&[0u8; 2 * BLOCK])?;
        self.out.flush()?;
        Ok(self.out)
    }
}

fn parse_number(field: &[u8]) -> Result<u64, String> {
    if field.first().is_some_and(|b| b & 0x80 != 0) {
        // GNU base-256 for large values.
        let mut v: u64 = u64::from(field[0] & 0x7f);
        for &b in &field[1..] {
            v = v
                .checked_mul(256)
                .and_then(|v| v.checked_add(u64::from(b)))
                .ok_or("number too large in a tar header")?;
        }
        return Ok(v);
    }
    let text: String = field
        .iter()
        .take_while(|&&b| b != 0)
        .map(|&b| b as char)
        .collect();
    let text = text.trim();
    if text.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(text, 8).map_err(|_| format!("bad number {text:?} in a tar header"))
}

fn text_field(field: &[u8]) -> Result<String, String> {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    String::from_utf8(field[..end].to_vec()).map_err(|_| "a tar entry name is not UTF-8".to_owned())
}

/// Reads a tar stream; for each file entry the caller reads exactly
/// `entry.size` bytes through the `data` reader it is handed.
pub struct Reader<R: Read> {
    input: R,
}

impl<R: Read> Reader<R> {
    pub fn new(input: R) -> Self {
        Reader { input }
    }

    fn block(&mut self) -> Result<Option<[u8; BLOCK]>, String> {
        let mut b = [0u8; BLOCK];
        let mut got = 0;
        while got < BLOCK {
            match self.input.read(&mut b[got..]) {
                Ok(0) if got == 0 => return Ok(None),
                Ok(0) => return Err("the tar stream ended inside a header".into()),
                Ok(n) => got += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(format!("reading the tar stream: {e}")),
            }
        }
        Ok(Some(b))
    }

    fn skip(&mut self, size: u64) -> Result<(), String> {
        let padded = size.div_ceil(BLOCK as u64) * BLOCK as u64;
        let n = io::copy(&mut (&mut self.input).take(padded), &mut io::sink())
            .map_err(|e| format!("reading the tar stream: {e}"))?;
        if n != padded {
            return Err("the tar stream ended inside an entry".into());
        }
        Ok(())
    }

    fn meta(&mut self, size: u64) -> Result<Vec<u8>, String> {
        if size > MAX_META {
            return Err("a tar metadata record is too large".into());
        }
        let mut data = vec![0u8; size as usize];
        self.input
            .read_exact(&mut data)
            .map_err(|e| format!("reading the tar stream: {e}"))?;
        self.skip_padding(size)?;
        Ok(data)
    }

    fn skip_padding(&mut self, size: u64) -> Result<(), String> {
        let rest = (size % BLOCK as u64) as usize;
        if rest != 0 {
            let mut pad = [0u8; BLOCK];
            self.input
                .read_exact(&mut pad[..BLOCK - rest])
                .map_err(|e| format!("reading the tar stream: {e}"))?;
        }
        Ok(())
    }

    /// Calls `on_entry` for every entry until the end of the stream. For a
    /// file, the callback must read all `size` bytes from the reader it
    /// gets (or return an error).
    pub fn for_each(
        mut self,
        on_entry: &mut dyn FnMut(&Entry, &mut dyn Read) -> Result<(), String>,
    ) -> Result<(), String> {
        let mut long_name: Option<String> = None;
        let mut pax_path: Option<String> = None;
        let mut pax_size: Option<u64> = None;
        loop {
            let Some(h) = self.block()? else {
                return Err("the tar stream ended without its end marker".into());
            };
            if h.iter().all(|&b| b == 0) {
                return Ok(());
            }
            let stored: u64 = parse_number(&h[148..156])?;
            let mut sum: u64 = h.iter().map(|&b| u64::from(b)).sum();
            sum = sum - h[148..156].iter().map(|&b| u64::from(b)).sum::<u64>() + 8 * 32;
            if sum != stored {
                return Err("a tar header has a wrong checksum".into());
            }
            let kind = h[156];
            let size = parse_number(&h[124..136])?;
            match kind {
                b'x' => {
                    let data = self.meta(size)?;
                    for (key, value) in parse_pax(&data)? {
                        match key.as_str() {
                            "path" => pax_path = Some(value),
                            "size" => pax_size = Some(value.parse().map_err(|_| "bad pax size")?),
                            _ => {}
                        }
                    }
                    continue;
                }
                b'g' => {
                    self.meta(size)?;
                    continue;
                }
                b'L' => {
                    let data = self.meta(size)?;
                    long_name = Some(text_field(&data)?);
                    continue;
                }
                _ => {}
            }
            let name = match (pax_path.take(), long_name.take()) {
                (Some(p), _) | (None, Some(p)) => p,
                (None, None) => {
                    let name = text_field(&h[0..100])?;
                    let prefix = if &h[257..262] == b"ustar" {
                        text_field(&h[345..500])?
                    } else {
                        String::new()
                    };
                    if prefix.is_empty() {
                        name
                    } else {
                        format!("{prefix}/{name}")
                    }
                }
            };
            let size = pax_size.take().unwrap_or(size);
            let entry_kind = match kind {
                b'0' | 0 | b'7' => EntryKind::File,
                b'5' => EntryKind::Dir,
                _ => EntryKind::Other,
            };
            let path = check_relative(&name)?;
            let entry = Entry {
                path,
                kind: entry_kind,
                size: if entry_kind == EntryKind::File {
                    size
                } else {
                    0
                },
                mode: parse_number(&h[100..108])? as u32,
                mtime: parse_number(&h[136..148])?,
            };
            if entry_kind == EntryKind::File {
                let mut data = (&mut self.input).take(size);
                on_entry(&entry, &mut data)?;
                if data.limit() != 0 {
                    return Err("an entry was not read to its end".into());
                }
                self.skip_padding(size)?;
            } else {
                on_entry(&entry, &mut io::empty())?;
                // Hard links and others may carry data.
                if entry_kind == EntryKind::Other && size > 0 {
                    self.skip(size)?;
                }
            }
        }
    }
}

fn parse_pax(data: &[u8]) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    let mut rest = data;
    while !rest.is_empty() {
        let space = rest
            .iter()
            .position(|&b| b == b' ')
            .ok_or("bad pax record")?;
        let len: usize = std::str::from_utf8(&rest[..space])
            .ok()
            .and_then(|s| s.parse().ok())
            .ok_or("bad pax record length")?;
        if len <= space + 1 || len > rest.len() {
            return Err("bad pax record length".into());
        }
        let record = &rest[space + 1..len - 1];
        let record = std::str::from_utf8(record).map_err(|_| "a pax record is not UTF-8")?;
        if let Some((k, v)) = record.split_once('=') {
            out.push((k.to_owned(), v.to_owned()));
        }
        rest = &rest[len..];
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_all(bytes: &[u8]) -> Result<Vec<(Entry, Vec<u8>)>, String> {
        let mut out = Vec::new();
        Reader::new(bytes).for_each(&mut |e, data| {
            let mut buf = Vec::new();
            data.read_to_end(&mut buf).map_err(|e| e.to_string())?;
            out.push((e.clone(), buf));
            Ok(())
        })?;
        Ok(out)
    }

    #[test]
    fn writes_and_reads_files_dirs_and_long_unicode_names() {
        let long = format!("{}/ä-ö-ü €.txt", "d".repeat(120));
        let mut w = Writer::new(Vec::new());
        w.dir("sub", 0o755, 1).unwrap();
        w.file("sub/empty", 0o644, 2, 0, &b""[..]).unwrap();
        w.file("a b.txt", 0o755, 1_700_000_000, 5, &b"hello"[..])
            .unwrap();
        w.file(&long, 0o644, 3, 600, &[7u8; 600][..]).unwrap();
        let bytes = w.finish().unwrap();
        assert_eq!(bytes.len() % BLOCK, 0);
        let entries = read_all(&bytes).unwrap();
        let names: Vec<_> = entries.iter().map(|(e, _)| e.path.as_str()).collect();
        assert_eq!(names, ["sub", "sub/empty", "a b.txt", long.as_str()]);
        assert_eq!(entries[0].0.kind, EntryKind::Dir);
        assert_eq!(entries[2].1, b"hello");
        assert_eq!(entries[2].0.mode, 0o755);
        assert_eq!(entries[2].0.mtime, 1_700_000_000);
        assert_eq!(entries[3].1, vec![7u8; 600]);
    }

    #[test]
    fn reads_what_system_tar_writes() {
        // GNU tar or bsdtar, if the host has one; the guest uses GNU tar.
        let Ok(tar) = std::process::Command::new("tar").arg("--version").output() else {
            return;
        };
        if !tar.status.success() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("avm-tar-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let long = "x".repeat(150);
        std::fs::create_dir_all(dir.join("n/€")).unwrap();
        std::fs::write(dir.join("n/€/f"), b"12345").unwrap();
        std::fs::write(dir.join(&long), b"").unwrap();
        for format in ["gnu", "pax"] {
            let out = std::process::Command::new("tar")
                .args(["-c", "-f", "-", &format!("--format={format}"), "-C"])
                .arg(&dir)
                .arg(".")
                .output()
                .unwrap();
            if !out.status.success() {
                continue; // bsdtar spells formats differently
            }
            let entries = read_all(&out.stdout).unwrap();
            let mut names: Vec<_> = entries.iter().map(|(e, _)| e.path.clone()).collect();
            names.sort();
            assert_eq!(names, ["", "n", "n/€", "n/€/f", long.as_str()], "{format}");
            let f = entries.iter().find(|(e, _)| e.path == "n/€/f").unwrap();
            assert_eq!(f.1, b"12345");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn refuses_paths_outside_the_target() {
        let mut bad_paths = vec!["../x", "a/../../x", "/etc/passwd", "a//b", "a/\nb"];
        if cfg!(windows) {
            bad_paths.extend(["a\\b", "C:x", "..\\x"]);
        }
        for bad in bad_paths {
            assert!(check_relative(bad).is_err(), "{bad:?}");
            // Even when it comes from a stream.
            let mut h = header(bad.as_bytes(), b'0', 0, 0o644, 0).to_vec();
            h.extend_from_slice(&[0u8; 1024]);
            assert!(read_all(&h).is_err(), "{bad:?}");
        }
        assert_eq!(check_relative("./a/b/").unwrap(), "a/b");
        assert_eq!(check_relative("./").unwrap(), "");
        // A pax path overrides the header name and is checked too: swap
        // the record for an equally long one that climbs out.
        let name = "ö".repeat(60);
        let mut w = Writer::new(Vec::new());
        w.file(&name, 0o644, 0, 0, &b""[..]).unwrap();
        let mut bytes = w.finish().unwrap();
        let rec = pax_record("path", &name);
        let at = bytes
            .windows(rec.len())
            .position(|w| w == rec.as_bytes())
            .unwrap();
        let filler = rec.len() - format!("{} path=../\n", rec.len()).len();
        let evil = format!("{} path=../{}\n", rec.len(), "y".repeat(filler));
        assert_eq!(evil.len(), rec.len());
        bytes[at..at + rec.len()].copy_from_slice(evil.as_bytes());
        assert!(read_all(&bytes).unwrap_err().contains("unsafe path"));
    }

    #[test]
    fn rejects_damaged_streams() {
        let mut w = Writer::new(Vec::new());
        w.file("f", 0o644, 0, 3, &b"abc"[..]).unwrap();
        let bytes = w.finish().unwrap();
        let mut broken = bytes.clone();
        broken[0] = b'g';
        assert!(read_all(&broken).unwrap_err().contains("checksum"));
        assert!(read_all(&bytes[..BLOCK + 10]).is_err());
        assert!(
            read_all(&bytes[..2 * BLOCK])
                .unwrap_err()
                .contains("end marker")
        );
        // A file shorter than its header says cannot be sent.
        let mut w = Writer::new(Vec::new());
        assert!(w.file("f", 0o644, 0, 10, &b"abc"[..]).is_err());
    }

    #[test]
    fn pax_records_count_their_own_length() {
        for value in ["a", &"b".repeat(5), &"c".repeat(95), &"d".repeat(994)] {
            let r = pax_record("path", value);
            let (len, _) = r.split_once(' ').unwrap();
            assert_eq!(len.parse::<usize>().unwrap(), r.len(), "{r:?}");
            assert_eq!(
                parse_pax(r.as_bytes()).unwrap(),
                [("path".into(), value.to_owned())]
            );
        }
    }
}
