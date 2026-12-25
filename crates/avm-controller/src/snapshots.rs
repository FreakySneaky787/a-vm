// SPDX-License-Identifier: Apache-2.0

//! Snapshots of stopped VMs (ADR-0035).
//!
//! A snapshot is one inside the VM's qcow2 file, named after its id, plus
//! copies of the firmware's variables and the TPM's state in
//! `vms/<vm>/snapshots/<id>/`. The slow steps run without the store lock:
//! the VM is claimed ([`Live::busy`]) meanwhile, and the store records each
//! operation before its first change, so an interrupted one can be undone
//! (taking, deleting) or repeated (going back).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, MutexGuard, PoisonError};
use std::time::Duration;

use avm_domain::{ClientKind, ConfigIssue, VmConfig};
use avm_storage::{
    DiskRecord, SnapshotRecord, SnapshotState, Store, VmRecord, create_private_dir, is_valid_id,
};

use crate::model::{CreateSnapshot, RestoreSnapshot, SnapshotRef, SnapshotView};
use crate::{
    Actor, Caller, Controller, ControllerError, Live, Result, VmDetail, ensure_inactive, vm_target,
};

/// The directory of a VM's snapshots, in the VM's directory.
const SNAPSHOTS_DIR: &str = "snapshots";
/// The TPM's state, in the VM's directory.
const TPM_DIR: &str = "tpm";
const UEFI_VARS_PREFIX: &str = "uefi-vars.";
/// How often, and how far apart, a new controller tries to remove what the
/// previous one left.
const TIDY_TRIES: u32 = 20;
const TIDY_PAUSE: Duration = Duration::from_millis(500);

/// A VM claimed for a slow operation; freed when dropped.
pub(crate) struct Busy {
    live: Arc<Live>,
    vm_id: String,
}

impl Drop for Busy {
    fn drop(&mut self) {
        self.live.busy().remove(&self.vm_id);
    }
}

/// An import, a media copy or a runtime install; ended when dropped. No
/// VM is claimed for it: its rows appear only when it is done.
pub(crate) struct Copying(Arc<Live>);

impl Drop for Copying {
    fn drop(&mut self) {
        self.0.copies.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Live {
    pub(crate) fn copying(self: &Arc<Self>) -> Copying {
        self.copies.fetch_add(1, Ordering::SeqCst);
        Copying(Arc::clone(self))
    }

    pub(crate) fn busy(&self) -> MutexGuard<'_, HashMap<String, &'static str>> {
        self.busy.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether `actor` may act on the VM: it belongs to no other active test
    /// run (ADR-0024), and no slow operation runs on it. While a test run is
    /// queued or running, clients may look at its disposable VM but not
    /// change it or act inside it.
    pub(crate) fn ensure_unclaimed(
        &self,
        store: &Store,
        vm: &VmRecord,
        actor: Actor<'_>,
    ) -> Result<()> {
        if let Some(run) = store.active_run_of_vm(&vm.id)?
            && actor != Actor::Run(&run)
        {
            return Err(ControllerError::InvalidState(format!(
                "VM {:?} belongs to test run {}, which is still active; cancel the run or wait \
                 for it",
                vm.config.name,
                &run[..8.min(run.len())]
            )));
        }
        if let Some(what) = self.busy().get(&vm.id) {
            return Err(ControllerError::InvalidState(format!(
                "VM {:?} is busy: {what}; wait until that has ended",
                vm.config.name
            )));
        }
        Ok(())
    }

    /// [`Live::ensure_unclaimed`], and the VM is whole: no return to a
    /// snapshot was interrupted. Everything that uses or changes a VM checks
    /// this; only going back and deleting are possible without it.
    pub(crate) fn ensure_free(&self, store: &Store, vm: &VmRecord, actor: Actor<'_>) -> Result<()> {
        self.ensure_unclaimed(store, vm, actor)?;
        ensure_whole(store, vm)
    }

    /// Claims a VM that is off for a slow operation. `what` completes "the
    /// VM is busy: …".
    pub(crate) fn claim(
        self: &Arc<Self>,
        store: &Store,
        vm: &VmRecord,
        what: &'static str,
    ) -> Result<Busy> {
        self.ensure_unclaimed(store, vm, Actor::Client)?;
        ensure_inactive(vm, "this")?;
        // Its QEMU may still be ending.
        if self.runs().contains_key(&vm.id) {
            return Err(ControllerError::InvalidState(format!(
                "VM {:?} is still stopping",
                vm.config.name
            )));
        }
        Ok(self.occupy(&vm.id, what))
    }

    /// Enters `vm_id` into the busy set without any check.
    pub(crate) fn occupy(self: &Arc<Self>, vm_id: &str, what: &'static str) -> Busy {
        self.busy().insert(vm_id.to_owned(), what);
        Busy {
            live: Arc::clone(self),
            vm_id: vm_id.to_owned(),
        }
    }
}

/// Refuses a VM whose return to a snapshot was interrupted.
fn ensure_whole(store: &Store, vm: &VmRecord) -> Result<()> {
    match interrupted_return(store, &vm.id)? {
        Some(name) => Err(ControllerError::InvalidState(format!(
            "VM {:?}: {}",
            vm.config.name,
            go_back_again(&name)
        ))),
        None => Ok(()),
    }
}

fn go_back_again(snapshot: &str) -> String {
    format!("going back to {snapshot:?} was interrupted; go back to it again")
}

/// The name of the snapshot the VM was going back to, if that did not end.
fn interrupted_return(store: &Store, vm_id: &str) -> Result<Option<String>> {
    let Some(id) = store.restoring(vm_id)? else {
        return Ok(None);
    };
    Ok(Some(
        store
            .snapshots_of_vm(vm_id)?
            .into_iter()
            .find(|s| s.id == id)
            .map_or(id, |s| s.name),
    ))
}

/// What `vm.show` says about a VM's snapshots: the snapshots, the one an
/// interrupted return was going to, and why the VM cannot start then.
pub(crate) fn views(
    store: &Store,
    vm_id: &str,
) -> Result<(Vec<SnapshotView>, Option<String>, Option<ConfigIssue>)> {
    let snapshots = store
        .snapshots_of_vm(vm_id)?
        .into_iter()
        .map(SnapshotView::from)
        .collect();
    let restoring = interrupted_return(store, vm_id)?;
    let issue = restoring.as_deref().map(|name| ConfigIssue {
        field: "snapshot",
        message: go_back_again(name),
    });
    Ok((snapshots, restoring, issue))
}

/// The firmware variables and the TPM state in `dir`.
fn state_files(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(UEFI_VARS_PREFIX) || name == TPM_DIR {
            found.push(entry.path());
        }
    }
    Ok(found)
}

/// Copies a file or a directory with everything in it. The copy is on the
/// disk when this returns: the store records it as whole next, and must not
/// be ahead of it after a power failure.
pub(crate) fn copy_all(from: &Path, to: &Path) -> std::io::Result<()> {
    if !from.is_dir() {
        let mut source = std::fs::File::open(from)?;
        let mut copy = std::fs::File::create(to)?;
        copy.set_permissions(source.metadata()?.permissions())?;
        std::io::copy(&mut source, &mut copy)?;
        return copy.sync_all();
    }
    create_private_dir(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        copy_all(&entry.path(), &to.join(entry.file_name()))?;
    }
    sync_dir(to)
}

/// Writes a directory's entries to the disk. Windows has no such call; NTFS
/// keeps them in its journal.
fn sync_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    std::fs::File::open(dir)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

fn remove_all(path: &Path) -> std::io::Result<()> {
    if path.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

/// Makes the firmware variables and the TPM state in `to` those in `from`.
/// Both files appear only at a VM's first start: what `from` lacks is
/// removed from `to`.
pub(crate) fn replace_state(from: &Path, to: &Path) -> std::io::Result<()> {
    if to.is_dir() {
        for old in state_files(to)? {
            remove_all(&old)?;
        }
    }
    if from.is_dir() {
        for path in state_files(from)? {
            if let Some(name) = path.file_name() {
                copy_all(&path, &to.join(name))?;
            }
        }
    }
    if to.is_dir() {
        sync_dir(to)?;
    }
    Ok(())
}

fn check_name(name: &str) -> Result<()> {
    // The rule for VM names, applied by the VM configuration itself.
    match VmConfig::with_defaults(name, avm_domain::GuestOs::Linux)
        .validate_definition()
        .errors
        .into_iter()
        .find(|i| i.field == "name")
    {
        Some(issue) => Err(ControllerError::invalid(format!(
            "the snapshot's name: {}",
            issue.message
        ))),
        None => Ok(()),
    }
}

/// A snapshot of `vm_id` by name, else by id.
fn find_snapshot(store: &Store, vm: &VmRecord, reference: &str) -> Result<SnapshotRecord> {
    let mut all = store.snapshots_of_vm(&vm.id)?;
    let found = all
        .iter()
        .position(|s| s.name == reference)
        .or_else(|| all.iter().position(|s| s.id == reference));
    match found {
        Some(i) => Ok(all.swap_remove(i)),
        None => Err(ControllerError::NotFound(format!(
            "VM {:?} has no snapshot {reference:?}",
            vm.config.name
        ))),
    }
}

/// The VM's system disk.
pub(crate) fn system_disk(store: &Store, vm: &VmRecord) -> Result<DiskRecord> {
    let path = vm.config.system_disk.as_ref().map(|d| &d.path);
    store
        .disks_of_vm(&vm.id)?
        .into_iter()
        .find(|d| Some(&d.path) == path)
        .ok_or_else(|| {
            ControllerError::InvalidState(format!("VM {:?} has no system disk", vm.config.name))
        })
}

impl Controller {
    /// The snapshots of a VM, newest first.
    pub fn list_snapshots(&self, vm: &str) -> Result<Vec<SnapshotView>> {
        let store = self.store();
        let vm = Self::find_vm(&store, vm)?;
        Ok(store
            .snapshots_of_vm(&vm.id)?
            .into_iter()
            .map(SnapshotView::from)
            .collect())
    }

    /// Finds the VM and claims it, then runs `op` without the store lock,
    /// writes the audit event and returns the VM as `vm.show` has it.
    fn snapshot_op(
        &self,
        client: &Caller,
        action: &str,
        vm: &str,
        what: &'static str,
        op: impl FnOnce(&VmRecord) -> Result<String>,
    ) -> Result<VmDetail> {
        let found = {
            let store = self.store();
            Self::find_vm(&store, vm)
                .map(|vm| (vm_target(&vm.id), self.live.claim(&store, &vm, what), vm))
        };
        let (target, id, result) = match found {
            Err(e) => (None, None, Err(e)),
            Ok((target, Err(e), _)) => (target, None, Err(e)),
            Ok((target, Ok(busy), vm)) => {
                let result = op(&vm);
                drop(busy);
                (target, Some(vm.id), result)
            }
        };
        let detail = result.as_ref().ok().cloned();
        self.audit_result(client, action, target, result.as_ref().map(|_| ()), detail)?;
        result?;
        self.show_vm(&id.unwrap_or_default())
    }

    /// Takes a snapshot of a VM that is off: its disk, its firmware's
    /// variables and its TPM's state. Settings and CD-ROMs are not part of
    /// it.
    pub fn create_snapshot(&self, client: &Caller, req: &CreateSnapshot) -> Result<VmDetail> {
        self.snapshot_op(
            client,
            "snapshot.create",
            &req.vm,
            "a snapshot is being taken",
            |vm| {
                ensure_whole(&self.store(), vm)?;
                self.tidy(vm);
                self.take_snapshot(vm, &req.name)
                    .map(|s| format!("{:?} ({})", s.name, s.id))
            },
        )
    }

    /// Takes a VM that is off back to a snapshot. Everything since then is
    /// lost, unless `snapshot_first` saves it.
    pub fn restore_snapshot(&self, client: &Caller, req: &RestoreSnapshot) -> Result<VmDetail> {
        self.snapshot_op(
            client,
            "snapshot.restore",
            &req.vm,
            "it is going back to a snapshot",
            |vm| {
                self.tidy(vm);
                self.go_back(vm, &req.snapshot, req.snapshot_first)
            },
        )
    }

    /// Deletes a snapshot. The VM's current state stays as it is.
    pub fn delete_snapshot(&self, client: &Caller, req: &SnapshotRef) -> Result<VmDetail> {
        self.snapshot_op(
            client,
            "snapshot.delete",
            &req.vm,
            "a snapshot is being deleted",
            |vm| {
                let (snapshot, disk) = {
                    let store = self.store();
                    ensure_whole(&store, vm)?;
                    (
                        find_snapshot(&store, vm, &req.snapshot)?,
                        system_disk(&store, vm)?,
                    )
                };
                self.discard(&snapshot, &disk.path)?;
                Ok(format!("{:?} ({})", snapshot.name, snapshot.id))
            },
        )
    }

    fn snapshot_dir(&self, snapshot: &SnapshotRecord) -> Result<PathBuf> {
        if !is_valid_id(&snapshot.id) {
            return Err(ControllerError::Internal(format!(
                "invalid snapshot id {:?}",
                snapshot.id
            )));
        }
        Ok(self
            .own_vm_dir(&snapshot.vm_id)?
            .join(SNAPSHOTS_DIR)
            .join(&snapshot.id))
    }

    pub(crate) fn own_vm_dir(&self, vm_id: &str) -> Result<PathBuf> {
        self.layout
            .vm_dir(vm_id)
            .map_err(|e| ControllerError::Internal(e.to_string()))
    }

    /// Records and takes a snapshot of a claimed VM. A failed one is removed
    /// again, or stays unfinished if even that fails.
    fn take_snapshot(&self, vm: &VmRecord, name: &str) -> Result<SnapshotRecord> {
        check_name(name)?;
        let (snapshot, disk) = {
            let mut store = self.store();
            let disk = system_disk(&store, vm)?;
            let snapshot = store
                .insert_snapshot(&vm.id, &disk.id, name, disk.size_bytes)
                .map_err(|e| match e {
                    avm_storage::StorageError::Conflict(_) => ControllerError::Conflict(format!(
                        "VM {:?} already has a snapshot named {name:?}",
                        vm.config.name
                    )),
                    other => other.into(),
                })?;
            (snapshot, disk)
        };
        let taken = (|| {
            let dir = self.snapshot_dir(&snapshot)?;
            let vm_dir = self.own_vm_dir(&vm.id)?;
            create_private_dir(&dir)
                .and_then(|()| replace_state(&vm_dir, &dir))
                .map_err(|e| {
                    ControllerError::Failed(format!("saving the firmware's state: {e}"))
                })?;
            self.images
                .snapshot_create(&disk.path, &snapshot.id)
                .map_err(ControllerError::Failed)?;
            self.store()
                .set_snapshot_state(&snapshot.id, SnapshotState::Ready)?;
            Ok(())
        })();
        match taken {
            Ok(()) => Ok(snapshot),
            Err(e) => {
                let _ = self.discard(&snapshot, &disk.path);
                Err(e)
            }
        }
    }

    /// `before-going-back`, or with a number behind it when that is taken.
    fn unused_name(&self, vm: &VmRecord) -> Result<String> {
        const NAME: &str = "before-going-back";
        let taken = self.store().snapshots_of_vm(&vm.id)?;
        let free = |name: &String| !taken.iter().any(|s| s.name.eq_ignore_ascii_case(name));
        Ok(std::iter::once(NAME.to_owned())
            .chain((2..).map(|n| format!("{NAME}-{n}")))
            .find(free)
            .expect("the numbers do not end"))
    }

    fn go_back(&self, vm: &VmRecord, reference: &str, snapshot_first: bool) -> Result<String> {
        let (snapshot, disk, interrupted) = {
            let store = self.store();
            (
                find_snapshot(&store, vm, reference)?,
                system_disk(&store, vm)?,
                store.restoring(&vm.id)?.is_some(),
            )
        };
        if snapshot.state != SnapshotState::Ready {
            return Err(ControllerError::InvalidState(format!(
                "snapshot {:?} is unfinished; delete it",
                snapshot.name
            )));
        }
        // Everything that can be known before the first change.
        let dir = self.snapshot_dir(&snapshot)?;
        let tags = self
            .images
            .snapshot_tags(&disk.path)
            .map_err(ControllerError::Failed)?;
        if !tags.contains(&snapshot.id) || !dir.is_dir() {
            return Err(ControllerError::Failed(format!(
                "the files of snapshot {:?} are missing; it can only be deleted",
                snapshot.name
            )));
        }
        let mut detail = format!("to {:?} ({})", snapshot.name, snapshot.id);
        let mut saved_as = String::new();
        if snapshot_first {
            if interrupted {
                return Err(ControllerError::InvalidState(
                    "going back was interrupted, so the current state is incomplete and \
                     cannot be saved; go back without a snapshot of it"
                        .into(),
                ));
            }
            let name = self.unused_name(vm)?;
            let saved = self.take_snapshot(vm, &name).map_err(|e| {
                ControllerError::Failed(format!(
                    "the current state could not be saved, so nothing was changed: {e}"
                ))
            })?;
            detail.push_str(&format!(", after saving {:?}", saved.name));
            saved_as = format!("; the state before is saved as {:?}", saved.name);
        }
        self.store().begin_restore(&vm.id, &snapshot.id)?;
        self.images
            .snapshot_apply(&disk.path, &snapshot.id)
            .and_then(|()| {
                replace_state(&dir, &self.own_vm_dir(&vm.id).map_err(|e| e.to_string())?)
                    .map_err(|e| format!("restoring the firmware's state: {e}"))
            })
            .map_err(|e| {
                ControllerError::Failed(format!("{}: {e}{saved_as}", go_back_again(&snapshot.name)))
            })?;
        self.store().finish_restore(&vm.id)?;
        Ok(detail)
    }

    /// Removes a snapshot from the disk, its files and its record, in that
    /// order. It is marked `deleting` first; on error it stays, unfinished.
    fn discard(&self, snapshot: &SnapshotRecord, disk: &Path) -> Result<()> {
        // Reading the tags first finds a disk or a runtime that cannot be
        // used before the snapshot is given up.
        let tags = self
            .images
            .snapshot_tags(disk)
            .map_err(ControllerError::Failed)?;
        self.store()
            .set_snapshot_state(&snapshot.id, SnapshotState::Deleting)?;
        if tags.contains(&snapshot.id) {
            self.images
                .snapshot_delete(disk, &snapshot.id)
                .map_err(ControllerError::Failed)?;
        }
        let dir = self.snapshot_dir(snapshot)?;
        if dir.exists() {
            std::fs::remove_dir_all(&dir).map_err(|e| {
                ControllerError::Failed(format!("cannot remove {}: {e}", dir.display()))
            })?;
        }
        self.store().delete_snapshot(&snapshot.id)?;
        Ok(())
    }

    /// Removes what interrupted operations left of a claimed VM's snapshots.
    /// What cannot be removed stays listed as unfinished.
    fn tidy(&self, vm: &VmRecord) {
        let (unfinished, disk) = {
            let store = self.store();
            let unfinished: Vec<_> = store
                .snapshots_of_vm(&vm.id)
                .unwrap_or_default()
                .into_iter()
                .filter(|s| s.state != SnapshotState::Ready)
                .collect();
            match system_disk(&store, vm) {
                Ok(disk) if !unfinished.is_empty() => (unfinished, disk),
                _ => return,
            }
        };
        for snapshot in unfinished {
            if self.discard(&snapshot, &disk.path).is_ok() {
                let _ = self.audit_result(
                    &Caller::of(ClientKind::Avmd),
                    "snapshot.delete",
                    vm_target(&vm.id),
                    Ok(()),
                    Some(format!("{:?}, unfinished", snapshot.name)),
                );
            }
        }
    }

    /// Before an operation that snapshots stand in the way of: removes the
    /// VM's unfinished ones.
    pub(crate) fn tidy_vm(&self, reference: &str) {
        let claimed = {
            let store = self.store();
            let Ok(vm) = Self::find_vm(&store, reference) else {
                return;
            };
            let unfinished = store.unfinished_snapshots().unwrap_or_default();
            if !unfinished.iter().any(|s| s.vm_id == vm.id) {
                return;
            }
            self.live
                .claim(&store, &vm, "an unfinished snapshot is being removed")
                .map(|busy| (busy, vm))
        };
        if let Ok((_busy, vm)) = claimed {
            self.tidy(&vm);
        }
    }

    /// Removes what the previous controller left unfinished: snapshots, half
    /// clones and the disks and keys of template builds. Can take a while: `avmd` runs it beside serving its
    /// clients. It tries for some seconds, because a `qemu-img` that was
    /// killed with the previous `avmd` can hold its files a little longer.
    pub fn tidy_unfinished(&self) {
        for _ in 0..TIDY_TRIES {
            let (vms, clones) = {
                let mut store = self.store();
                let _ = self.sweep_clones(&mut store);
                let mut vms: Vec<String> = store
                    .unfinished_snapshots()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|s| s.vm_id)
                    .collect();
                vms.sort();
                vms.dedup();
                (vms, store.pending_clones().unwrap_or_default().len())
            };
            let builds_tidy = self.tidy_failed_builds();
            if vms.is_empty() && clones == 0 && builds_tidy {
                return;
            }
            for vm in &vms {
                self.tidy_vm(vm);
            }
            std::thread::sleep(TIDY_PAUSE);
        }
        eprintln!(
            "avm-controller: some unfinished snapshots, copies or template builds could not be removed"
        );
    }

    /// Refuses `what` while the VM has snapshots.
    pub(crate) fn refuse_with_snapshots(store: &Store, vm: &VmRecord, what: &str) -> Result<()> {
        let n = store.snapshots_of_vm(&vm.id)?.len();
        if n == 0 {
            return Ok(());
        }
        Err(ControllerError::Conflict(format!(
            "VM {:?} has {n} snapshot{}; delete {} before {what}",
            vm.config.name,
            if n == 1 { "" } else { "s" },
            if n == 1 { "it" } else { "them" },
        )))
    }

    /// Operations that keep `avmd` from its idle exit: snapshots, clones,
    /// imports, media copies and runtime installs under way.
    pub fn active_operations(&self) -> usize {
        self.live.busy().len() + self.live.copies.load(Ordering::SeqCst)
    }
}
