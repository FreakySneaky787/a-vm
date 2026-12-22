// SPDX-License-Identifier: Apache-2.0

//! The media catalog (Phase 1 slice 6, ADR-0017): ISO images that VMs use
//! as CD-ROMs.
//!
//! A medium is either referenced where the user keeps it, or copied into
//! `<data dir>/media/<id>.iso` and owned by A-VM. Either way its SHA-256 is
//! recorded when it is added; `media.verify` compares the file against it.
//! Hashing or copying a multi-gigabyte ISO takes seconds to minutes, so it
//! runs without the store lock; only the checks before and the insert after
//! hold it.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use avm_domain::{BootDevice, format_size};
use avm_storage::{MediaRecord, NewMedia, Store, VmRecord};
use sha2::{Digest, Sha256};

use crate::Caller;
use crate::model::{AddMedia, AttachMedia, MediaCheck, MediaDeleted, MediaRef, MediaView};
use crate::{
    Controller, ControllerError, Result, VmDetail, ensure_inactive, refuse_invalid, remove_file,
    vm_target,
};

/// Shortest media id prefix accepted as a reference.
pub const MIN_MEDIA_PREFIX: usize = 4;
/// Longest media name.
pub const MAX_MEDIA_NAME: usize = 128;

/// Offset of the identifier of the first volume descriptor: sector 16 of
/// 2048-byte sectors, after the one-byte descriptor type.
const VOLUME_ID_OFFSET: u64 = 16 * 2048 + 1;

/// Whether the file looks like an optical disc image: ISO 9660 (which UDF
/// images such as the Windows ISOs also carry as a bridge) or pure UDF.
pub fn is_disc_image(path: &Path) -> io::Result<bool> {
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(VOLUME_ID_OFFSET))?;
    let mut id = [0u8; 5];
    match file.read_exact(&mut id) {
        Ok(()) => Ok(matches!(&id, b"CD001" | b"BEA01")),
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(e) => Err(e),
    }
}

/// Streams `source` through SHA-256 and, if `copy` is given, writes the same
/// bytes there. Returns the lowercase hex digest and the size.
pub fn hash_file(source: &Path, mut copy: Option<&mut File>) -> io::Result<(String, u64)> {
    let mut file = File::open(source)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut size = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        if let Some(out) = copy.as_deref_mut() {
            out.write_all(&buf[..n])?;
        }
        size += n as u64;
    }
    if let Some(out) = copy {
        out.sync_all()?;
    }
    let digest = hasher.finalize();
    Ok((digest.iter().map(|b| format!("{b:02x}")).collect(), size))
}

/// Copies `source` to `target` (which must not exist) while hashing it. The
/// copy is written under a temporary name and renamed when complete, so an
/// interrupted copy never looks like a finished medium.
fn copy_hashing(source: &Path, target: &Path) -> io::Result<(String, u64)> {
    let mut part = target.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    let mut out = File::create_new(&part)?;
    let hashed = hash_file(source, Some(&mut out));
    // Closed before the rename or the removal: Windows refuses both on an
    // open file.
    drop(out);
    let result = hashed.and_then(|h| std::fs::rename(&part, target).map(|()| h));
    if result.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    result
}

fn media_target(id: &str) -> Option<String> {
    Some(format!("media:{id}"))
}

fn check_name(name: &str) -> Result<()> {
    if name.trim().is_empty() || name.trim() != name {
        return Err(ControllerError::invalid(format!(
            "media name {name:?} must not be empty or start or end with spaces"
        )));
    }
    if name.chars().count() > MAX_MEDIA_NAME || name.chars().any(char::is_control) {
        return Err(ControllerError::invalid(format!(
            "media name {name:?} is too long (at most {MAX_MEDIA_NAME} characters) or \
             contains control characters"
        )));
    }
    Ok(())
}

/// The VMs whose configuration has `path` as a CD-ROM.
fn users_of(store: &Store, path: &Path) -> Result<Vec<VmRecord>> {
    Ok(store
        .list_vms()?
        .into_iter()
        .filter(|vm| vm.config.cdroms.iter().any(|c| c == path))
        .collect())
}

fn view(store: &Store, media: MediaRecord) -> Result<MediaView> {
    let used_by = users_of(store, &media.path)?
        .into_iter()
        .map(|vm| vm.config.name)
        .collect();
    Ok(MediaView {
        present: media.path.is_file(),
        id: media.id,
        name: media.name,
        path: media.path,
        managed: media.managed,
        sha256: media.sha256,
        size_bytes: media.size_bytes,
        imported_ms: media.imported_ms,
        used_by,
    })
}

/// What `media.add` found out before taking the store lock again.
struct Prepared {
    id: String,
    name: String,
    path: PathBuf,
    sha256: String,
    size_bytes: u64,
}

impl Controller {
    /// A medium by its exact name, else by an id prefix of at least
    /// [`MIN_MEDIA_PREFIX`] characters.
    pub(crate) fn find_media(store: &Store, reference: &str) -> Result<MediaRecord> {
        let mut named = store.media_by_name(reference)?;
        if named.len() == 1 {
            return Ok(named.remove(0));
        }
        let prefix = reference.to_ascii_lowercase();
        if prefix.len() < MIN_MEDIA_PREFIX {
            return Err(ControllerError::NotFound(format!(
                "no media named {reference:?} (an id needs at least {MIN_MEDIA_PREFIX} \
                 characters)"
            )));
        }
        let mut found = store.media_with_prefix(&prefix)?;
        match found.len() {
            1 => Ok(found.remove(0)),
            0 => Err(ControllerError::NotFound(format!(
                "no media named {reference:?} or with that id"
            ))),
            n => Err(ControllerError::invalid(format!(
                "{n} media have ids starting with {prefix:?}; give more characters"
            ))),
        }
    }

    /// The catalog entries of a VM's CD-ROMs, in drive order.
    pub(crate) fn media_refs(store: &Store, vm: &VmRecord) -> Result<Vec<MediaRef>> {
        if vm.config.cdroms.is_empty() {
            return Ok(Vec::new());
        }
        let catalog = store.list_media()?;
        Ok(vm
            .config
            .cdroms
            .iter()
            .map(|path| {
                let entry = catalog.iter().find(|m| &m.path == path);
                MediaRef {
                    id: entry.map(|m| m.id.clone()),
                    name: entry.map(|m| m.name.clone()),
                    path: path.clone(),
                    present: path.is_file(),
                }
            })
            .collect())
    }

    pub fn list_media(&self) -> Result<Vec<MediaView>> {
        let store = self.store();
        store
            .list_media()?
            .into_iter()
            .map(|m| view(&store, m))
            .collect()
    }

    pub fn show_media(&self, reference: &str) -> Result<MediaView> {
        let store = self.store();
        let media = Self::find_media(&store, reference)?;
        view(&store, media)
    }

    /// Adds an ISO image to the catalog: referenced in place, or copied into
    /// the data directory with `copy`.
    pub fn add_media(&self, client: &Caller, req: &AddMedia) -> Result<MediaView> {
        let prepared = self
            .host_path(client, &req.path, "the image")
            .and_then(|path| {
                self.prepare_media(&AddMedia {
                    path,
                    ..req.clone()
                })
            });
        let mut store = self.store();
        // The target is named only on success: a refused medium has no record.
        self.audited(&mut store, client, "media.add", None, |store| {
            let p = prepared?;
            let undo = |p: &Prepared| {
                if req.copy {
                    let _ = remove_file(&p.path);
                }
            };
            // Checked again: another client may have added the same medium
            // while this one was hashing.
            if let Some(existing) = store.media_by_sha256(&p.sha256)?.first() {
                undo(&p);
                return Err(ControllerError::Conflict(format!(
                    "the catalog already has this image as {:?} (media:{})",
                    existing.name, existing.id
                )));
            }
            if !store.media_by_name(&p.name)?.is_empty() {
                undo(&p);
                return Err(ControllerError::Conflict(format!(
                    "a medium named {:?} already exists; choose another name",
                    p.name
                )));
            }
            let record = store
                .insert_media(&NewMedia {
                    id: p.id.clone(),
                    name: p.name.clone(),
                    path: p.path.clone(),
                    managed: req.copy,
                    sha256: p.sha256.clone(),
                    size_bytes: p.size_bytes,
                })
                .inspect_err(|_| undo(&p))?;
            let detail = format!(
                "{} {}, {}, sha256 {}",
                if req.copy {
                    "copied from"
                } else {
                    "referenced at"
                },
                req.path.display(),
                format_size(p.size_bytes),
                p.sha256
            );
            Ok((view(store, record)?, media_target(&p.id), Some(detail)))
        })
    }

    /// Checks the request, then hashes (and copies) the file without the
    /// store lock.
    fn prepare_media(&self, req: &AddMedia) -> Result<Prepared> {
        if !req.path.is_absolute() {
            return Err(ControllerError::invalid(format!(
                "the image path must be absolute: {}",
                req.path.display()
            )));
        }
        if !req.path.is_file() {
            return Err(ControllerError::NotFound(format!(
                "no file at {}",
                req.path.display()
            )));
        }
        let is_iso = is_disc_image(&req.path).map_err(|e| {
            ControllerError::Failed(format!("cannot read {}: {e}", req.path.display()))
        })?;
        if !is_iso {
            return Err(ControllerError::invalid(format!(
                "{} is not an ISO 9660 or UDF image; disk images are imported as VMs \
                 (vm.import)",
                req.path.display()
            )));
        }
        let name = match &req.name {
            Some(n) => n.clone(),
            None => req
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        };
        check_name(&name)?;
        let id = {
            let store = self.store();
            if !store.media_by_name(&name)?.is_empty() {
                return Err(ControllerError::Conflict(format!(
                    "a medium named {name:?} already exists; choose another name"
                )));
            }
            if !req.copy
                && let Some(existing) = store.list_media()?.into_iter().find(|m| m.path == req.path)
            {
                return Err(ControllerError::Conflict(format!(
                    "{} is already in the catalog as {:?} (media:{})",
                    req.path.display(),
                    existing.name,
                    existing.id
                )));
            }
            store.new_id()?
        };
        let (path, hashed) = if req.copy {
            let path = self.layout.media_dir().join(format!("{id}.iso"));
            let hashed = copy_hashing(&req.path, &path);
            (path, hashed)
        } else {
            (req.path.clone(), hash_file(&req.path, None))
        };
        let (sha256, size_bytes) = hashed.map_err(|e| {
            ControllerError::Failed(format!("cannot read {}: {e}", req.path.display()))
        })?;
        Ok(Prepared {
            id,
            name,
            path,
            sha256,
            size_bytes,
        })
    }

    /// Removes a medium from the catalog. A copied (managed) file is deleted;
    /// a referenced file is left alone. Refused while a VM uses the medium.
    pub fn remove_media(&self, client: &Caller, reference: &str) -> Result<MediaDeleted> {
        let mut store = self.store();
        let found = Self::find_media(&store, reference);
        let target = found.as_ref().ok().and_then(|m| media_target(&m.id));
        self.audited(&mut store, client, "media.remove", target, |store| {
            let media = found?;
            let users = users_of(store, &media.path)?;
            if !users.is_empty() {
                let names: Vec<String> = users
                    .iter()
                    .map(|vm| format!("{:?}", vm.config.name))
                    .collect();
                return Err(ControllerError::Conflict(format!(
                    "medium {:?} is attached to VM {}; detach it first",
                    media.name,
                    names.join(", ")
                )));
            }
            store.delete_media(&media.id)?;
            let mut leftover = Vec::new();
            if media.managed && remove_file(&media.path).is_err() {
                leftover.push(media.path.clone());
            }
            let detail = format!(
                "{:?}, {}",
                media.name,
                if media.managed {
                    "copy deleted"
                } else {
                    "referenced file kept"
                }
            );
            Ok((
                MediaDeleted {
                    id: media.id,
                    name: media.name,
                    file_deleted: media.managed && leftover.is_empty(),
                    leftover_files: leftover,
                },
                None,
                Some(detail),
            ))
        })
    }

    /// Hashes the medium's file again and compares it with the recorded
    /// SHA-256. Reads only; not audited.
    pub fn verify_media(&self, reference: &str) -> Result<MediaCheck> {
        let media = Self::find_media(&self.store(), reference)?;
        let (actual, problem) = match hash_file(&media.path, None) {
            Ok((sha, size)) if sha == media.sha256 && size == media.size_bytes => (Some(sha), None),
            Ok((sha, _)) => (
                Some(sha),
                Some("the file changed since it was added".to_owned()),
            ),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                (None, Some("the file is missing".to_owned()))
            }
            Err(e) => (None, Some(format!("the file cannot be read: {e}"))),
        };
        Ok(MediaCheck {
            ok: problem.is_none(),
            id: media.id,
            name: media.name,
            path: media.path,
            sha256: media.sha256,
            actual_sha256: actual,
            problem,
        })
    }

    /// Attaches a catalog medium to a stopped VM as its next CD-ROM, and
    /// optionally makes the VM boot from CD-ROM.
    pub fn attach_media(&self, client: &Caller, req: &AttachMedia) -> Result<VmDetail> {
        let mut store = self.store();
        let vm = Self::find_vm(&store, &req.vm);
        let target = vm.as_ref().ok().and_then(|vm| vm_target(&vm.id));
        self.audited(&mut store, client, "vm.attach_media", target, |store| {
            let vm = vm?;
            crate::ensure_free(store, &vm, crate::Actor::Client)?;
            ensure_inactive(&vm, "changing its media")?;
            let media = Self::find_media(store, &req.media)?;
            if !media.path.is_file() {
                return Err(ControllerError::NotFound(format!(
                    "the file of medium {:?} is missing: {}",
                    media.name,
                    media.path.display()
                )));
            }
            if vm.config.cdroms.contains(&media.path) {
                return Err(ControllerError::Conflict(format!(
                    "medium {:?} is already attached to VM {:?}",
                    media.name, vm.config.name
                )));
            }
            let mut config = vm.config.clone();
            config.cdroms.push(media.path.clone());
            if req.boot {
                config.boot = BootDevice::Cdrom;
            }
            refuse_invalid(&config)?;
            store.update_vm_config(&vm.id, &config)?;
            let mut detail = format!("media:{} ({:?})", media.id, media.name);
            if req.boot {
                detail.push_str(", boots from CD-ROM");
            }
            let vm = store
                .vm(&vm.id)?
                .ok_or_else(|| ControllerError::Internal("VM vanished".into()))?;
            Ok((Self::detail(store, vm)?, None, Some(detail)))
        })
    }

    /// Detaches a medium from a stopped VM. When its last CD-ROM goes and it
    /// booted from CD-ROM, it boots from its disk again.
    pub fn detach_media(&self, client: &Caller, vm: &str, media: &str) -> Result<VmDetail> {
        let mut store = self.store();
        let vm = Self::find_vm(&store, vm);
        let target = vm.as_ref().ok().and_then(|vm| vm_target(&vm.id));
        self.audited(&mut store, client, "vm.detach_media", target, |store| {
            let vm = vm?;
            crate::ensure_free(store, &vm, crate::Actor::Client)?;
            ensure_inactive(&vm, "changing its media")?;
            // A path the catalog no longer knows can still be detached by
            // giving it verbatim.
            let (path, label) = match Self::find_media(store, media) {
                Ok(m) => (m.path, format!("media:{} ({:?})", m.id, m.name)),
                Err(e) => {
                    let path = PathBuf::from(media);
                    if !vm.config.cdroms.contains(&path) {
                        return Err(e);
                    }
                    let label = path.display().to_string();
                    (path, label)
                }
            };
            let mut config = vm.config.clone();
            let before = config.cdroms.len();
            config.cdroms.retain(|c| c != &path);
            if config.cdroms.len() == before {
                return Err(ControllerError::Conflict(format!(
                    "{label} is not attached to VM {:?}",
                    vm.config.name
                )));
            }
            let mut detail = label;
            if config.cdroms.is_empty() && config.boot == BootDevice::Cdrom {
                config.boot = BootDevice::Disk;
                detail.push_str(", boots from disk again");
            }
            refuse_invalid(&config)?;
            store.update_vm_config(&vm.id, &config)?;
            let vm = store
                .vm(&vm.id)?
                .ok_or_else(|| ControllerError::Internal("VM vanished".into()))?;
            Ok((Self::detail(store, vm)?, None, Some(detail)))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("avm-media-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn hashes_and_copies() {
        let dir = temp("hash");
        let src = dir.join("abc");
        std::fs::write(&src, b"abc").unwrap();
        // FIPS 180-2 test vector for "abc".
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(hash_file(&src, None).unwrap(), (abc.to_owned(), 3));
        let dst = dir.join("copy.iso");
        assert_eq!(copy_hashing(&src, &dst).unwrap().0, abc);
        assert_eq!(std::fs::read(&dst).unwrap(), b"abc");
        assert!(!dir.join("copy.iso.part").exists());
        // Never overwrites a leftover partial copy, and cleans nothing it
        // did not create.
        std::fs::write(dir.join("again.iso.part"), b"x").unwrap();
        assert!(copy_hashing(&src, &dir.join("again.iso")).is_err());
        assert!(dir.join("again.iso.part").exists());
        assert!(!dir.join("again.iso").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recognizes_disc_images() {
        let dir = temp("iso");
        let mut iso = vec![0u8; 17 * 2048];
        iso[16 * 2048] = 1;
        iso[16 * 2048 + 1..16 * 2048 + 6].copy_from_slice(b"CD001");
        let mut udf = iso.clone();
        udf[16 * 2048 + 1..16 * 2048 + 6].copy_from_slice(b"BEA01");
        let mut qcow = iso.clone();
        qcow[16 * 2048 + 1..16 * 2048 + 6].copy_from_slice(b"QFI\xfb\0");
        for (name, bytes, expected) in [
            ("iso", &iso[..], true),
            ("udf", &udf[..], true),
            ("other", &qcow[..], false),
            ("short", &b"CD001"[..], false),
        ] {
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            assert_eq!(is_disc_image(&path).unwrap(), expected, "{name}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
