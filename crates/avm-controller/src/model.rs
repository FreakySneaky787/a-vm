// SPDX-License-Identifier: Apache-2.0

//! Requests and results of the controller operations. They are plain serde
//! types: `avmd` maps JSON-RPC params onto the requests and serializes the
//! results, and later the MCP server does the same with its tool schemas.

use std::path::PathBuf;

use avm_domain::{
    BootDevice, ConfigIssue, DiskBus, Display, Firmware, GuestAgentSource, GuestOs, Network,
    VmConfig, VmState,
};
use avm_storage::{AuditRecord, DISK_FORMAT, DiskRecord, SnapshotRecord, VmRecord};
use serde::{Deserialize, Serialize};

fn default_guest_os() -> GuestOs {
    GuestOs::Linux
}

/// `vm.create`: a new VM with defaults for its guest OS, optionally with a
/// new empty system disk.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateVm {
    pub name: String,
    #[serde(default = "default_guest_os")]
    pub guest_os: GuestOs,
    pub vcpus: Option<u32>,
    pub memory_mib: Option<u32>,
    pub firmware: Option<Firmware>,
    /// Virtual size of a new system disk; no disk if absent.
    pub disk_size_bytes: Option<u64>,
    /// Bus of the new disk; default per guest OS.
    pub disk_bus: Option<DiskBus>,
    /// A medium of the catalog (name or id prefix) to attach as CD-ROM and
    /// boot from (protocol 1.26): a VM from an ISO in one call, so nothing
    /// needs undoing if the medium is refused.
    #[serde(default)]
    pub cdrom: Option<String>,
    /// `vga` gives the VM a screen and a console (protocol 1.28); the
    /// default is per guest OS, and a VM booted from a `cdrom` gets one.
    #[serde(default)]
    pub display: Option<Display>,
}

/// `vm.edit`: the fields to change. Disks and media have their own
/// operations, so `system_disk` and `cdroms` are not editable here.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VmChanges {
    pub name: Option<String>,
    pub guest_os: Option<GuestOs>,
    pub vcpus: Option<u32>,
    pub memory_mib: Option<u32>,
    pub firmware: Option<Firmware>,
    pub boot: Option<BootDevice>,
    pub network: Option<Network>,
    pub display: Option<Display>,
    pub hyperv_enlightenments: Option<bool>,
}

impl VmChanges {
    /// Applies the changes to `config` and returns the names of the fields
    /// whose value actually changed.
    pub fn apply(&self, config: &mut VmConfig) -> Vec<&'static str> {
        let mut changed = Vec::new();
        fn set<T: PartialEq + Clone>(
            target: &mut T,
            value: &Option<T>,
            name: &'static str,
            changed: &mut Vec<&'static str>,
        ) {
            if let Some(v) = value
                && target != v
            {
                *target = v.clone();
                changed.push(name);
            }
        }
        set(&mut config.name, &self.name, "name", &mut changed);
        set(
            &mut config.guest_os,
            &self.guest_os,
            "guest_os",
            &mut changed,
        );
        set(&mut config.vcpus, &self.vcpus, "vcpus", &mut changed);
        set(
            &mut config.memory_mib,
            &self.memory_mib,
            "memory_mib",
            &mut changed,
        );
        set(
            &mut config.firmware,
            &self.firmware,
            "firmware",
            &mut changed,
        );
        set(&mut config.boot, &self.boot, "boot", &mut changed);
        set(&mut config.network, &self.network, "network", &mut changed);
        set(&mut config.display, &self.display, "display", &mut changed);
        set(
            &mut config.hyperv_enlightenments,
            &self.hyperv_enlightenments,
            "hyperv_enlightenments",
            &mut changed,
        );
        changed
    }
}

/// `disk.create`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateDisk {
    pub size_bytes: u64,
    /// Attach the new disk to this VM (name or id) as its system disk.
    pub vm: Option<String>,
    pub bus: Option<DiskBus>,
}

/// A disk as clients see it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiskView {
    pub id: String,
    pub vm_id: Option<String>,
    pub path: PathBuf,
    pub format: &'static str,
    pub size_bytes: u64,
    pub created_ms: i64,
}

impl From<DiskRecord> for DiskView {
    fn from(d: DiskRecord) -> Self {
        DiskView {
            id: d.id,
            vm_id: d.vm_id,
            path: d.path,
            format: DISK_FORMAT,
            size_bytes: d.size_bytes,
            created_ms: d.created_ms,
        }
    }
}

/// One row of `vm.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VmSummary {
    pub id: String,
    pub name: String,
    pub state: VmState,
    pub guest_os: GuestOs,
    pub vcpus: u32,
    pub memory_mib: u32,
    pub has_system_disk: bool,
    /// The test run that created this disposable VM (ADR-0024).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
}

impl From<&VmRecord> for VmSummary {
    fn from(vm: &VmRecord) -> Self {
        VmSummary {
            id: vm.id.clone(),
            name: vm.config.name.clone(),
            state: vm.state,
            guest_os: vm.config.guest_os,
            vcpus: vm.config.vcpus,
            memory_mib: vm.config.memory_mib,
            has_system_disk: vm.config.system_disk.is_some(),
            run_id: vm.run_id.clone(),
        }
    }
}

/// `vm.show` and the result of operations that change a VM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VmDetail {
    pub id: String,
    pub state: VmState,
    pub created_ms: i64,
    pub updated_ms: i64,
    /// The test run that created this disposable VM (ADR-0024).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub config: VmConfig,
    pub disks: Vec<DiskView>,
    /// The CD-ROMs, in drive order.
    pub media: Vec<MediaRef>,
    /// Findings the user should see; the VM may still start.
    pub warnings: Vec<ConfigIssue>,
    /// What prevents a start right now, e.g. no system disk yet.
    pub not_ready: Vec<ConfigIssue>,
    /// Process id of the VM's QEMU while it runs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// While a VM with guest integration runs: the loopback port forwarded
    /// to the guest's SSH server.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh_port: Option<u16>,
    /// The last time an agent looked at the screen or used the mouse and
    /// the keyboard, since the VM was started.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen_used: Option<crate::ScreenUse>,
    /// Why the last start failed or the last run crashed, with QEMU's own
    /// message where there is one. Kept until the next error.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<LastErrorView>,
    /// For a VM with guest integration: how A-VM reaches the guest and
    /// what the last readiness check of this run found.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guest: Option<GuestView>,
    /// For a VM from an ISO template: how readiness is decided and what the
    /// last check of this run found.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub live_iso: Option<LiveIsoView>,
    /// Newest first.
    pub snapshots: Vec<SnapshotView>,
    /// The snapshot the VM was going back to when that was interrupted. Its
    /// state is incomplete: it can only go back again (to any snapshot) or
    /// be deleted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restoring: Option<String>,
}

/// A snapshot of a VM (`snapshot.list`, `vm.show`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SnapshotView {
    pub id: String,
    pub name: String,
    /// `ready`, or `creating`/`deleting` for an unfinished one, which can
    /// only be deleted.
    pub state: &'static str,
    pub created_ms: i64,
    /// The disk's virtual size then; going back restores it.
    pub disk_size_bytes: u64,
}

impl From<SnapshotRecord> for SnapshotView {
    fn from(s: SnapshotRecord) -> Self {
        SnapshotView {
            id: s.id,
            name: s.name,
            state: s.state.as_str(),
            created_ms: s.created_ms,
            disk_size_bytes: s.disk_size_bytes,
        }
    }
}

/// `snapshot.create`: saves the state of a VM that is off.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateSnapshot {
    /// VM name or id.
    pub vm: String,
    /// The snapshot's name; unused within the VM.
    pub name: String,
}

/// `snapshot.restore`: takes a VM back to a snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RestoreSnapshot {
    pub vm: String,
    /// Snapshot name or id.
    pub snapshot: String,
    /// Take a snapshot of the current state first. Without it, everything
    /// since `snapshot` is lost.
    #[serde(default)]
    pub snapshot_first: bool,
}

/// `snapshot.delete`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotRef {
    pub vm: String,
    /// Snapshot name or id.
    pub snapshot: String,
}

/// `vm.clone`: copies a VM that is off.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloneVm {
    /// The VM to copy, by name or id.
    pub vm: String,
    /// The copy's name.
    pub name: String,
}

/// `vm.export`: writes the disk of a VM that is off into a file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportVm {
    /// The VM, by name or id.
    pub vm: String,
    /// Absolute path of the new file. Its directory must exist.
    pub path: PathBuf,
    /// `qcow2`, `vmdk` or `vhdx`; without it, the path's ending says it.
    #[serde(default)]
    pub format: Option<String>,
}

/// The result of `vm.export`: the file, and what another program has to be
/// told to start the system in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VmExported {
    pub vm: String,
    pub path: PathBuf,
    pub format: &'static str,
    /// The length of the file.
    pub file_bytes: u64,
    /// The size of the disk that is in it.
    pub size_bytes: u64,
    pub guest_os: GuestOs,
    pub firmware: Firmware,
    /// The controller the guest had its disk on.
    pub disk_bus: DiskBus,
    pub vcpus: u32,
    pub memory_mib: u32,
}

/// A VM that boots an ISO template's live ISO (`vm.show`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LiveIsoView {
    /// The template the VM was created from, while it exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    /// How `vm.wait_ready` decides, e.g. `serial text "done failed=0"`.
    pub readiness_check: String,
    /// The serial console login's user, if the ISO has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub login_user: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub readiness: Option<ReadinessView>,
}

/// The guest of a VM with guest integration (`vm.show`, Phase 2 slice 9).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GuestView {
    /// `linux` or `windows`.
    pub profile: avm_domain::GuestProfile,
    /// The guest account A-VM logs in as.
    pub user: String,
    /// The template the VM was created from, while it exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    /// How `vm.wait_ready` checks the guest, e.g. `QEMU Guest Agent, then SSH`.
    pub readiness_check: &'static str,
    /// The last readiness check of the current run; absent when the VM is
    /// not running or was not checked since it started.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub readiness: Option<ReadinessView>,
}

/// The outcome of a readiness check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReadinessView {
    pub ready: bool,
    pub at_ms: i64,
    /// How long the check took, in milliseconds.
    pub took_ms: u64,
    /// Why the guest was not ready.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// What to look at next, for a failed check.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// The last error of a VM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LastErrorView {
    pub at_ms: i64,
    pub message: String,
}

fn default_log_lines() -> u32 {
    50
}

/// `vm.logs`: the end of a VM's log files.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VmLogsRequest {
    pub vm: String,
    /// One log by name (`qemu`, `serial`, `events`, …); all if absent.
    #[serde(default)]
    pub log: Option<String>,
    /// Lines per log, 1 to [`MAX_LOG_LINES`](crate::MAX_LOG_LINES).
    #[serde(default = "default_log_lines")]
    pub lines: u32,
}

/// Result of `vm.logs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VmLogs {
    pub id: String,
    pub name: String,
    pub logs: Vec<LogView>,
}

/// The end of one log file. Control characters and terminal escape
/// sequences are removed, so guest output cannot drive the client's
/// terminal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LogView {
    pub name: String,
    pub description: String,
    pub path: PathBuf,
    /// The file does not exist yet: the VM never started.
    pub exists: bool,
    pub lines: Vec<String>,
    /// Earlier lines were left out.
    pub truncated: bool,
}

fn default_shutdown_timeout() -> u32 {
    120
}

/// `vm.shutdown`: press the ACPI power button and wait for the guest.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShutdownVm {
    pub vm: String,
    /// Seconds the guest gets to power off.
    #[serde(default = "default_shutdown_timeout")]
    pub timeout_secs: u32,
    /// Force the VM off when the guest has not powered off in time;
    /// otherwise it returns to `running`.
    #[serde(default)]
    pub force_after_timeout: bool,
}

/// A VM changed its lifecycle state. Sent to subscribed clients as the
/// `vm.state_changed` notification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmEvent {
    pub id: String,
    pub name: String,
    pub state: VmState,
    pub previous: VmState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub at_ms: i64,
}

/// Result of `vm.delete`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VmDeleted {
    pub id: String,
    pub name: String,
    pub deleted_disks: Vec<String>,
    pub detached_disks: Vec<String>,
    /// Files that could not be removed; the records are gone regardless.
    pub leftover_files: Vec<PathBuf>,
}

/// Result of `disk.delete`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiskDeleted {
    pub id: String,
    pub leftover_files: Vec<PathBuf>,
}

/// `audit.list`: which audit events, and how many. Every given filter must
/// match; an empty one is refused.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditQuery {
    /// At most this many (default 50, at most 1000).
    #[serde(default)]
    pub limit: Option<u32>,
    /// Only events older than this `seq`: the next page.
    #[serde(default)]
    pub before: Option<i64>,
    #[serde(default)]
    pub client: Option<avm_domain::ClientKind>,
    /// An agent's name, as it named itself (`claude-code`).
    #[serde(default)]
    pub agent: Option<String>,
    /// An action (`vm.start`) or its family (`vm`).
    #[serde(default)]
    pub action: Option<String>,
    /// A resource, e.g. `vm:<id>`.
    #[serde(default)]
    pub target: Option<String>,
}

/// One audit log entry as clients see it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuditView {
    pub seq: i64,
    pub at_ms: i64,
    pub client: avm_domain::ClientKind,
    /// The agent behind an MCP client, as it named itself (schema v8).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_detail: Option<String>,
    pub action: String,
    pub target: Option<String>,
    pub ok: bool,
    pub detail: Option<String>,
}

impl From<AuditRecord> for AuditView {
    fn from(r: AuditRecord) -> Self {
        AuditView {
            seq: r.seq,
            at_ms: r.at_ms,
            client: r.event.client,
            client_detail: r.event.client_detail,
            action: r.event.action,
            target: r.event.target,
            ok: r.event.ok,
            detail: r.event.detail,
        }
    }
}

/// `media.add`: an ISO image for the catalog.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddMedia {
    /// Absolute path of the image on this host.
    pub path: PathBuf,
    /// Catalog name; default: the file name.
    pub name: Option<String>,
    /// Copy the file into the data directory instead of referencing it.
    #[serde(default)]
    pub copy: bool,
}

/// A catalog medium as clients see it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MediaView {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
    /// The file is A-VM's copy and is deleted with the medium.
    pub managed: bool,
    /// SHA-256 recorded when the medium was added.
    pub sha256: String,
    pub size_bytes: u64,
    pub imported_ms: i64,
    /// Whether the file is still there (a referenced file may have moved).
    pub present: bool,
    /// Names of the VMs that have it attached.
    pub used_by: Vec<String>,
}

/// One CD-ROM of a VM, with its catalog entry if there is one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MediaRef {
    pub id: Option<String>,
    pub name: Option<String>,
    pub path: PathBuf,
    pub present: bool,
}

/// Result of `media.remove`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MediaDeleted {
    pub id: String,
    pub name: String,
    /// The managed copy was deleted. Referenced files are never deleted.
    pub file_deleted: bool,
    pub leftover_files: Vec<PathBuf>,
}

/// Result of `media.verify`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MediaCheck {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
    pub ok: bool,
    /// The recorded SHA-256.
    pub sha256: String,
    /// The SHA-256 of the file now, if it could be read.
    pub actual_sha256: Option<String>,
    pub problem: Option<String>,
}

/// `vm.attach_media`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttachMedia {
    pub vm: String,
    /// Media name or id prefix.
    pub media: String,
    /// Also make the VM boot from CD-ROM.
    #[serde(default)]
    pub boot: bool,
}

/// `vm.import`: a new VM whose system disk is a copy of an existing image.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportVm {
    pub name: String,
    #[serde(default = "default_guest_os")]
    pub guest_os: GuestOs,
    /// Absolute path of the image (qcow2, raw, vmdk, vhdx, vpc or vdi).
    pub image: PathBuf,
    pub vcpus: Option<u32>,
    pub memory_mib: Option<u32>,
    pub firmware: Option<Firmware>,
    pub disk_bus: Option<DiskBus>,
    /// Grow the copied disk to this virtual size.
    pub disk_size_bytes: Option<u64>,
    /// `vga` gives the VM a screen and a console (protocol 1.28).
    #[serde(default)]
    pub display: Option<Display>,
}

fn default_template_os() -> GuestOs {
    GuestOs::Linux
}

/// `template.create`: build a template from an image (ADR-0020).
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateTemplate {
    pub name: String,
    #[serde(default = "default_template_os")]
    pub guest_os: GuestOs,
    /// Linux templates: absolute path of a cloud image (qcow2, raw, …).
    /// Only read.
    pub image: Option<PathBuf>,
    /// Windows templates: absolute path of the user's installation ISO.
    /// Only read.
    pub iso: Option<PathBuf>,
    /// Windows templates: the image name inside the ISO's `install.wim`.
    /// Default `Windows 11 Pro`.
    pub edition: Option<String>,
    /// Firmware of the build boot and the default for VMs from the
    /// template.
    pub firmware: Option<Firmware>,
    /// Account the guest channel logs in as. Default `avm`.
    pub user: Option<String>,
    /// How long the build may take. Default 30 minutes for Linux, 3 hours
    /// for Windows.
    pub build_timeout_secs: Option<u32>,
    /// Linux templates: the build guest reaches nothing outside its VM
    /// (ADR-0020). It gets the QEMU Guest Agent from the pinned package,
    /// or none.
    #[serde(default)]
    pub offline: bool,
    /// ISO templates (Linux with `iso`): press Enter once the boot menu
    /// stands still. Default true.
    #[serde(default)]
    pub boot_menu_enter: Option<bool>,
    /// ISO templates: ready once this text appears on the serial line;
    /// without it, once the screen has stood still for 10 s after the boot
    /// menu.
    #[serde(default)]
    pub ready_text: Option<String>,
    /// ISO templates: log in on the second serial line as this user
    /// (ISO templates slice 2). Needs `login_password`.
    #[serde(default)]
    pub login_user: Option<String>,
    /// ISO templates: the password of `login_user`. Kept only in the
    /// store; never shown, logged or audited.
    #[serde(default)]
    pub login_password: Option<String>,
    /// Make it from this ready template (name or id prefix) by running
    /// `setup` in a guest of it (ADR-0038, protocol 1.42). Guest OS,
    /// account and firmware are the parent's; `guest_os` is not looked at.
    #[serde(default)]
    pub from: Option<String>,
    /// Make it from a copy of this VM (name or id prefix), which was set up
    /// by hand (protocol 1.43). The VM must be off and come from a template;
    /// it stays as it is. Everything else is the VM's.
    #[serde(default)]
    pub from_vm: Option<String>,
    /// With `from`: absolute path of the script. Only read.
    #[serde(default)]
    pub setup: Option<PathBuf>,
    /// With `from`: the script's shell; `sh` or `powershell` by the guest.
    #[serde(default)]
    pub shell: Option<crate::ExecShell>,
    /// With `from`: for the build and for VMs of the template; the parent's
    /// otherwise.
    #[serde(default)]
    pub vcpus: Option<u32>,
    #[serde(default)]
    pub memory_mib: Option<u32>,
    /// With `from`, Linux: the disk's size, at least the parent's. Default
    /// 20 GiB, or the parent's if that is larger.
    #[serde(default)]
    pub disk_size_bytes: Option<u64>,
}

impl std::fmt::Debug for CreateTemplate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreateTemplate")
            .field("name", &self.name)
            .field("guest_os", &self.guest_os)
            .field("image", &self.image)
            .field("iso", &self.iso)
            .field("edition", &self.edition)
            .field("firmware", &self.firmware)
            .field("user", &self.user)
            .field("build_timeout_secs", &self.build_timeout_secs)
            .field("offline", &self.offline)
            .field("boot_menu_enter", &self.boot_menu_enter)
            .field("ready_text", &self.ready_text)
            .field("login_user", &self.login_user)
            .field(
                "login_password",
                &self.login_password.as_ref().map(|_| "<hidden>"),
            )
            .field("from", &self.from)
            .field("from_vm", &self.from_vm)
            .field("setup", &self.setup)
            .field("shell", &self.shell)
            .field("vcpus", &self.vcpus)
            .field("memory_mib", &self.memory_mib)
            .field("disk_size_bytes", &self.disk_size_bytes)
            .finish()
    }
}

/// A template as clients see it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TemplateView {
    pub id: String,
    pub name: String,
    pub guest_os: GuestOs,
    /// `building`, `ready` or `failed`.
    pub state: &'static str,
    /// What a running build is doing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<String>,
    pub disk_path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk_sha512: Option<String>,
    pub firmware: Firmware,
    pub guest_user: String,
    pub source: String,
    /// How the guest got the QEMU Guest Agent: `pinned`,
    /// `package_manager` or `none`. Set when the template is ready.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guest_agent: Option<GuestAgentSource>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub created_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ready_ms: Option<i64>,
    /// Names of the VMs made from this template.
    pub vms: Vec<String>,
    /// The template it is made from (ADR-0038): its name and id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    /// SHA-256 of the setup script that made it from its parent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub setup_sha256: Option<String>,
    /// Names of the templates made from this one; while there are any, it
    /// cannot be deleted.
    pub children: Vec<String>,
    /// `disk` (a base disk VMs get overlays on) or `live_iso` (VMs boot
    /// the template's copy of an ISO).
    pub kind: &'static str,
    /// ISO templates: Enter is pressed at a still boot menu.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub boot_menu_enter: Option<bool>,
    /// ISO templates: the text that makes a VM ready.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ready_text: Option<String>,
    /// ISO templates: SHA-256 of the ISO, once the template is ready.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub iso_sha256: Option<String>,
    /// ISO templates with a serial console login: the user (never the
    /// password).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub login_user: Option<String>,
}

/// `vm.create_from_template`: a new VM whose system disk is an overlay on
/// a ready template, with guest integration (ADR-0019, ADR-0020).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateVmFromTemplate {
    pub name: String,
    /// Template name or id prefix.
    pub template: String,
    pub vcpus: Option<u32>,
    pub memory_mib: Option<u32>,
    /// Virtual size of the overlay; at least the template's size, which is
    /// the default.
    pub disk_size_bytes: Option<u64>,
    /// `vga` gives the VM a screen and a console; the template's otherwise
    /// (protocol 1.28).
    #[serde(default)]
    pub display: Option<Display>,
}

/// Result of `template.delete`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TemplateDeleted {
    pub id: String,
    pub name: String,
    pub leftover_files: Vec<PathBuf>,
}
