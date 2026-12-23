// SPDX-License-Identifier: Apache-2.0

//! Disk usage of the data directory (`storage.usage`, Phase 5 slice 9,
//! `PHASE5_PLAN.md` D7).
//!
//! Every template, VM, disk, test run and medium is one item with the
//! bytes its files really take: on Linux the allocated blocks, so a thin
//! qcow2 counts what it uses; on Windows the file length, which for qcow2
//! files (not sparse there) is the same. Whatever else lies in the data
//! directory (the database, temporary files) is `other_bytes`. Nothing is
//! deleted here: cleanup goes through each kind's own delete method, so
//! every refusal (a disk still attached, a template still used) holds.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use avm_domain::host_resources::free_disk_bytes;
use serde::Serialize;

use crate::{Controller, Result};

/// One item of `storage.usage`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UsageItem {
    /// `template`, `vm`, `disk`, `run` or `media`.
    pub kind: &'static str,
    pub id: String,
    pub name: String,
    /// Bytes its files take on the host.
    pub bytes: u64,
    /// The VM a disk is attached to (`vm.delete` removes it with the VM).
    pub vm_id: Option<String>,
    /// The run a VM or disk belongs to (a run's disposable VM).
    pub run_id: Option<String>,
    /// That run has not ended: its VM goes with it and cannot be deleted
    /// on its own yet.
    pub run_active: bool,
    /// For media: A-VM's own copy, deleted when the medium is removed.
    pub managed: bool,
    /// For media: `true` when the file is A-VM's copy in the data directory.
    /// A medium that is the user's own file frees no space when removed.
    pub in_data_dir: bool,
    /// A short state: a template's or VM's state, a run's state.
    pub state: Option<String>,
}

/// `storage.usage`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StorageUsage {
    pub data_dir: PathBuf,
    /// Free bytes on the data directory's file system, for the user.
    pub free_bytes: Option<u64>,
    /// Bytes of all items inside the data directory.
    pub items_bytes: u64,
    /// Bytes in the data directory that belong to no item.
    pub other_bytes: u64,
    pub items: Vec<UsageItem>,
}

/// Bytes a file takes on the host. On Windows this is the file length:
/// qcow2 files are not sparse there, but a sparse file would count its full
/// length.
pub(crate) fn file_bytes(meta: &fs::Metadata) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.blocks().saturating_mul(512)
    }
    #[cfg(not(unix))]
    {
        meta.len()
    }
}

/// How a path is compared: Windows paths ignore case, so stored paths
/// spelled differently from the data directory (`e:\` and `E:\`) still
/// match.
fn key(path: &Path) -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(path.to_string_lossy().to_lowercase())
    } else {
        path.to_path_buf()
    }
}

/// Bytes under `path` (a file or a directory), without following links and
/// without the files in `skip` (compared by [`key`]). A path that is gone
/// counts 0.
fn tree_bytes(path: &Path, skip: &HashSet<PathBuf>) -> u64 {
    if skip.contains(&key(path)) {
        return 0;
    }
    let Ok(meta) = fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.is_file() {
        return file_bytes(&meta);
    }
    if !meta.is_dir() {
        return 0;
    }
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| tree_bytes(&e.path(), skip))
        .fold(0u64, u64::saturating_add)
}

fn is_inside(path: &Path, root: &Path) -> bool {
    key(path).starts_with(key(root))
}

impl Controller {
    /// `storage.usage`. Reads the records under the store lock and sizes the
    /// files after it, so a large data directory does not hold up others.
    pub fn storage_usage(&self) -> Result<StorageUsage> {
        let (templates, vms, disks, runs, media) = {
            let store = self.store();
            (
                store.list_templates()?,
                store.list_vms()?,
                store.list_disks()?,
                store.list_runs(u32::MAX)?,
                store.list_media()?,
            )
        };
        let layout = self.layout();
        let root = layout.root().to_path_buf();
        // Disks are counted once, as disks, wherever they lie.
        let disk_paths: HashSet<PathBuf> = disks.iter().map(|d| key(&d.path)).collect();
        let run_active = |run: Option<&String>| {
            run.is_some_and(|id| runs.iter().any(|r| &r.id == id && !r.state.is_final()))
        };
        let mut items = Vec::new();
        let mut counted: Vec<PathBuf> = Vec::new();

        for t in &templates {
            let dir = layout
                .template_dir(&t.id)
                .unwrap_or_else(|_| t.disk_path.clone());
            let mut bytes = tree_bytes(&dir, &disk_paths);
            if !is_inside(&t.disk_path, &dir) {
                bytes = bytes.saturating_add(tree_bytes(&t.disk_path, &disk_paths));
                counted.push(t.disk_path.clone());
            }
            counted.push(dir);
            items.push(UsageItem {
                kind: "template",
                id: t.id.clone(),
                name: t.name.clone(),
                bytes,
                vm_id: None,
                run_id: None,
                run_active: false,
                managed: false,
                in_data_dir: true,
                state: Some(t.state.as_str().to_owned()),
            });
        }
        for vm in &vms {
            let Ok(dir) = layout.vm_dir(&vm.id) else {
                continue;
            };
            items.push(UsageItem {
                kind: "vm",
                id: vm.id.clone(),
                name: vm.config.name.clone(),
                bytes: tree_bytes(&dir, &disk_paths),
                vm_id: None,
                run_id: vm.run_id.clone(),
                run_active: run_active(vm.run_id.as_ref()),
                managed: false,
                in_data_dir: true,
                state: Some(vm.state.to_string()),
            });
            counted.push(dir);
        }
        for d in &disks {
            let owner = d
                .vm_id
                .as_ref()
                .and_then(|id| vms.iter().find(|v| &v.id == id));
            let file = d
                .path
                .file_name()
                .map_or_else(|| d.id.clone(), |n| n.to_string_lossy().into_owned());
            items.push(UsageItem {
                kind: "disk",
                id: d.id.clone(),
                name: owner.map_or(file, |vm| vm.config.name.clone()),
                bytes: tree_bytes(&d.path, &HashSet::new()),
                vm_id: d.vm_id.clone(),
                run_id: owner.and_then(|vm| vm.run_id.clone()),
                run_active: run_active(owner.and_then(|vm| vm.run_id.as_ref())),
                managed: false,
                in_data_dir: is_inside(&d.path, &root),
                state: None,
            });
        }
        for r in &runs {
            let Ok(dir) = layout.run_dir(&r.id) else {
                continue;
            };
            items.push(UsageItem {
                kind: "run",
                id: r.id.clone(),
                name: r.suite_name.clone(),
                bytes: tree_bytes(&dir, &disk_paths),
                vm_id: None,
                run_id: None,
                run_active: !r.state.is_final(),
                managed: false,
                in_data_dir: true,
                state: Some(r.state.as_str().to_owned()),
            });
            counted.push(dir);
        }
        for m in &media {
            let inside = m.managed && is_inside(&m.path, &root);
            let bytes = tree_bytes(&m.path, &HashSet::new());
            if inside {
                counted.push(m.path.clone());
            }
            items.push(UsageItem {
                kind: "media",
                id: m.id.clone(),
                name: m.name.clone(),
                bytes,
                vm_id: None,
                run_id: None,
                run_active: false,
                managed: m.managed,
                in_data_dir: inside,
                state: None,
            });
        }

        let items_bytes = items
            .iter()
            .filter(|i| i.in_data_dir)
            .map(|i| i.bytes)
            .fold(0u64, u64::saturating_add);
        // Everything in the data directory, minus what the items hold.
        let mut skip: HashSet<PathBuf> = counted.iter().map(|p| key(p)).collect();
        skip.extend(disk_paths.iter().cloned());
        let other_bytes = tree_bytes(&root, &skip);
        let free_bytes = match free_disk_bytes(&root) {
            Ok(b) => Some(b),
            Err(e) => {
                eprintln!(
                    "avm-controller: cannot read the free space of {}: {e}",
                    root.display()
                );
                None
            }
        };
        items.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.name.cmp(&b.name)));
        Ok(StorageUsage {
            data_dir: root,
            free_bytes,
            items_bytes,
            other_bytes,
            items,
        })
    }
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn tree_bytes_skips_listed_files_and_missing_paths() {
        let dir = std::env::temp_dir().join(format!("avm-usage-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("a"), vec![1u8; 10_000]).unwrap();
        fs::write(dir.join("sub").join("b"), vec![1u8; 20_000]).unwrap();
        let all = tree_bytes(&dir, &HashSet::new());
        assert!(all >= 30_000, "{all}");
        let skip: HashSet<PathBuf> = [key(&dir.join("sub").join("b"))].into_iter().collect();
        let part = tree_bytes(&dir, &skip);
        assert!(part >= 10_000 && part < all, "{part} of {all}");
        assert_eq!(tree_bytes(&dir.join("gone"), &HashSet::new()), 0);
        if cfg!(windows) {
            // Stored paths may spell the data directory differently.
            let upper = PathBuf::from(dir.to_string_lossy().to_uppercase());
            assert!(is_inside(&upper.join("a"), &dir));
            let skip: HashSet<PathBuf> = [key(&upper.join("sub").join("b"))].into_iter().collect();
            assert_eq!(tree_bytes(&dir, &skip), part);
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
