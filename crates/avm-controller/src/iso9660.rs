// SPDX-License-Identifier: Apache-2.0

//! Reading small files from an ISO 9660 image (ISO templates, slice 2): the
//! boot loader's configuration, to know how to edit its kernel line. Only
//! what that needs: the primary volume descriptor, directory records and
//! Rock Ridge `NM` names. No Joliet, no symlinks, files of at most
//! [`MAX_FILE_BYTES`].

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

/// The largest file [`read_file`] returns.
pub const MAX_FILE_BYTES: u64 = 1 << 20;
/// The largest directory read.
const MAX_DIR_BYTES: u64 = 16 << 20;
const SECTOR: u64 = 2048;

/// The file at `path` (`/`-separated, case-insensitive), or `None` if the
/// ISO has no such file.
pub fn read_file(iso: &Path, path: &str) -> io::Result<Option<Vec<u8>>> {
    let mut file = File::open(iso)?;
    let mut pvd = [0u8; SECTOR as usize];
    file.seek(SeekFrom::Start(16 * SECTOR))?;
    file.read_exact(&mut pvd)?;
    if pvd[0] != 1 || &pvd[1..6] != b"CD001" {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not an ISO 9660 image (no primary volume descriptor)",
        ));
    }
    let Some(mut entry) = Record::parse(&pvd[156..190]) else {
        return Err(invalid("the root directory record is broken"));
    };
    for part in path.split('/').filter(|p| !p.is_empty()) {
        if !entry.dir {
            return Ok(None);
        }
        let listing = read_extent(&mut file, &entry, MAX_DIR_BYTES)?;
        match records(&listing)
            .into_iter()
            .find(|r| r.name.eq_ignore_ascii_case(part))
        {
            Some(r) => entry = r,
            None => return Ok(None),
        }
    }
    if entry.dir {
        return Ok(None);
    }
    if entry.len > MAX_FILE_BYTES {
        return Err(invalid(format!(
            "{path} is larger than {} KiB",
            MAX_FILE_BYTES >> 10
        )));
    }
    read_extent(&mut file, &entry, MAX_FILE_BYTES).map(Some)
}

fn invalid(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

/// One directory record: the name (Rock Ridge's if it has one, else the
/// ISO name without `;1` and a trailing `.`), where its data is, and
/// whether it is a directory.
struct Record {
    name: String,
    lba: u64,
    len: u64,
    dir: bool,
}

impl Record {
    fn parse(r: &[u8]) -> Option<Record> {
        let total = usize::from(*r.first()?);
        if total < 34 || r.len() < total {
            return None;
        }
        let r = &r[..total];
        let lba = u64::from(u32::from_le_bytes(r[2..6].try_into().ok()?));
        let len = u64::from(u32::from_le_bytes(r[10..14].try_into().ok()?));
        let dir = r[25] & 2 != 0;
        let name_len = usize::from(r[32]);
        let raw = r.get(33..33 + name_len)?;
        let pad = usize::from(name_len.is_multiple_of(2));
        let system_use = r.get(33 + name_len + pad..).unwrap_or(&[]);
        let name = rock_ridge_name(system_use).unwrap_or_else(|| {
            let s = String::from_utf8_lossy(raw);
            let s = s.split(';').next().unwrap_or_default();
            s.strip_suffix('.').unwrap_or(s).to_owned()
        });
        Some(Record {
            name,
            lba,
            len,
            dir,
        })
    }
}

/// The `NM` name in a record's system use area, if any.
fn rock_ridge_name(mut su: &[u8]) -> Option<String> {
    let mut name = Vec::new();
    while su.len() >= 4 {
        let len = usize::from(su[2]);
        if len < 4 || len > su.len() {
            break;
        }
        if &su[..2] == b"NM" && len > 5 {
            name.extend_from_slice(&su[5..len]);
        }
        su = &su[len..];
    }
    (!name.is_empty()).then(|| String::from_utf8_lossy(&name).into_owned())
}

/// The records of a directory's data, without `.` and `..`.
fn records(listing: &[u8]) -> Vec<Record> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < listing.len() {
        let len = usize::from(listing[at]);
        if len == 0 {
            // Records do not cross sectors: go on at the next one.
            at = (at / SECTOR as usize + 1) * SECTOR as usize;
            continue;
        }
        // `.` and `..` are one-byte names 0 and 1.
        let dot = listing.get(at + 32) == Some(&1) && listing.get(at + 33).is_some_and(|b| *b <= 1);
        if !dot && let Some(r) = Record::parse(&listing[at..]) {
            out.push(r);
        }
        at += len;
    }
    out
}

fn read_extent(file: &mut File, r: &Record, max: u64) -> io::Result<Vec<u8>> {
    if r.len > max {
        return Err(invalid("a directory is too large"));
    }
    file.seek(SeekFrom::Start(r.lba * SECTOR))?;
    let mut data = vec![0u8; r.len as usize];
    file.read_exact(&mut data)?;
    Ok(data)
}

#[cfg(test)]
pub(crate) mod testiso {
    //! Builds small ISO 9660 images for tests: directories and files, with
    //! or without Rock Ridge names.

    use super::SECTOR;

    const S: usize = SECTOR as usize;

    /// An ISO with `files` (`/`-separated paths). With `rock_ridge`, each
    /// record carries an `NM` entry with the real name and the ISO name is
    /// a mangled `X<n>` (files `X<n>.;1`), so only Rock Ridge finds it.
    pub fn build(files: &[(&str, &[u8])], rock_ridge: bool) -> Vec<u8> {
        // Directories, parents first.
        let mut dirs: Vec<String> = vec![String::new()];
        for (path, _) in files {
            let parts: Vec<&str> = path.split('/').collect();
            for i in 1..parts.len() {
                let d = parts[..i].join("/");
                if !dirs.contains(&d) {
                    dirs.push(d);
                }
            }
        }
        // One sector per directory from 18 on, then the files.
        let dir_lba = |d: &str| 18 + dirs.iter().position(|x| x == d).unwrap();
        let mut next = 18 + dirs.len();
        let mut file_lba = Vec::new();
        for (_, data) in files {
            file_lba.push(next);
            next += data.len().div_ceil(S).max(1);
        }
        let mut iso = vec![0u8; next * S];
        let parent_of = |p: &str| match p.rfind('/') {
            Some(i) => p[..i].to_owned(),
            None => String::new(),
        };
        let base = |p: &str| p.rsplit('/').next().unwrap().to_owned();
        let mut counter = 0;
        let record = |name: &[u8], rr: Option<&str>, lba: usize, len: usize, dir: bool| {
            let mut su = Vec::new();
            if let Some(n) = rr {
                su.extend_from_slice(b"NM");
                su.push((5 + n.len()) as u8);
                su.push(1);
                su.push(0);
                su.extend_from_slice(n.as_bytes());
            }
            let pad = usize::from(name.len().is_multiple_of(2));
            let total = 33 + name.len() + pad + su.len();
            let mut r = vec![0u8; total];
            r[0] = total as u8;
            r[2..6].copy_from_slice(&(lba as u32).to_le_bytes());
            r[6..10].copy_from_slice(&(lba as u32).to_be_bytes());
            r[10..14].copy_from_slice(&(len as u32).to_le_bytes());
            r[14..18].copy_from_slice(&(len as u32).to_be_bytes());
            r[25] = if dir { 2 } else { 0 };
            r[32] = name.len() as u8;
            r[33..33 + name.len()].copy_from_slice(name);
            r[33 + name.len() + pad..].copy_from_slice(&su);
            r
        };
        let mut iso_name = |real: &str, dir: bool| -> Vec<u8> {
            if rock_ridge {
                counter += 1;
                if dir {
                    format!("X{counter}").into_bytes()
                } else {
                    format!("X{counter}.;1").into_bytes()
                }
            } else if dir {
                real.to_uppercase().into_bytes()
            } else {
                format!("{};1", real.to_uppercase()).into_bytes()
            }
        };
        for d in &dirs {
            let mut body = Vec::new();
            body.extend(record(&[0], None, dir_lba(d), S, true));
            body.extend(record(&[1], None, dir_lba(&parent_of(d)), S, true));
            for sub in dirs.iter().filter(|x| !x.is_empty() && parent_of(x) == *d) {
                let name = iso_name(&base(sub), true);
                body.extend(record(
                    &name,
                    rock_ridge.then(|| base(sub)).as_deref(),
                    dir_lba(sub),
                    S,
                    true,
                ));
            }
            for (i, (path, data)) in files.iter().enumerate() {
                if parent_of(path) == *d {
                    let name = iso_name(&base(path), false);
                    body.extend(record(
                        &name,
                        rock_ridge.then(|| base(path)).as_deref(),
                        file_lba[i],
                        data.len(),
                        false,
                    ));
                }
            }
            assert!(body.len() <= S, "test directory too large");
            let at = dir_lba(d) * S;
            iso[at..at + body.len()].copy_from_slice(&body);
        }
        for (i, (_, data)) in files.iter().enumerate() {
            let at = file_lba[i] * S;
            iso[at..at + data.len()].copy_from_slice(data);
        }
        // Primary volume descriptor with the root's record, and the set
        // terminator.
        let pvd = 16 * S;
        iso[pvd] = 1;
        iso[pvd + 1..pvd + 6].copy_from_slice(b"CD001");
        iso[pvd + 6] = 1;
        iso[pvd + 128..pvd + 130].copy_from_slice(&(S as u16).to_le_bytes());
        let root = record(&[0], None, 18, S, true);
        iso[pvd + 156..pvd + 156 + root.len()].copy_from_slice(&root);
        let term = 17 * S;
        iso[term] = 255;
        iso[term + 1..term + 6].copy_from_slice(b"CD001");
        iso
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &str, bytes: &[u8]) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("avm-iso9660-{dir}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("t.iso");
        std::fs::write(&p, bytes).unwrap();
        p
    }

    #[test]
    fn reads_files_by_plain_and_rock_ridge_names() {
        let cfg: &[u8] = b"set default=0\n";
        let big = vec![b'x'; 2 << 20];
        for (tag, rr) in [("plain", false), ("rr", true)] {
            let iso = write(
                tag,
                &testiso::build(
                    &[
                        ("boot/grub/grub.cfg", cfg),
                        ("isolinux/isolinux.cfg", b"timeout 0\n"),
                        ("live/big.bin", &big),
                    ],
                    rr,
                ),
            );
            assert_eq!(
                read_file(&iso, "boot/grub/grub.cfg").unwrap().as_deref(),
                Some(cfg),
                "{tag}"
            );
            assert_eq!(
                read_file(&iso, "ISOLINUX/isolinux.CFG").unwrap().as_deref(),
                Some(&b"timeout 0\n"[..]),
                "{tag}"
            );
            assert_eq!(
                read_file(&iso, "boot/grub/missing.cfg").unwrap(),
                None,
                "{tag}"
            );
            assert_eq!(read_file(&iso, "nowhere/grub.cfg").unwrap(), None, "{tag}");
            assert!(read_file(&iso, "live/big.bin").is_err(), "{tag}");
            let _ = std::fs::remove_dir_all(iso.parent().unwrap());
        }
    }

    #[test]
    fn a_file_that_is_no_iso_is_an_error() {
        let iso = write("none", &vec![0u8; 40 * 2048]);
        assert!(read_file(&iso, "boot/grub/grub.cfg").is_err());
        let _ = std::fs::remove_dir_all(iso.parent().unwrap());
    }
}
