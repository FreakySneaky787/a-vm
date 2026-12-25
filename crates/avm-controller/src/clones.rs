// SPDX-License-Identifier: Apache-2.0

//! Clones: independent copies of stopped VMs (ADR-0035).
//!
//! A clone of a VM from a template is an overlay on the same template that
//! holds only the differences; any other clone stands alone. The store knows
//! the clone's ids and name before its first file exists, so whatever an
//! interrupted copy leaves can be found and removed.

use std::path::{Path, PathBuf};

use avm_domain::{ClientKind, DiskConfig, format_size, host_resources};
use avm_qemu::image::COPY_CANCELLED;
use avm_storage::{
    AuditEvent, DiskRecord, GuestAccess, NewDisk, OverlayBase, PendingClone, Store, VmRecord,
    create_private_dir,
};

use crate::model::CloneVm;
use crate::snapshots::{Busy, copy_all, replace_state, system_disk};
use crate::storage::file_bytes;
use crate::{Actor, vm_target};
use crate::{Caller, Controller, ControllerError, Result, VmDetail, refuse_invalid, remove_file};

pub(crate) const COPYING: &str = "it is being copied";

/// What a clone is made from.
struct Source {
    vm: VmRecord,
    disk: DiskRecord,
    access: Option<GuestAccess>,
    /// Keeps the source as it is while it is copied.
    _busy: Busy,
}

impl Controller {
    /// Copies a VM that is off into a new VM named `req.name`: settings,
    /// disk, firmware variables, TPM state and A-VM's access to the guest,
    /// but not its snapshots, logs or link to a test run. `progress` gets
    /// the percentage and cancels the copy when it returns `false`; a failed
    /// or cancelled clone leaves nothing behind.
    pub fn clone_vm(
        &self,
        client: &Caller,
        req: &CloneVm,
        progress: &mut dyn FnMut(f64) -> bool,
    ) -> Result<VmDetail> {
        let mut target = None;
        let result = self.copy_vm(req, progress, &mut target);
        if let Ok((vm, _)) = &result {
            Self::note_maker(&self.store(), client, &vm.id);
        }
        let detail = result.as_ref().ok().map(|(_, detail)| detail.clone());
        self.audit_result(
            client,
            "vm.clone",
            target,
            result.as_ref().map(|_| ()),
            detail,
        )?;
        self.show_vm(&result?.0.id)
    }

    /// `target` names the source for the audit log, then the clone.
    fn copy_vm(
        &self,
        req: &CloneVm,
        progress: &mut dyn FnMut(f64) -> bool,
        target: &mut Option<String>,
    ) -> Result<(VmRecord, String)> {
        let source = {
            let store = self.store();
            let vm = Self::find_vm(&store, &req.vm)?;
            *target = vm_target(&vm.id);
            self.live.ensure_free(&store, &vm, Actor::Client)?;
            let busy = self.live.claim(&store, &vm, COPYING)?;
            let mut named = vm.config.clone();
            named.name = req.name.clone();
            refuse_invalid(&named)?;
            Source {
                disk: system_disk(&store, &vm)?,
                access: store.guest_access(&vm.id)?,
                vm,
                _busy: busy,
            }
        };
        let (clone, _busy) = {
            let mut store = self.store();
            self.check_room(&store, &source.disk.path)?;
            // A half clone whose files could not be removed before.
            self.sweep_clones(&mut store)?;
            let clone = store.begin_clone(&req.name)?;
            let busy = self.live.occupy(&clone.vm_id, COPYING);
            (clone, busy)
        };
        match self.copy_files(&source, &clone, progress) {
            Ok(vm) => {
                *target = vm_target(&vm.id);
                let detail = format!(
                    "{:?}, a copy of {:?} (vm:{}), disk {} ({})",
                    vm.config.name,
                    source.vm.config.name,
                    source.vm.id,
                    clone.disk_id,
                    format_size(source.disk.size_bytes)
                );
                Ok((vm, detail))
            }
            Err(e) => {
                let mut store = self.store();
                if let Err(left) = self.remove_half_clone(&mut store, &clone) {
                    return Err(ControllerError::Failed(format!("{e}; {left}")));
                }
                Err(e)
            }
        }
    }

    /// The copy needs at most what the source's file takes (which includes
    /// the snapshots that are not copied), and leaves `min_free_disk`.
    pub(crate) fn check_room(&self, store: &Store, disk: &Path) -> Result<()> {
        let failed = |e: std::io::Error| {
            ControllerError::Failed(format!("cannot check the disk space: {e}"))
        };
        let need = file_bytes(&std::fs::metadata(disk).map_err(failed)?);
        let keep = Self::ceilings_in(store)?.min_free_disk;
        let free = host_resources::free_disk_bytes(self.layout.root()).map_err(failed)?;
        if need.saturating_add(keep) > free {
            return Err(ControllerError::InvalidState(format!(
                "not enough disk space for a copy: it needs up to {}, and A-VM keeps {} free, \
                 but only {} are left",
                format_size(need),
                format_size(keep),
                format_size(free)
            )));
        }
        Ok(())
    }

    fn copy_files(
        &self,
        source: &Source,
        clone: &PendingClone,
        progress: &mut dyn FnMut(f64) -> bool,
    ) -> Result<VmRecord> {
        let failed =
            |e: std::io::Error| ControllerError::Failed(format!("copying the VM's files: {e}"));
        let from = self.own_vm_dir(&source.vm.id)?;
        let to = self.own_vm_dir(&clone.vm_id)?;
        create_private_dir(&to).map_err(failed)?;
        replace_state(&from, &to).map_err(failed)?;

        let mut config = source.vm.config.clone();
        config.name = clone.name.clone();
        if let Some(guest) = &mut config.guest
            && let Some(seed) = &guest.seed_dir
        {
            // The seed keeps its instance id: to cloud-init the clone is the
            // system it already set up.
            let copy = to.join("seed");
            copy_all(seed, &copy).map_err(failed)?;
            guest.seed_dir = Some(copy);
        }
        let access = match &source.access {
            Some(a) => {
                let key = self.layout.guest_key_path(&clone.vm_id).map_err(failed)?;
                copy_all(&a.key_path, &key).map_err(failed)?;
                if with_pub(&a.key_path).is_file() {
                    copy_all(&with_pub(&a.key_path), &with_pub(&key)).map_err(failed)?;
                }
                Some(GuestAccess {
                    key_path: key,
                    host_public_key: a.host_public_key.clone(),
                })
            }
            None => None,
        };

        let path = self.layout.disk_path(&clone.disk_id).map_err(failed)?;
        config.system_disk = source.vm.config.system_disk.as_ref().map(|d| DiskConfig {
            path: path.clone(),
            bus: d.bus,
        });
        refuse_invalid(&config)?;
        let base = source.disk.base.clone().map(|(path, sha512)| OverlayBase {
            path,
            sha512,
            template_id: source.disk.template_id.clone(),
        });
        self.images
            .copy(
                &source.disk.path,
                base.as_ref().map(|b| b.path.as_path()),
                &path,
                progress,
            )
            .map_err(ControllerError::Failed)?;
        // The last moment to cancel: from here on the clone exists.
        if !progress(100.0) {
            return Err(ControllerError::Failed(COPY_CANCELLED.into()));
        }
        let disk = NewDisk {
            id: clone.disk_id.clone(),
            path,
            size_bytes: source.disk.size_bytes,
        };
        Ok(self
            .store()
            .finish_clone(clone, &config, &disk, base.as_ref(), access.as_ref())?)
    }

    /// Deletes the files of a clone that did not finish, by the ids recorded
    /// before they were made, then its record. Nothing else is touched.
    fn remove_half_clone(&self, store: &mut Store, clone: &PendingClone) -> Result<()> {
        let disk = self
            .layout
            .disk_path(&clone.disk_id)
            .map_err(|e| ControllerError::Internal(e.to_string()))?;
        let dir = self.own_vm_dir(&clone.vm_id)?;
        let removed = remove_file(&disk).and_then(|()| {
            if dir.exists() {
                std::fs::remove_dir_all(&dir)
            } else {
                Ok(())
            }
        });
        if let Err(e) = removed {
            return Err(ControllerError::Failed(format!(
                "files of the unfinished copy {:?} could not be removed: {e}",
                clone.name
            )));
        }
        Ok(store.abandon_clone(&clone.vm_id)?)
    }

    /// Removes the clones nobody is copying any more. One whose files cannot
    /// be removed now keeps its record, for the next try.
    pub(crate) fn sweep_clones(&self, store: &mut Store) -> Result<()> {
        for clone in store.pending_clones()? {
            if self.live.busy().contains_key(&clone.vm_id) {
                continue;
            }
            if self.remove_half_clone(store, &clone).is_err() {
                continue;
            }
            store.append_audit(&AuditEvent {
                client: ClientKind::Avmd,
                client_detail: None,
                action: "vm.clone".into(),
                target: None,
                ok: false,
                detail: Some(format!("the unfinished copy {:?} was removed", clone.name)),
            })?;
        }
        Ok(())
    }
}

pub(crate) fn with_pub(key: &Path) -> PathBuf {
    let mut name = key.as_os_str().to_owned();
    name.push(".pub");
    name.into()
}
