// SPDX-License-Identifier: Apache-2.0

//! A-VM use cases (Phase 1 slices 4 to 8; `PHASE1_PLAN.md` §5).
//!
//! [`Controller`] is the only place that changes VMs, disks and the audit
//! log. `avmd` maps JSON-RPC methods onto it, and the MCP server and the
//! desktop app reach the same operations through `avmd`, so no client
//! duplicates this logic (docs/DEVELOPMENT.md).
//!
//! Rules this slice enforces:
//! - A stored VM definition passes [`VmConfig::validate_definition`]; it may
//!   still lack a system disk or ISO, which [`VmDetail::not_ready`] reports.
//! - VMs and disks change only while the VM is not active.
//! - Disks grow only; shrinking would destroy guest data.
//! - Every operation that changes something is recorded in the audit log,
//!   successful or not, with the client kind from the IPC handshake.
//!
//! The store sits behind one mutex. Operations are short, except `qemu-img`
//! calls, which hold it for up to a few seconds; the VM supervisor of slice
//! 5 must not wait on it.

mod access;
mod bootloader;
mod clones;
mod console;
mod cuts;
mod desktop;
mod diagnostics;
mod doctor;
mod engine;
mod error;
mod excerpts;
mod exec;
mod exports;
mod find;
mod guest;
mod images;
mod import;
mod inputplan;
mod install;
mod iso9660;
mod keys;
mod layers;
mod lifecycle;
mod liveiso;
mod mcp;
mod media;
mod model;
mod password;
mod project;
mod reports;
mod runs;
mod runtimes;
mod screen;
mod serialshell;
mod serialtransfer;
mod settings;
mod snapshots;
mod storage;
mod suites;
mod support;
mod templates;
mod transfer;

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard};

use avm_domain::units::{MIB, TIB};
use avm_domain::{ClientKind, DiskConfig, VmConfig, format_size};
use avm_storage::{
    AuditEvent, DataLayout, DiskDisposal, DiskRecord, NewDisk, Store, VmRecord, is_valid_id,
};
use avm_vm::Backend;

pub use access::Caller;
pub use cuts::{Cut, CutFrom, PictureCut, RunPicture};
pub use desktop::{GuestLogin, GuestOpen, LoggedIn, Opened};
pub use diagnostics::MAX_LOG_LINES;
pub use doctor::{CheckStatus, DoctorCheck, DoctorReport};
pub use engine::{
    AssertionView, DEFAULT_RUN_LIST, MAX_RUN_LIST, RunEvent, RunStepView, RunSuite, RunTargetView,
    RunView,
};
pub use error::{ControllerError, Result};
pub use exec::{
    DEFAULT_EXEC_TIMEOUT_SECS, ExecEvent, ExecOutcome, ExecResult, ExecShell, GuestExec,
    GuestProcess, MAX_COMMAND_BYTES, MAX_EXEC_TIMEOUT_SECS, MAX_KEPT_OUTPUT, OutputStream,
    OutputView,
};
pub use guest::{
    DEFAULT_READY_TIMEOUT_SECS, GuestChannel, GuestReady, GuestTarget, MAX_READY_TIMEOUT_SECS,
    OpenSshChannel, ssh_failure_reason,
};
pub use images::{DiskImages, ImageInfo, QemuImg, RuntimeInfo};
pub use import::IMPORT_FORMATS;
pub use install::{
    DISTRIBUTION_HINT, INSTALL_FREE_BYTES, INSTALL_MARKER, InstallProgress, InstallableRuntime,
    InstallerError, NoInstaller, RuntimeInstalled, RuntimeInstaller, SystemInstaller,
};
pub use keys::{KeyGen, KeyPair, SshKeygen};
pub use layers::{DEFAULT_SETUP_TIMEOUT_SECS, MAX_SETUP_SCRIPT_BYTES, MAX_TEMPLATE_LAYERS};
pub use mcp::{MCP_DISABLED_HINT, McpStatus};
pub use media::{MAX_MEDIA_NAME, MIN_MEDIA_PREFIX, hash_file, is_disc_image};
pub use model::{
    AddMedia, AttachMedia, AuditQuery, AuditView, CloneVm, CreateDisk, CreateSnapshot,
    CreateTemplate, CreateVm, CreateVmFromTemplate, DiskDeleted, DiskView, ExportVm, GuestView,
    ImportVm, LastErrorView, LiveIsoView, LogView, MediaCheck, MediaDeleted, MediaRef, MediaView,
    ReadinessView, RestoreSnapshot, ShutdownVm, SnapshotRef, SnapshotView, TemplateDeleted,
    TemplateView, VmChanges, VmDeleted, VmDetail, VmEvent, VmExported, VmLogs, VmLogsRequest,
    VmSummary,
};
pub use password::{GuestSetPassword, MAX_PASSWORD_WAIT_SECS, PasswordSet};
pub use project::{DetectProject, MAX_DETECT_READ_BYTES, ProjectDetection, Starter, StarterSuite};
pub use reports::{
    DEFAULT_HISTORY_RUNS, DEFAULT_REPORT_BYTES, MAX_HISTORY_RUNS, RunDeleted, RunReportText,
};
pub use runtimes::{
    MIN_RUNTIME_PREFIX, QemuRuntimes, RuntimeFacts, RuntimeList, RuntimeVerification, RuntimeView,
    Runtimes,
};
pub use screen::{
    InputDone, MAX_STILL_WAIT_SECS, Picture, ScreenRequest, ScreenUse, ScreenView, VmInput,
};
pub use settings::SettingView;
pub use storage::{StorageUsage, UsageItem};
pub use suites::{ParsedSuite, RenderedSuite, SuiteCheck, TargetCheck, ValidateSuite};
pub use support::{ReportHost, ReportRequest, ReportText};
pub use templates::{
    DEFAULT_BUILD_TIMEOUT_SECS, DEFAULT_GUEST_USER, MAX_BUILD_TIMEOUT_SECS, MIN_TEMPLATE_PREFIX,
};
pub use transfer::{
    DEFAULT_TRANSFER_TIMEOUT_SECS, GuestDownload, GuestUpload, MAX_EXCLUDES,
    MAX_TRANSFER_TIMEOUT_SECS, TransferProgress, TransferResult, glob_match,
};

/// Smallest disk A-VM creates.
pub const MIN_DISK_BYTES: u64 = MIB;
/// Largest disk A-VM creates or grows to.
pub const MAX_DISK_BYTES: u64 = 64 * TIB;
/// Shortest disk id prefix accepted as a reference.
pub const MIN_DISK_PREFIX: usize = 4;
/// Most audit events one `audit.list` returns.
pub const MAX_AUDIT_LIMIT: u32 = 1000;
/// How many audit events `audit.list` returns without a `limit`.
pub const DEFAULT_AUDIT_LIMIT: u32 = 50;

/// Checks a requested disk size.
pub fn check_disk_size(size_bytes: u64) -> Result<()> {
    if !(MIN_DISK_BYTES..=MAX_DISK_BYTES).contains(&size_bytes) {
        return Err(ControllerError::invalid(format!(
            "disk size {} is outside {} to {}",
            format_size(size_bytes),
            format_size(MIN_DISK_BYTES),
            format_size(MAX_DISK_BYTES)
        )));
    }
    if !size_bytes.is_multiple_of(512) {
        return Err(ControllerError::invalid(format!(
            "disk size {size_bytes} bytes is not a multiple of 512"
        )));
    }
    Ok(())
}

/// Who acts on a VM: a client, or the test run that owns it (ADR-0024).
/// The run is passed by the engine only, never taken from a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Actor<'a> {
    Client,
    Run(&'a str),
}

fn ensure_inactive(vm: &VmRecord, what: &str) -> Result<()> {
    if vm.state.is_active() {
        return Err(ControllerError::InvalidState(format!(
            "VM {:?} is {}; stop it before {what}",
            vm.config.name, vm.state
        )));
    }
    Ok(())
}

fn refuse_invalid(config: &VmConfig) -> Result<()> {
    let v = config.validate_definition();
    if v.is_ok() {
        Ok(())
    } else {
        Err(ControllerError::Invalid {
            message: format!("the configuration of VM {:?} is invalid", config.name),
            issues: v.errors,
        })
    }
}

/// Removes a file A-VM owns; a missing file is fine.
fn remove_file(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Names for a message, each in quotation marks: a problem report replaces
/// what stands in them (`avm_domain::report`).
fn quoted(names: &[String]) -> String {
    let names: Vec<String> = names.iter().map(|n| format!("{n:?}")).collect();
    names.join(", ")
}

fn vm_target(id: &str) -> Option<String> {
    Some(format!("vm:{id}"))
}

fn disk_target(id: &str) -> Option<String> {
    Some(format!("disk:{id}"))
}

/// The A-VM use cases over one data directory.
///
/// Dropping the controller force-stops the VMs it runs and waits for their
/// supervisors.
pub struct Controller {
    layout: DataLayout,
    live: Arc<Live>,
    images: Arc<dyn DiskImages>,
    backend: Arc<dyn Backend>,
    /// SSH keys for guest access.
    keygen: Arc<dyn KeyGen>,
    /// Probes and commands of the guest channel.
    channel: Arc<dyn GuestChannel>,
    /// The QEMU runtimes; `images` and `backend` use the selected one.
    runtimes: Box<dyn Runtimes>,
    /// Per-user runtime directory; each running VM gets `vms/<id>` in it
    /// for its control sockets.
    run_root: PathBuf,
    /// Guest tools fetched by A-VM's scripts (the Win32-OpenSSH MSI).
    guest_tools: Option<PathBuf>,
    /// Downloads and runs pinned runtime installers (ADR-0032).
    installer: Box<dyn RuntimeInstaller>,
}

/// State shared with the VM supervisors. Lock order: `store` before `runs`;
/// nothing waits for a supervisor while holding either (ADR-0016).
struct Live {
    store: Mutex<Store>,
    runs: Mutex<HashMap<String, lifecycle::RunEntry>>,
    subscribers: Mutex<Vec<Sender<VmEvent>>>,
    /// Running and finished template builds of this controller.
    templates: Mutex<HashMap<String, templates::TemplateJob>>,
    /// Running guest commands, by exec id.
    execs: Mutex<HashMap<String, exec::ExecEntry>>,
    /// Test runs of this controller that have not ended, by run id.
    test_runs: Mutex<HashMap<String, engine::RunJob>>,
    /// The scheduler's queue and its running target jobs (ADR-0025).
    slots: Mutex<engine::Slots>,
    slots_changed: std::sync::Condvar,
    /// Runtime directories `runtime.install` has claimed and not finished
    /// (ADR-0032): not listed as runtimes yet, still listed as installable.
    installing: Mutex<Vec<PathBuf>>,
    /// Versions `runtime.verify` found for runtimes that are not recorded
    /// (found by the search, never selected): shown in `runtime.list` until
    /// the controller ends. Recorded runtimes keep theirs in the store.
    checked_versions: Mutex<Vec<(PathBuf, String)>>,
    /// VMs a snapshot or clone operation works on without the store lock,
    /// with what it does (ADR-0035), and the ids of clones being copied.
    busy: Mutex<HashMap<String, &'static str>>,
    /// Imports, media copies and runtime installs under way.
    copies: std::sync::atomic::AtomicUsize,
}

impl Controller {
    /// Opens the data directory (creating it if needed), migrates the
    /// database and runs crash recovery (ADR-0011): VMs recorded as active
    /// cannot have a QEMU any more and become `crashed`. Returns the ids of
    /// those VMs. The stored runtime selection is applied to `runtimes`.
    pub fn open(
        layout: DataLayout,
        images: Box<dyn DiskImages>,
        backend: Arc<dyn Backend>,
        runtimes: Box<dyn Runtimes>,
        run_root: PathBuf,
    ) -> Result<(Self, Vec<String>)> {
        layout
            .create_dirs()
            .map_err(|e| ControllerError::Internal(format!("data directory: {e}")))?;
        let mut store = Store::open(layout.clone())?;
        let crashed = store.mark_active_vms_crashed()?;
        Self::recover_templates(&mut store)?;
        if let Some(selected) = store.selected_runtime()? {
            runtimes.select(Some(selected.dir));
        }
        for id in &crashed {
            store.append_audit(&AuditEvent {
                client: ClientKind::Avmd,
                client_detail: None,
                action: "vm.mark_crashed".into(),
                target: vm_target(id),
                ok: true,
                detail: Some("active when the previous controller ended".into()),
            })?;
            store.set_vm_last_error(
                id,
                "the controller (avmd) ended while the VM was active; QEMU ended with it",
            )?;
        }
        let ctl = Controller {
            layout,
            live: Arc::new(Live {
                store: Mutex::new(store),
                runs: Mutex::new(HashMap::new()),
                subscribers: Mutex::new(Vec::new()),
                templates: Mutex::new(HashMap::new()),
                execs: Mutex::new(HashMap::new()),
                test_runs: Mutex::new(HashMap::new()),
                slots: Mutex::new(engine::Slots::default()),
                slots_changed: std::sync::Condvar::new(),
                installing: Mutex::new(Vec::new()),
                checked_versions: Mutex::new(Vec::new()),
                busy: Mutex::new(HashMap::new()),
                copies: Default::default(),
            }),
            images: Arc::from(images),
            backend,
            keygen: Arc::new(SshKeygen),
            channel: Arc::new(OpenSshChannel),
            runtimes,
            run_root,
            guest_tools: None,
            installer: Box::new(SystemInstaller),
        };
        ctl.recover_runs()?;
        ctl.sweep_clones(&mut ctl.store())?;
        Ok((ctl, crashed))
    }

    /// Replaces the runtime installer (tests).
    pub fn with_installer(mut self, installer: Box<dyn RuntimeInstaller>) -> Self {
        self.installer = installer;
        self
    }

    /// Replaces the SSH key generator (tests).
    pub fn with_keygen(mut self, keygen: Box<dyn KeyGen>) -> Self {
        self.keygen = Arc::from(keygen);
        self
    }

    /// Sets the guest tools directory (`avm_guest::windows::
    /// default_guest_tools_dir`); Windows template builds take the
    /// Win32-OpenSSH MSI from it.
    pub fn with_guest_tools(mut self, dir: Option<PathBuf>) -> Self {
        self.guest_tools = dir;
        self
    }

    /// Replaces the guest channel (tests).
    pub fn with_channel(mut self, channel: Box<dyn GuestChannel>) -> Self {
        self.channel = Arc::from(channel);
        self
    }

    pub fn layout(&self) -> &DataLayout {
        &self.layout
    }

    fn store(&self) -> MutexGuard<'_, Store> {
        self.live.store()
    }

    /// Runs a changing operation and records it in the audit log. `target`
    /// names the resource if it is known before the operation runs; on
    /// success, the operation may return a better one together with a
    /// short detail.
    fn audited<T>(
        &self,
        store: &mut Store,
        client: &Caller,
        action: &str,
        target: Option<String>,
        op: impl FnOnce(&mut Store) -> Result<(T, Option<String>, Option<String>)>,
    ) -> Result<T> {
        let result = op(store);
        let (outcome, event) = match result {
            Ok((value, new_target, detail)) => (
                Ok(value),
                AuditEvent {
                    client: client.kind,
                    client_detail: client.agent.clone(),
                    action: action.into(),
                    target: new_target.or(target),
                    ok: true,
                    detail,
                },
            ),
            Err(e) => {
                let detail = Some(e.to_string());
                (
                    Err(e),
                    AuditEvent {
                        client: client.kind,
                        client_detail: client.agent.clone(),
                        action: action.into(),
                        target,
                        ok: false,
                        detail,
                    },
                )
            }
        };
        if let Err(audit) = store.append_audit(&event) {
            return Err(ControllerError::Internal(format!(
                "{action}: {} but the audit event could not be written: {audit}",
                if outcome.is_ok() {
                    "the operation succeeded"
                } else {
                    "the operation failed"
                }
            )));
        }
        outcome
    }

    // ---- Lookups ----------------------------------------------------------

    /// A VM by name, else by id.
    fn find_vm(store: &Store, reference: &str) -> Result<VmRecord> {
        if let Some(vm) = store.vm_by_name(reference)? {
            return Ok(vm);
        }
        if is_valid_id(reference)
            && let Some(vm) = store.vm(reference)?
        {
            return Ok(vm);
        }
        Err(ControllerError::NotFound(format!(
            "no VM named {reference:?}"
        )))
    }

    /// A disk by id or by a unique id prefix of at least
    /// [`MIN_DISK_PREFIX`] characters.
    fn find_disk(store: &Store, reference: &str) -> Result<DiskRecord> {
        let reference = reference.to_ascii_lowercase();
        if reference.len() < MIN_DISK_PREFIX {
            return Err(ControllerError::invalid(format!(
                "disk reference {reference:?} is too short: give at least {MIN_DISK_PREFIX} \
                 characters of the id"
            )));
        }
        let mut found = store.disks_with_prefix(&reference)?;
        match found.len() {
            1 => Ok(found.remove(0)),
            0 => Err(ControllerError::NotFound(format!(
                "no disk with id {reference:?}"
            ))),
            n => Err(ControllerError::invalid(format!(
                "{n} disks have ids starting with {reference:?}; give more characters"
            ))),
        }
    }

    fn detail(store: &Store, vm: VmRecord) -> Result<VmDetail> {
        let disks = store
            .disks_of_vm(&vm.id)?
            .into_iter()
            .map(DiskView::from)
            .collect();
        let media = Self::media_refs(store, &vm)?;
        let (snapshots, restoring, incomplete) = snapshots::views(store, &vm.id)?;
        let definition = vm.config.validate_definition();
        let mut not_ready = vm.config.check_bootable().errors;
        not_ready.extend(incomplete);
        let last_error = store.vm_last_error(&vm.id)?.map(|e| LastErrorView {
            at_ms: e.at_ms,
            message: e.message,
        });
        Ok(VmDetail {
            id: vm.id,
            state: vm.state,
            created_ms: vm.created_ms,
            updated_ms: vm.updated_ms,
            run_id: vm.run_id,
            warnings: definition.warnings,
            not_ready,
            snapshots,
            restoring,
            pid: None,
            ssh_port: None,
            screen_used: None,
            last_error,
            guest: None,
            live_iso: None,
            config: vm.config,
            media,
            disks,
        })
    }

    // ---- VMs --------------------------------------------------------------

    /// The VMs by name. The disposable VMs of test runs are listed only
    /// with `all` (ADR-0024).
    pub fn list_vms(&self, all: bool) -> Result<Vec<VmSummary>> {
        Ok(self
            .store()
            .list_vms()?
            .iter()
            .filter(|vm| all || vm.run_id.is_none())
            .map(VmSummary::from)
            .collect())
    }

    pub fn show_vm(&self, reference: &str) -> Result<VmDetail> {
        let store = self.store();
        let vm = Self::find_vm(&store, reference)?;
        let mut detail = Self::detail(&store, vm)?;
        detail.pid = self.live.pid(&detail.id);
        detail.screen_used = self.live.screen_used(&detail.id);
        detail.ssh_port = self.live.guest_run(&detail.id).map(|g| g.ssh_port);
        if let Some(g) = &detail.config.guest {
            // The template of the system disk, while it exists.
            let template = store
                .disks_of_vm(&detail.id)?
                .into_iter()
                .find_map(|d| d.template_id)
                .map(|t| store.template(&t))
                .transpose()?
                .flatten()
                .map(|t| t.name);
            detail.guest = Some(GuestView {
                profile: g.profile,
                user: g.user.clone(),
                template,
                readiness_check: guest::readiness_check(g),
                readiness: self.live.readiness(&detail.id),
            });
        }
        if let Some(live) = &detail.config.live_iso {
            detail.live_iso = Some(LiveIsoView {
                template: store.template(&live.template_id)?.map(|t| t.name),
                readiness_check: liveiso::readiness_check(live),
                login_user: live.login_user.clone(),
                readiness: self.live.readiness(&detail.id),
            });
        }
        Ok(detail)
    }

    pub fn create_vm(&self, client: &Caller, req: &CreateVm) -> Result<VmDetail> {
        let mut store = self.store();
        self.audited(&mut store, client, "vm.create", None, |store| {
            let mut config = VmConfig::with_defaults(&req.name, req.guest_os);
            if let Some(v) = req.vcpus {
                config.vcpus = v;
            }
            if let Some(m) = req.memory_mib {
                config.memory_mib = m;
            }
            if let Some(f) = req.firmware {
                config.firmware = f;
            }
            if let Some(d) = req.display {
                config.display = d;
            }
            // The medium is checked before anything is created.
            let cdrom = match &req.cdrom {
                Some(reference) => {
                    let media = Self::find_media(store, reference)?;
                    if !media.path.is_file() {
                        return Err(ControllerError::NotFound(format!(
                            "the file of medium {:?} is missing: {}",
                            media.name,
                            media.path.display()
                        )));
                    }
                    // The disk stays first: an empty disk falls through
                    // to the ISO, and after the installation the disk
                    // boots without detaching it (`avm_qemu` bootindex).
                    config.cdroms.push(media.path.clone());
                    // An installer needs a screen: Linux VMs default to
                    // none (cloud images), so a VM from an ISO gets one
                    // unless the request says otherwise.
                    if req.display.is_none() {
                        config.display = avm_domain::Display::Vga;
                    }
                    Some(media)
                }
                None => None,
            };
            let disk = match req.disk_size_bytes {
                Some(size) => {
                    check_disk_size(size)?;
                    let id = store.new_id()?;
                    let path = self
                        .layout
                        .disk_path(&id)
                        .map_err(|e| ControllerError::Internal(e.to_string()))?;
                    Some(NewDisk {
                        id,
                        path,
                        size_bytes: size,
                    })
                }
                None => {
                    if req.disk_bus.is_some() {
                        return Err(ControllerError::invalid("disk_bus needs disk_size_bytes"));
                    }
                    None
                }
            };
            let mut with_disk = config.clone();
            if let Some(d) = &disk {
                with_disk.system_disk = Some(DiskConfig {
                    path: d.path.clone(),
                    bus: req
                        .disk_bus
                        .unwrap_or_else(|| VmConfig::default_disk_bus(req.guest_os)),
                });
            }
            refuse_invalid(&with_disk)?;

            // The VM row first: it reserves the name before any file exists.
            let vm = store.insert_vm(&config)?;
            let mut detail = format!("{} vCPU, {} MiB", config.vcpus, config.memory_mib);
            if let Some(m) = &cdrom {
                detail.push_str(&format!(", boots from media:{} ({:?})", m.id, m.name));
            }
            if let Some(d) = &disk {
                let undo_vm = |store: &mut Store| {
                    let _ = store.delete_vm(&vm.id);
                };
                if let Err(e) = self.images.create(&d.path, d.size_bytes) {
                    undo_vm(store);
                    return Err(ControllerError::Failed(e));
                }
                if let Err(e) = store.insert_disk(d, Some((&vm.id, &with_disk))) {
                    let _ = remove_file(&d.path);
                    undo_vm(store);
                    return Err(e.into());
                }
                detail.push_str(&format!(", disk {} ({})", d.id, format_size(d.size_bytes)));
            }
            let vm = store
                .vm(&vm.id)?
                .ok_or_else(|| ControllerError::Internal("created VM vanished".into()))?;
            Self::note_maker(store, client, &vm.id);
            let target = vm_target(&vm.id);
            Ok((Self::detail(store, vm)?, target, Some(detail)))
        })
    }

    /// Remembers that an agent made a new VM: in it, `guest.login` may
    /// choose the password itself. What decides is the kind of the client,
    /// which an agent cannot choose. Should this fail, the VM counts as the
    /// user's, which is the safe side.
    pub(crate) fn note_maker(store: &Store, client: &Caller, vm_id: &str) {
        if client.is_agent() {
            let _ = store.set_vm_made_by_agent(vm_id, true);
        }
    }

    pub fn edit_vm(
        &self,
        client: &Caller,
        reference: &str,
        changes: &VmChanges,
    ) -> Result<VmDetail> {
        if changes.firmware.is_some() {
            self.tidy_vm(reference);
        }
        let mut store = self.store();
        let vm = Self::find_vm(&store, reference);
        let target = vm.as_ref().ok().and_then(|vm| vm_target(&vm.id));
        self.audited(&mut store, client, "vm.edit", target, |store| {
            let vm = vm?;
            self.live.ensure_free(store, &vm, Actor::Client)?;
            ensure_inactive(&vm, "editing it")?;
            let mut config = vm.config.clone();
            let changed = changes.apply(&mut config);
            if changed.is_empty() {
                return Err(ControllerError::invalid("nothing to change"));
            }
            if config.firmware != vm.config.firmware {
                Self::refuse_with_snapshots(store, &vm, "changing its firmware")?;
            }
            refuse_invalid(&config)?;
            store.update_vm_config(&vm.id, &config)?;
            let vm = store
                .vm(&vm.id)?
                .ok_or_else(|| ControllerError::Internal("edited VM vanished".into()))?;
            Ok((
                Self::detail(store, vm)?,
                None,
                Some(format!("changed {}", changed.join(", "))),
            ))
        })
    }

    /// Deletes a VM. Its disks are deleted with it, or kept detached with
    /// `keep_disks`, which a VM with snapshots does not allow. Its snapshots
    /// go with it.
    pub fn delete_vm(
        &self,
        client: &Caller,
        reference: &str,
        keep_disks: bool,
    ) -> Result<VmDeleted> {
        if keep_disks {
            self.tidy_vm(reference);
        }
        let mut store = self.store();
        let vm = Self::find_vm(&store, reference);
        let target = vm.as_ref().ok().and_then(|vm| vm_target(&vm.id));
        self.audited(&mut store, client, "vm.delete", target, |store| {
            let vm = vm?;
            self.live.ensure_unclaimed(store, &vm, Actor::Client)?;
            if keep_disks {
                Self::refuse_with_snapshots(store, &vm, "deleting it without its disks")?;
            }
            self.remove_vm(store, vm, keep_disks)
        })
    }

    /// Deletes an inactive VM's records, then its files. Returns the result
    /// and the audit detail.
    pub(crate) fn remove_vm(
        &self,
        store: &mut Store,
        vm: VmRecord,
        keep_disks: bool,
    ) -> Result<(VmDeleted, Option<String>, Option<String>)> {
        {
            ensure_inactive(&vm, "deleting it")?;
            let disposal = if keep_disks {
                DiskDisposal::Detach
            } else {
                DiskDisposal::Delete
            };
            // Records first, files second: a leftover file is harmless, a
            // record pointing at a deleted file is not.
            let snapshots = store.snapshots_of_vm(&vm.id)?.len();
            let disks = store.delete_vm_with_disks(&vm.id, disposal)?;
            let ids: Vec<String> = disks.iter().map(|d| d.id.clone()).collect();
            let mut leftover = Vec::new();
            if disposal == DiskDisposal::Delete {
                for d in &disks {
                    if remove_file(&d.path).is_err() {
                        leftover.push(d.path.clone());
                    }
                }
            }
            if let Ok(dir) = self.layout.vm_dir(&vm.id)
                && dir.exists()
                && std::fs::remove_dir_all(&dir).is_err()
            {
                leftover.push(dir);
            }
            let (deleted_disks, detached_disks) = match disposal {
                DiskDisposal::Delete => (ids, Vec::new()),
                DiskDisposal::Detach => (Vec::new(), ids),
            };
            let mut detail = format!("name {:?}", vm.config.name);
            if !deleted_disks.is_empty() {
                detail.push_str(&format!(", deleted disks {}", deleted_disks.join(", ")));
            }
            if !detached_disks.is_empty() {
                detail.push_str(&format!(", kept disks {}", detached_disks.join(", ")));
            }
            if snapshots > 0 {
                detail.push_str(&format!(", with {snapshots} snapshot(s)"));
            }
            if !leftover.is_empty() {
                detail.push_str(&format!(", {} file(s) left behind", leftover.len()));
            }
            Ok((
                VmDeleted {
                    id: vm.id,
                    name: vm.config.name,
                    deleted_disks,
                    detached_disks,
                    leftover_files: leftover,
                },
                None,
                Some(detail),
            ))
        }
    }

    // ---- Disks ------------------------------------------------------------

    pub fn list_disks(&self) -> Result<Vec<DiskView>> {
        Ok(self
            .store()
            .list_disks()?
            .into_iter()
            .map(DiskView::from)
            .collect())
    }

    pub fn show_disk(&self, reference: &str) -> Result<DiskView> {
        Ok(Self::find_disk(&self.store(), reference)?.into())
    }

    /// The VM a disk may be attached to: inactive and without a system disk
    /// (VM configuration v1 has exactly one disk slot).
    fn attachable_vm(&self, store: &Store, reference: &str) -> Result<VmRecord> {
        let vm = Self::find_vm(store, reference)?;
        self.live.ensure_free(store, &vm, Actor::Client)?;
        ensure_inactive(&vm, "changing its disks")?;
        if vm.config.system_disk.is_some() {
            return Err(ControllerError::Conflict(format!(
                "VM {:?} already has a system disk; detach it first",
                vm.config.name
            )));
        }
        Ok(vm)
    }

    fn with_system_disk(vm: &VmRecord, path: &Path, bus: Option<avm_domain::DiskBus>) -> VmConfig {
        let mut config = vm.config.clone();
        config.system_disk = Some(DiskConfig {
            path: path.to_path_buf(),
            bus: bus.unwrap_or_else(|| VmConfig::default_disk_bus(config.guest_os)),
        });
        config
    }

    pub fn create_disk(&self, client: &Caller, req: &CreateDisk) -> Result<DiskView> {
        let mut store = self.store();
        self.audited(&mut store, client, "disk.create", None, |store| {
            check_disk_size(req.size_bytes)?;
            let vm = match &req.vm {
                Some(r) => Some(self.attachable_vm(store, r)?),
                None if req.bus.is_some() => {
                    return Err(ControllerError::invalid("bus needs a VM to attach to"));
                }
                None => None,
            };
            let id = store.new_id()?;
            let path = self
                .layout
                .disk_path(&id)
                .map_err(|e| ControllerError::Internal(e.to_string()))?;
            let config = vm
                .as_ref()
                .map(|vm| Self::with_system_disk(vm, &path, req.bus));
            if let Some(c) = &config {
                refuse_invalid(c)?;
            }
            self.images
                .create(&path, req.size_bytes)
                .map_err(ControllerError::Failed)?;
            let new = NewDisk {
                id: id.clone(),
                path: path.clone(),
                size_bytes: req.size_bytes,
            };
            let attach = vm
                .as_ref()
                .zip(config.as_ref())
                .map(|(vm, c)| (vm.id.as_str(), c));
            let disk = match store.insert_disk(&new, attach) {
                Ok(d) => d,
                Err(e) => {
                    let _ = remove_file(&path);
                    return Err(e.into());
                }
            };
            let mut detail = format_size(req.size_bytes);
            if let Some(vm) = &vm {
                detail.push_str(&format!(", attached to vm:{}", vm.id));
            }
            Ok((DiskView::from(disk), disk_target(&id), Some(detail)))
        })
    }

    pub fn attach_disk(
        &self,
        client: &Caller,
        disk: &str,
        vm: &str,
        bus: Option<avm_domain::DiskBus>,
    ) -> Result<VmDetail> {
        let mut store = self.store();
        let found = Self::find_disk(&store, disk);
        let target = found.as_ref().ok().and_then(|d| disk_target(&d.id));
        self.audited(&mut store, client, "disk.attach", target, |store| {
            let disk = found?;
            if let Some(owner) = &disk.vm_id {
                return Err(ControllerError::Conflict(format!(
                    "disk {} is already attached to vm:{owner}",
                    disk.id
                )));
            }
            let vm = self.attachable_vm(store, vm)?;
            let config = Self::with_system_disk(&vm, &disk.path, bus);
            refuse_invalid(&config)?;
            store.attach_disk(&disk.id, &vm.id, &config)?;
            let vm = store
                .vm(&vm.id)?
                .ok_or_else(|| ControllerError::Internal("VM vanished".into()))?;
            let detail = format!("to vm:{}", vm.id);
            Ok((Self::detail(store, vm)?, None, Some(detail)))
        })
    }

    pub fn detach_disk(&self, client: &Caller, disk: &str) -> Result<VmDetail> {
        let owner = Self::find_disk(&self.store(), disk)
            .ok()
            .and_then(|d| d.vm_id);
        if let Some(vm) = owner {
            self.tidy_vm(&vm);
        }
        let mut store = self.store();
        let found = Self::find_disk(&store, disk);
        let target = found.as_ref().ok().and_then(|d| disk_target(&d.id));
        self.audited(&mut store, client, "disk.detach", target, |store| {
            let disk = found?;
            let Some(vm_id) = &disk.vm_id else {
                return Err(ControllerError::Conflict(format!(
                    "disk {} is not attached",
                    disk.id
                )));
            };
            let vm = store
                .vm(vm_id)?
                .ok_or_else(|| ControllerError::Internal(format!("VM {vm_id} vanished")))?;
            self.live.ensure_free(store, &vm, Actor::Client)?;
            ensure_inactive(&vm, "changing its disks")?;
            Self::refuse_with_snapshots(store, &vm, "detaching its disk")?;
            let mut config = vm.config.clone();
            if config.system_disk.as_ref().map(|d| &d.path) == Some(&disk.path) {
                config.system_disk = None;
            }
            store.detach_disk(&disk.id, &vm.id, &config)?;
            let vm = store
                .vm(&vm.id)?
                .ok_or_else(|| ControllerError::Internal("VM vanished".into()))?;
            let detail = format!("from vm:{}", vm.id);
            Ok((Self::detail(store, vm)?, None, Some(detail)))
        })
    }

    pub fn resize_disk(&self, client: &Caller, disk: &str, size_bytes: u64) -> Result<DiskView> {
        let mut store = self.store();
        let found = Self::find_disk(&store, disk);
        let target = found.as_ref().ok().and_then(|d| disk_target(&d.id));
        self.audited(&mut store, client, "disk.resize", target, |store| {
            let disk = found?;
            check_disk_size(size_bytes)?;
            if size_bytes <= disk.size_bytes {
                return Err(ControllerError::invalid(format!(
                    "disk {} has {}; it can only grow (shrinking would destroy guest data)",
                    disk.id,
                    format_size(disk.size_bytes)
                )));
            }
            if let Some(vm_id) = &disk.vm_id
                && let Some(vm) = store.vm(vm_id)?
            {
                self.live.ensure_free(store, &vm, Actor::Client)?;
                ensure_inactive(&vm, "resizing its disk")?;
            }
            self.images
                .resize(&disk.path, size_bytes)
                .map_err(ControllerError::Failed)?;
            store.set_disk_size(&disk.id, size_bytes)?;
            let detail = format!(
                "{} to {}",
                format_size(disk.size_bytes),
                format_size(size_bytes)
            );
            let disk = store
                .disk(&disk.id)?
                .ok_or_else(|| ControllerError::Internal("disk vanished".into()))?;
            Ok((DiskView::from(disk), None, Some(detail)))
        })
    }

    /// Deletes a detached disk and its file.
    pub fn delete_disk(&self, client: &Caller, disk: &str) -> Result<DiskDeleted> {
        let mut store = self.store();
        let found = Self::find_disk(&store, disk);
        let target = found.as_ref().ok().and_then(|d| disk_target(&d.id));
        self.audited(&mut store, client, "disk.delete", target, |store| {
            let disk = found?;
            if let Some(owner) = &disk.vm_id {
                return Err(ControllerError::Conflict(format!(
                    "disk {} is attached to vm:{owner}; detach it first",
                    disk.id
                )));
            }
            store.delete_disk(&disk.id)?;
            let mut leftover = Vec::new();
            if remove_file(&disk.path).is_err() {
                leftover.push(disk.path.clone());
            }
            let detail = format_size(disk.size_bytes);
            Ok((
                DiskDeleted {
                    id: disk.id,
                    leftover_files: leftover,
                },
                None,
                Some(detail),
            ))
        })
    }

    // ---- Audit ------------------------------------------------------------

    /// The most recent audit events, newest first.
    pub fn audit(&self, limit: u32) -> Result<Vec<AuditView>> {
        self.audit_page(&AuditQuery {
            limit: Some(limit),
            ..AuditQuery::default()
        })
    }

    /// `audit.list`: one page of audit events that match `query`, newest
    /// first. The next page passes the last `seq` as `before`.
    pub fn audit_page(&self, query: &AuditQuery) -> Result<Vec<AuditView>> {
        let text = |name: &str, value: &Option<String>| match value {
            Some(v) if v.trim().is_empty() => Err(ControllerError::invalid(format!(
                "{name} must not be empty; leave it out to match everything"
            ))),
            _ => Ok(value.clone()),
        };
        let filter = avm_storage::AuditFilter {
            before: query.before,
            client: query.client,
            agent: text("agent", &query.agent)?,
            action: text("action", &query.action)?,
            target: text("target", &query.target)?,
        };
        let limit = query
            .limit
            .unwrap_or(DEFAULT_AUDIT_LIMIT)
            .clamp(1, MAX_AUDIT_LIMIT);
        Ok(self
            .store()
            .audit_page(&filter, limit)?
            .into_iter()
            .map(AuditView::from)
            .collect())
    }
}

#[cfg(test)]
mod tests;
