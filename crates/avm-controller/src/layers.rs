// SPDX-License-Identifier: Apache-2.0

//! Templates made from a template (ADR-0038).
//!
//! The new template's disk is an overlay on its parent's. The build boots
//! it as a guest of its own, runs the user's setup script in it over the
//! guest channel, lets a Linux guest forget the build (its keys, host keys,
//! machine id and password) and turns it off. What the script changed is
//! then the new template's disk; the parent's is never written.
//!
//! Instead of a script, a VM that somebody set up by hand can be the
//! source: the new disk is a copy of the VM's, which is then booted, sealed
//! and turned off in the same way. The VM itself is only read.
//!
//! A Windows guest keeps the parent's client key and host key, as every VM
//! of a Windows template does (ADR-0020).

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use avm_domain::{
    BootDevice, DiskConfig, GuestAgentSource, GuestConfig, GuestProfile, VmConfig, format_size,
};
use avm_guest::{
    NoCloudSeed, SshProvisioning, linux_seal_command, windows_forget_password_script,
    write_known_hosts, write_seed_files,
};
use avm_storage::{
    GuestAccess, NewTemplate, Store, TemplateRecord, TemplateState, create_private_dir,
};
use avm_vm::{LaunchRequest, Machine};
use sha2::{Digest, Sha256};

use crate::clones::{COPYING, with_pub};
use crate::exec::{ExecEvent, ExecOutcome, ExecResult, ExecShell, GuestExec, run_session};
use crate::guest::{GuestTarget, free_loopback_port};
use crate::model::CreateTemplate;
use crate::snapshots::{Busy, copy_all, system_disk};
use crate::templates::{
    BASE_DISK, BuildJob, BuildPlan, BuildSource, Built, MAX_BUILD_TIMEOUT_SECS, Shutdowns,
    TEMPLATE_KEY, check_name, truncate,
};
use crate::{
    Actor, Controller, ControllerError, Result, check_disk_size, refuse_invalid, remove_file,
};

/// How long the setup script may run unless the request says.
pub const DEFAULT_SETUP_TIMEOUT_SECS: u32 = 3600;
const MIN_SETUP_TIMEOUT_SECS: u32 = if cfg!(test) { 1 } else { 60 };
/// Longest setup script, as [`command_line_bytes`] counts it: it reaches a
/// Linux guest inside `ssh`'s command line, and Windows hosts allow 32 KiB
/// for that. The same on every host, so that a script runs on all.
pub const MAX_SETUP_SCRIPT_BYTES: usize = 28 << 10;
/// Most templates that lie on top of each other above the first one: every
/// read may have to look into each of their disks.
pub const MAX_TEMPLATE_LAYERS: usize = 4;
/// Cloud images have 3 GiB, too little for a toolchain.
const LINUX_LAYER_DISK_BYTES: u64 = 20 << 30;
/// How long the guest has to answer over SSH after its start.
const READY_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// More restarts before the guest answers mean that it will not.
const MAX_RESTARTS: u32 = 8;
/// One attempt, so that a stop or the guest's end is noticed soon.
const READY_PROBE: Duration = Duration::from_secs(5);
/// How long sealing may take.
const SEAL_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// The guest turns itself off; then the power button gets as long again.
const POWER_OFF_TIMEOUT: Duration = if cfg!(test) {
    Duration::from_millis(300)
} else {
    Duration::from_secs(5 * 60)
};
/// What the script printed, up to [`MAX_SETUP_LOG`], in the build directory.
const SETUP_LOG: &str = "setup.log";
const MAX_SETUP_LOG: u64 = 64 << 20;
/// The end of the script's output in an error.
const ERROR_LINES: usize = 20;
const ERROR_BYTES: usize = 1200;
/// Its last line in the progress.
const PROGRESS_BYTES: usize = 120;

/// What a build from a template starts from.
pub(crate) struct Layer {
    /// The parent's disk and directory.
    parent_disk: PathBuf,
    parent_dir: PathBuf,
    size_bytes: u64,
    work: Work,
    guest_agent: GuestAgentSource,
    /// Windows: the host key every VM of the parent shares.
    host_public_key: Option<String>,
}

/// What makes the new template differ from its parent.
enum Work {
    /// A script, run in a guest of the parent.
    Script {
        /// As the guest gets it.
        text: String,
        shell: ExecShell,
        offline: bool,
    },
    /// The disk of a VM that was set up by hand.
    Vm(SourceVm),
}

struct SourceVm {
    disk: PathBuf,
    access: GuestAccess,
    seed_dir: Option<PathBuf>,
    /// Keeps the VM as it is until it is copied.
    busy: Mutex<Option<Busy>>,
}

/// A template that another one can be made from.
struct Parent {
    record: TemplateRecord,
    profile: GuestProfile,
    size_bytes: u64,
}

fn internal(e: impl std::fmt::Display) -> ControllerError {
    ControllerError::Internal(e.to_string())
}

/// `60 min` or `90 s`.
fn duration_text(d: Duration) -> String {
    match d.as_secs() {
        s if s >= 60 && s % 60 == 0 => format!("{} min", s / 60),
        s => format!("{s} s"),
    }
}

/// How long `script` is in `ssh`'s command line on a Windows host: quoted
/// for the guest's shell (`'` becomes `'\''`) and then for Windows (`"` and
/// a `\` before it are escaped).
fn command_line_bytes(script: &str) -> usize {
    script
        .bytes()
        .map(|b| match b {
            b'\'' => 4,
            b'"' | b'\\' => 2,
            _ => 1,
        })
        .sum()
}

/// Reads the setup script: its text as the guest gets it, and the SHA-256
/// of the file.
fn read_script(path: &Path, shell: ExecShell) -> Result<(String, String)> {
    if !path.is_absolute() {
        return Err(ControllerError::invalid(format!(
            "the path of the setup script must be absolute: {path:?}"
        )));
    }
    if !path.is_file() {
        return Err(ControllerError::NotFound(format!(
            "no setup script at {path:?}"
        )));
    }
    let too_long = || {
        ControllerError::invalid(format!(
            "the setup script {path:?} is too long: at most {} KiB, where quotation marks and \
             backslashes count more than once. A longer one can download or unpack what it \
             needs",
            MAX_SETUP_SCRIPT_BYTES >> 10
        ))
    };
    let mut bytes = Vec::new();
    // Twice the limit: Windows line ends are removed first.
    let most = 2 * MAX_SETUP_SCRIPT_BYTES as u64;
    std::fs::File::open(path)
        .and_then(|f| f.take(most + 1).read_to_end(&mut bytes))
        .map_err(|e| {
            ControllerError::Failed(format!("cannot read the setup script {path:?}: {e}"))
        })?;
    if bytes.len() as u64 > most {
        return Err(too_long());
    }
    let sha256 = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let text = String::from_utf8(bytes).map_err(|_| {
        ControllerError::invalid(format!("the setup script {path:?} is not UTF-8 text"))
    })?;
    let mut text = text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned();
    if shell != ExecShell::Powershell {
        text = text.replace("\r\n", "\n");
    }
    if text.trim().is_empty() {
        return Err(ControllerError::invalid(format!(
            "the setup script {path:?} is empty"
        )));
    }
    if text.contains('\0') {
        return Err(ControllerError::invalid(format!(
            "the setup script {path:?} holds a NUL character"
        )));
    }
    if command_line_bytes(&text) > MAX_SETUP_SCRIPT_BYTES {
        return Err(too_long());
    }
    Ok((text, sha256))
}

/// Refuses fields of the other kinds of templates, and the fields of these
/// kinds without `from`.
fn check_fields(req: &CreateTemplate) -> Result<()> {
    let of_others = [
        ("image", req.image.is_some()),
        ("iso", req.iso.is_some()),
        ("edition", req.edition.is_some()),
        ("firmware", req.firmware.is_some()),
        ("user", req.user.is_some()),
        ("boot_menu_enter", req.boot_menu_enter.is_some()),
        ("ready_text", req.ready_text.is_some()),
        ("login_user", req.login_user.is_some()),
        ("login_password", req.login_password.is_some()),
    ];
    let of_scripts = [
        ("setup", req.setup.is_some()),
        ("shell", req.shell.is_some()),
        ("vcpus", req.vcpus.is_some()),
        ("memory_mib", req.memory_mib.is_some()),
        ("disk_size_bytes", req.disk_size_bytes.is_some()),
    ];
    let of_builds = [
        ("from", req.from.is_some()),
        ("build_timeout_secs", req.build_timeout_secs.is_some()),
        ("offline", req.offline),
    ];
    let (named, why): (Vec<(&str, bool)>, &str) = if req.from_vm.is_some() {
        (
            [&of_others[..], &of_scripts, &of_builds].concat(),
            "does not go with from_vm: everything comes from the VM",
        )
    } else if req.from.is_some() {
        (
            of_others.to_vec(),
            "does not go with from: the guest, its account and its firmware come from that \
             template",
        )
    } else {
        (
            of_scripts.to_vec(),
            "needs from, the template to make this one from",
        )
    };
    match named.iter().find(|(_, set)| *set) {
        Some((field, _)) => Err(ControllerError::invalid(format!("{field} {why}"))),
        None => Ok(()),
    }
}

/// How many templates lie below `t`.
fn layers_below(store: &Store, t: &TemplateRecord) -> Result<usize> {
    let mut below = 0;
    let mut parent = t.parent_id.clone();
    while let Some(id) = parent {
        below += 1;
        parent = store.template(&id)?.and_then(|p| p.parent_id);
    }
    Ok(below)
}

impl Controller {
    /// The checks for a template from a template or from a VM; `None` if the
    /// request is for another kind.
    pub(crate) fn plan_layer(
        &self,
        store: &Store,
        req: &CreateTemplate,
    ) -> Result<Option<(NewTemplate, BuildPlan)>> {
        check_fields(req)?;
        if let Some(vm) = &req.from_vm {
            return self.plan_from_vm(store, &req.name, vm).map(Some);
        }
        match &req.from {
            Some(from) => self.plan_from_template(store, req, from).map(Some),
            None => Ok(None),
        }
    }

    /// The checks of the template that the new one lies on.
    fn parent_of_layer(store: &Store, reference: &str) -> Result<Parent> {
        let parent = Self::find_template(store, reference)?;
        if parent.state != TemplateState::Ready {
            return Err(ControllerError::InvalidState(format!(
                "template {:?} is {}, not ready",
                parent.name,
                parent.state.as_str()
            )));
        }
        if parent.config.live_iso.is_some() {
            return Err(ControllerError::invalid(format!(
                "template {:?} is an ISO template: its VMs start from the ISO, so there is no \
                 disk to set up",
                parent.name
            )));
        }
        let (Some(profile), Some(size_bytes)) =
            (GuestProfile::for_os(parent.guest_os), parent.size_bytes)
        else {
            return Err(internal(format!(
                "template {} is ready without a size or guest profile",
                parent.id
            )));
        };
        if layers_below(store, &parent)? >= MAX_TEMPLATE_LAYERS {
            return Err(ControllerError::invalid(format!(
                "template {:?} already lies on {MAX_TEMPLATE_LAYERS} others; at most \
                 {MAX_TEMPLATE_LAYERS} can lie on top of the first one",
                parent.name
            )));
        }
        Ok(Parent {
            record: parent,
            profile,
            size_bytes,
        })
    }

    fn plan_from_template(
        &self,
        store: &Store,
        req: &CreateTemplate,
        from: &str,
    ) -> Result<(NewTemplate, BuildPlan)> {
        let Some(setup) = &req.setup else {
            return Err(ControllerError::invalid(
                "a template from a template needs setup, the script that sets it up",
            ));
        };
        let parent = Self::parent_of_layer(store, from)?;
        let windows = parent.profile == GuestProfile::Windows;
        let shell = req.shell.unwrap_or(if windows {
            ExecShell::Powershell
        } else {
            ExecShell::Sh
        });
        match shell {
            ExecShell::Sh if windows => {
                return Err(ControllerError::invalid(
                    "a Windows guest runs powershell or bash scripts, not sh",
                ));
            }
            ExecShell::Powershell if !windows => {
                return Err(ControllerError::invalid(
                    "a Linux guest runs sh or bash scripts, not powershell",
                ));
            }
            _ => {}
        }
        if windows && (req.offline || req.disk_size_bytes.is_some()) {
            return Err(ControllerError::invalid(
                "offline and disk_size_bytes apply to Linux templates",
            ));
        }
        let size = req.disk_size_bytes.unwrap_or(if windows {
            parent.size_bytes
        } else {
            parent.size_bytes.max(LINUX_LAYER_DISK_BYTES)
        });
        check_disk_size(size)?;
        if size < parent.size_bytes {
            return Err(ControllerError::invalid(format!(
                "the disk of template {:?} has {}; a template made from it cannot have a \
                 smaller one",
                parent.record.name,
                format_size(parent.size_bytes)
            )));
        }
        let mut config = parent.record.config.clone();
        config.name = req.name.clone();
        config.system_disk = None;
        config.guest = None;
        if let Some(v) = req.vcpus {
            config.vcpus = v;
        }
        if let Some(m) = req.memory_mib {
            config.memory_mib = m;
        }
        refuse_invalid(&config)?;
        let timeout = req.build_timeout_secs.unwrap_or(DEFAULT_SETUP_TIMEOUT_SECS);
        if !(MIN_SETUP_TIMEOUT_SECS..=MAX_BUILD_TIMEOUT_SECS).contains(&timeout) {
            return Err(ControllerError::invalid(format!(
                "build_timeout_secs must be between {MIN_SETUP_TIMEOUT_SECS} and \
                 {MAX_BUILD_TIMEOUT_SECS}"
            )));
        }
        check_name(store, &req.name)?;
        let (text, sha256) = read_script(setup, shell)?;
        let mut source = format!(
            "template {:?} ({}) and the setup script {:?} (SHA-256 {}…)",
            parent.record.name,
            &parent.record.id[..8],
            setup.file_name().unwrap_or_default().to_string_lossy(),
            &sha256[..16]
        );
        if req.offline {
            source.push_str(", built without network access");
        }
        let work = Work::Script {
            text,
            shell,
            offline: req.offline,
        };
        let timeout = Duration::from_secs(timeout.into());
        self.planned_layer(
            store,
            parent,
            config,
            source,
            Some(sha256),
            size,
            timeout,
            work,
        )
    }

    /// The checks for a template from a VM. The VM is held from here until
    /// the build has copied it.
    fn plan_from_vm(
        &self,
        store: &Store,
        name: &str,
        reference: &str,
    ) -> Result<(NewTemplate, BuildPlan)> {
        let vm = Self::find_vm(store, reference)?;
        let vm_name = &vm.config.name;
        if vm.config.live_iso.is_some() {
            return Err(ControllerError::invalid(format!(
                "VM {vm_name:?} starts from a live ISO; make a template of that ISO instead"
            )));
        }
        self.live.ensure_free(store, &vm, Actor::Client)?;
        let busy = self.live.claim(store, &vm, COPYING)?;
        let disk = system_disk(store, &vm)?;
        let (Some(template), Some(access)) = (&disk.template_id, store.guest_access(&vm.id)?)
        else {
            return Err(ControllerError::invalid(format!(
                "VM {vm_name:?} was not made from a template, so A-VM cannot log in to its \
                 guest and prepare it"
            )));
        };
        let parent = Self::parent_of_layer(store, template)?;
        check_name(store, name)?;
        self.check_room(store, &disk.path)?;
        let mut config = vm.config.clone();
        config.name = name.to_owned();
        config.system_disk = None;
        config.guest = None;
        config.cdroms.clear();
        config.boot = BootDevice::Disk;
        // Without a network, A-VM would not reach the build's guest.
        config.network = parent.record.config.network;
        refuse_invalid(&config)?;
        let source = format!(
            "VM {vm_name:?} ({}), which was made from template {:?} ({})",
            &vm.id[..8],
            parent.record.name,
            &parent.record.id[..8]
        );
        let size = disk.size_bytes;
        let work = Work::Vm(SourceVm {
            disk: disk.path,
            access,
            seed_dir: vm.config.guest.as_ref().and_then(|g| g.seed_dir.clone()),
            busy: Mutex::new(Some(busy)),
        });
        self.planned_layer(
            store,
            parent,
            config,
            source,
            None,
            size,
            Duration::ZERO,
            work,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn planned_layer(
        &self,
        store: &Store,
        parent: Parent,
        config: VmConfig,
        source: String,
        setup_sha256: Option<String>,
        size_bytes: u64,
        timeout: Duration,
        work: Work,
    ) -> Result<(NewTemplate, BuildPlan)> {
        let id = store.new_id()?;
        let dir = self.layout().template_dir(&id).map_err(internal)?;
        let parent = parent.record;
        let layer = Layer {
            parent_dir: self.layout().template_dir(&parent.id).map_err(internal)?,
            parent_disk: parent.disk_path,
            size_bytes,
            work,
            guest_agent: parent.guest_agent.unwrap_or(GuestAgentSource::None),
            host_public_key: parent.host_public_key,
        };
        Ok((
            NewTemplate {
                id,
                name: config.name.clone(),
                guest_os: parent.guest_os,
                disk_path: dir.join(BASE_DISK),
                config: config.clone(),
                guest_user: parent.guest_user.clone(),
                source,
                parent_id: Some(parent.id),
                setup_sha256,
            },
            (
                config,
                parent.guest_user,
                timeout,
                BuildSource::Layer(Box::new(layer)),
            ),
        ))
    }
}

/// How the build reaches its guest.
struct Access {
    guest: GuestConfig,
    key_path: PathBuf,
    /// Linux: the public half, which the seal takes out of the guest.
    public_key: String,
    host_public_key: String,
}

/// What the setup script printed: all of it in a file, the end in memory.
struct SetupOutput {
    log: Option<std::fs::File>,
    logged: u64,
    tail: Vec<u8>,
}

impl SetupOutput {
    fn new(path: &Path) -> SetupOutput {
        SetupOutput {
            log: std::fs::File::create(path).ok(),
            logged: 0,
            tail: Vec::new(),
        }
    }

    fn add(&mut self, data: &[u8]) {
        if let Some(log) = &mut self.log {
            let room = usize::try_from(MAX_SETUP_LOG - self.logged).unwrap_or(usize::MAX);
            let part = &data[..data.len().min(room)];
            self.logged += part.len() as u64;
            if log.write_all(part).is_err() {
                self.log = None;
            }
        }
        self.tail.extend_from_slice(data);
        let most = 4 * ERROR_BYTES;
        if self.tail.len() > 2 * most {
            self.tail.drain(..self.tail.len() - most);
        }
    }

    /// The last lines without control characters. A bare carriage return
    /// starts a line, as programs with a progress bar use it.
    fn last_lines(&self, lines: usize) -> Vec<String> {
        let text = String::from_utf8_lossy(&self.tail);
        let mut last: Vec<String> = text
            .split(['\n', '\r'])
            .rev()
            .map(crate::diagnostics::clean)
            .filter(|l| !l.trim().is_empty())
            .take(lines)
            .collect();
        last.reverse();
        last
    }

    /// Whether the session broke off instead of the script ending with
    /// `code`: `ssh` then ends with 255 (on Windows hosts with -1) and says
    /// so itself.
    fn session_broke(&self, code: i32) -> bool {
        const SAYS: [&str; 4] = [
            "closed by remote host",
            "Connection reset",
            "Connection closed",
            "Broken pipe",
        ];
        matches!(code, -1 | 255)
            && self
                .last_lines(1)
                .pop()
                .is_some_and(|last| SAYS.iter().any(|s| last.contains(s)))
    }

    /// For an error. `in the guest: ` is what problem reports look for to
    /// leave the rest out ([`avm_domain::report::without_guest_output`]).
    fn end(&self) -> String {
        let text = self.last_lines(ERROR_LINES).join("\n");
        if text.is_empty() {
            return " and printed nothing".into();
        }
        let mut from = text.len().saturating_sub(ERROR_BYTES);
        while !text.is_char_boundary(from) {
            from += 1;
        }
        format!("; the last it printed in the guest: {}", &text[from..])
    }
}

impl BuildJob {
    /// Builds the template in the overlay `base.qcow2`. A failed build
    /// leaves the logs only.
    pub(crate) fn run_layer(&self, layer: &Layer) -> Result<Built> {
        let dir = self.dir()?;
        let built = self.build_layer(layer, &dir);
        // Whatever happened: the build's credentials end here.
        let _ = std::fs::remove_dir_all(dir.join("build-seed"));
        for file in ["build_key", "build_key.pub"] {
            let _ = remove_file(&dir.join(file));
        }
        let _ = std::fs::remove_dir_all(&self.run_dir);
        if built.is_err() {
            let _ = remove_file(&dir.join(BASE_DISK));
            let _ = remove_file(&dir.join(TEMPLATE_KEY));
        }
        built
    }

    fn build_layer(&self, layer: &Layer, dir: &Path) -> Result<Built> {
        let base = dir.join(BASE_DISK);
        let build_dir = dir.join("build");
        for d in [dir, &build_dir, &self.run_dir] {
            create_private_dir(d).map_err(internal)?;
        }
        let access = match &layer.work {
            Work::Script { .. } => {
                self.progress("creating the disk");
                self.images
                    .create_overlay(&layer.parent_disk, &base, layer.size_bytes)
                    .map_err(ControllerError::Failed)?;
                self.layer_access(layer, dir)?
            }
            Work::Vm(vm) => {
                let access = self.copy_vm(layer, vm, &base, dir);
                // Copied or not: from here on the VM is its user's again.
                drop(lock(&vm.busy).take());
                access?
            }
        };
        let port = free_loopback_port()
            .map_err(|e| ControllerError::Failed(format!("no free port for SSH: {e}")))?;
        let known_hosts = self.run_dir.join("known_hosts");
        write_known_hosts(&known_hosts, port, &access.host_public_key)
            .map_err(ControllerError::Failed)?;
        self.stopped()?;

        self.progress("starting the guest");
        let mut config = self.config.clone();
        config.system_disk = Some(DiskConfig {
            path: base.clone(),
            bus: VmConfig::default_disk_bus(config.guest_os),
        });
        let target = GuestTarget {
            profile: access.guest.profile,
            user: self.user.clone(),
            port,
            key_path: access.key_path.clone(),
            known_hosts,
        };
        config.guest = Some(access.guest);
        let request = LaunchRequest {
            vm_id: self.id.clone(),
            config,
            vm_dir: build_dir.clone(),
            run_dir: self.run_dir.clone(),
            ssh_forward_port: Some(port),
            qga_socket: None,
            restrict_network: matches!(layer.work, Work::Script { offline: true, .. }),
            test_port: None,
            setup_volume: None,
            boot_keys: false,
            boot_menu_enter: false,
            shell_serial: false,
            append_serial: false,
        };
        let machine = self
            .backend
            .launch(&request)
            .map_err(|e| ControllerError::Failed(format!("the build's guest: {e}")))?;
        let again = LaunchRequest {
            append_serial: true,
            ..request
        };
        let watched = Watched {
            machine: Mutex::new(machine),
            seen: Mutex::default(),
            starting: AtomicBool::new(self.backend.reboot_relaunches()),
        };
        let guest = BuildGuest {
            job: self,
            watched: &watched,
            target,
            build_dir: build_dir.clone(),
        };
        let done = std::thread::scope(|s| {
            s.spawn(|| watched.watch(&|| self.backend.launch(&again)));
            // Ended already, unless something went wrong. It also ends the
            // watcher, which this scope waits for.
            let _end = EndMachine(&watched);
            guest.set_up(layer, &access.public_key)
        });
        drop(watched);
        done?;

        // The build's firmware variables and TPM belong to its guest; each
        // VM from the template gets its own.
        self.drop_firmware_state(&build_dir);
        let (sha512, size) = self.seal_base(&base)?;
        Ok(Built {
            sha512,
            size,
            host_public_key: layer.host_public_key.clone(),
            guest_agent: layer.guest_agent,
            note: format!(", {} on disk", format_size(file_bytes(&base))),
            config: None,
        })
    }

    /// Copies the VM's disk, without its snapshots, and what lets A-VM into
    /// its guest. The seed keeps its instance id: to cloud-init the copy is
    /// the system it already set up.
    fn copy_vm(&self, layer: &Layer, vm: &SourceVm, base: &Path, dir: &Path) -> Result<Access> {
        self.progress("copying the VM");
        let copied = self
            .images
            .copy(&vm.disk, Some(&layer.parent_disk), base, &mut |percent| {
                self.progress(&format!("copying the VM, {percent:.0} %"));
                self.stopped().is_ok()
            });
        self.stopped()?;
        copied.map_err(ControllerError::Failed)?;
        let Some(seed) = &vm.seed_dir else {
            return self.layer_access(layer, dir);
        };
        let failed =
            |e: std::io::Error| ControllerError::Failed(format!("copying the VM's files: {e}"));
        let key_path = dir.join("build_key");
        let seed_dir = dir.join("build-seed");
        copy_all(seed, &seed_dir).map_err(failed)?;
        copy_all(&vm.access.key_path, &key_path).map_err(failed)?;
        let public_key = std::fs::read_to_string(with_pub(&vm.access.key_path)).map_err(failed)?;
        Ok(Access {
            guest: self.layer_guest(layer, GuestProfile::Linux, Some(seed_dir)),
            key_path,
            public_key,
            host_public_key: vm.access.host_public_key.clone(),
        })
    }

    fn layer_guest(
        &self,
        layer: &Layer,
        profile: GuestProfile,
        seed_dir: Option<PathBuf>,
    ) -> GuestConfig {
        GuestConfig {
            profile,
            user: self.user.clone(),
            seed_dir,
            agentless: profile == GuestProfile::Linux
                && layer.guest_agent == GuestAgentSource::None,
        }
    }

    /// The keys to the build's guest: new ones for Linux, handed over by
    /// cloud-init as a VM gets them; the parent's for Windows.
    fn layer_access(&self, layer: &Layer, dir: &Path) -> Result<Access> {
        let short = &self.id[..8];
        if let Some(host_public_key) = &layer.host_public_key {
            let key_path = dir.join(TEMPLATE_KEY);
            std::fs::copy(layer.parent_dir.join(TEMPLATE_KEY), &key_path).map_err(|e| {
                ControllerError::Failed(format!("copying the template's client key: {e}"))
            })?;
            return Ok(Access {
                guest: self.layer_guest(layer, GuestProfile::Windows, None),
                key_path,
                public_key: String::new(),
                host_public_key: host_public_key.clone(),
            });
        }
        let key_path = dir.join("build_key");
        let client = self
            .keygen
            .generate(&key_path, &format!("avm-build-{short}"))
            .map_err(|e| ControllerError::Failed(format!("generating the client key: {e}")))?;
        let host_path = dir.join("build-host-key");
        let host = self
            .keygen
            .generate(&host_path, &format!("avm-build-host-{short}"));
        let _ = remove_file(&host_path);
        let _ = remove_file(&dir.join("build-host-key.pub"));
        let host =
            host.map_err(|e| ControllerError::Failed(format!("generating the host key: {e}")))?;
        let seed_dir = dir.join("build-seed");
        create_private_dir(&seed_dir).map_err(internal)?;
        let seed = NoCloudSeed {
            instance_id: format!("avm-build-{}", self.id),
            hostname: format!("avm-build-{short}"),
            ready_marker: format!("avm-ready-{short}"),
            ssh: Some(SshProvisioning {
                user: self.user.clone(),
                authorized_key: client.public_key.clone(),
                host_private_key: host.private_key,
                host_public_key: host.public_key.clone(),
            }),
            agent: None,
            start_services: Vec::new(),
            seal: None,
            test_network: None,
        };
        write_seed_files(&seed, &seed_dir).map_err(|e| ControllerError::Failed(e.to_string()))?;
        Ok(Access {
            guest: self.layer_guest(layer, GuestProfile::Linux, Some(seed_dir)),
            key_path,
            public_key: client.public_key,
            host_public_key: host.public_key,
        })
    }
}

fn file_bytes(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

fn lock<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(|p| p.into_inner())
}

/// The machine of a build and what is known of it. A thread of its own takes
/// the machine's events: a look for one waits on the control socket, and one
/// that is still unread when QEMU ends is lost on Windows.
struct Watched {
    machine: Mutex<Box<dyn Machine>>,
    seen: Mutex<(Shutdowns, Option<String>)>,
    /// The guest is not ready yet, and QEMU ends when it restarts (WHPX): a
    /// VM can have a restart to make at its next start, for example to
    /// finish an update. Then the machine is started again.
    starting: AtomicBool,
}

impl Watched {
    fn machine(&self) -> MutexGuard<'_, Box<dyn Machine>> {
        lock(&self.machine)
    }

    /// Takes the machine's events until it ended. `launch` starts it again
    /// after a restart of the guest.
    fn watch(&self, launch: &dyn Fn() -> std::result::Result<Box<dyn Machine>, String>) {
        let mut restarts = 0;
        loop {
            let (event, exit) = {
                let mut machine = self.machine();
                let event = machine.next_event(Duration::from_millis(100));
                (event, machine.exited())
            };
            let mut seen = lock(&self.seen);
            // An ended machine may have more events to tell.
            if !seen.0.watch(event)
                && let Some(exit) = exit
            {
                if !seen.0.rebooting {
                    seen.1 = Some(exit);
                    return;
                }
                drop(seen);
                restarts += 1;
                let again = self.start_again(exit, restarts, launch);
                let mut seen = lock(&self.seen);
                if let Err(why) = again {
                    seen.1 = Some(why);
                    return;
                }
                seen.0 = Shutdowns::default();
                continue;
            }
            drop(seen);
            // Lets the others have the machine.
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Starts the machine again after the guest's restart number `restarts`,
    /// which ended it with `exit`, or says how the build's guest ended.
    fn start_again(
        &self,
        exit: String,
        restarts: u32,
        launch: &dyn Fn() -> std::result::Result<Box<dyn Machine>, String>,
    ) -> std::result::Result<(), String> {
        // Held until the new one is there, so that whoever ends the build
        // ends that one.
        let mut machine = self.machine();
        if !self.starting.load(Ordering::SeqCst) {
            return Err(exit);
        }
        if restarts >= MAX_RESTARTS {
            return Err(format!("it restarted {restarts} times"));
        }
        *machine = launch().map_err(|e| format!("starting it again failed: {e}"))?;
        Ok(())
    }

    /// How the machine ended, if it did.
    fn exited(&self) -> Option<String> {
        lock(&self.seen).1.clone()
    }
}

/// Ends the machine, whatever happens in between.
struct EndMachine<'a>(&'a Watched);

impl Drop for EndMachine<'_> {
    fn drop(&mut self) {
        self.0.starting.store(false, Ordering::SeqCst);
        let _ = self.0.machine().kill();
    }
}

/// The running guest of a build.
struct BuildGuest<'a> {
    job: &'a BuildJob,
    watched: &'a Watched,
    target: GuestTarget,
    build_dir: PathBuf,
}

impl BuildGuest<'_> {
    /// Runs `req` in the guest; `output` gets what it prints.
    fn session(
        &self,
        req: &GuestExec,
        timeout: Duration,
        output: &mut dyn FnMut(&[u8]),
    ) -> std::result::Result<ExecResult, String> {
        run_session(
            &*self.job.channel,
            &|| self.watched.exited().is_none(),
            &self.job.id,
            &self.job.id,
            req,
            &self.target,
            &[],
            timeout,
            &self.job.cancel,
            &mut |event| {
                if let ExecEvent::Output { data, .. } = event {
                    output(data);
                }
                true
            },
        )
    }

    fn set_up(&self, layer: &Layer, public_key: &str) -> Result<()> {
        self.wait_until_ready()?;
        let linux = self.target.profile == GuestProfile::Linux;
        if linux {
            // cloud-init enlarges the file system and may still hold the
            // package manager. How it ended says nothing about the guest:
            // older versions report warnings as errors.
            self.job.progress("waiting for the guest's first start");
            let wait = "! command -v cloud-init >/dev/null || cloud-init status --wait";
            let _ = self.session(&command(wait, ExecShell::Sh), READY_TIMEOUT, &mut |_| {});
            self.job.stopped()?;
        }
        if let Work::Script { text, shell, .. } = &layer.work {
            self.run_script(text, *shell)?;
        }
        self.job.progress("sealing the template");
        if linux {
            self.seal(public_key)?;
        } else {
            self.forget_password()?;
        }
        self.power_off(linux)
    }

    fn wait_until_ready(&self) -> Result<()> {
        self.job.progress("waiting for the guest to answer");
        let started = Instant::now();
        loop {
            let Err(why) = self.job.channel.ssh_check(&self.target, READY_PROBE) else {
                self.watched.starting.store(false, Ordering::SeqCst);
                return Ok(());
            };
            self.job.stopped()?;
            let ended = match self.watched.exited() {
                Some(exit) => format!("the build's guest ended ({exit}) before it was ready"),
                None if started.elapsed() >= READY_TIMEOUT => format!(
                    "the build's guest was not ready within {}",
                    duration_text(READY_TIMEOUT)
                ),
                None => {
                    std::thread::sleep(Duration::from_millis(200));
                    continue;
                }
            };
            return Err(ControllerError::Failed(format!(
                "{ended}: {why}; serial log:\n{}",
                self.job.serial_tail(&self.build_dir)
            )));
        }
    }

    fn run_script(&self, text: &str, shell: ExecShell) -> Result<()> {
        let log = self.build_dir.join(SETUP_LOG);
        let mut output = SetupOutput::new(&log);
        let started = Instant::now();
        self.job.progress("running the setup script");
        let result = self.session(&command(text, shell), self.job.timeout, &mut |data| {
            output.add(data);
            if let Some(line) = output.last_lines(1).pop() {
                self.job.progress(&format!(
                    "running the setup script, {} min: {}",
                    started.elapsed().as_secs() / 60,
                    truncate(&line, PROGRESS_BYTES)
                ));
            }
        });
        self.job.stopped()?;
        let broke = "the connection to the guest broke while the setup script ran; it must not \
                     restart or turn off the guest";
        let what = match result {
            Ok(r) => match (r.outcome, r.exit_code) {
                (ExecOutcome::Exited, Some(0)) => return Ok(()),
                (ExecOutcome::Exited, Some(code)) if output.session_broke(code) => broke.to_owned(),
                (ExecOutcome::Exited, Some(code)) => {
                    format!("the setup script ended with exit code {code}")
                }
                (ExecOutcome::TimedOut, _) => format!(
                    "the setup script did not end within {}",
                    duration_text(self.job.timeout)
                ),
                _ => "the setup script was ended from outside".to_owned(),
            },
            Err(why) => format!("{broke}: {why}"),
        };
        Err(ControllerError::Failed(format!(
            "{what} (its output is in {}){}",
            log.display(),
            output.end()
        )))
    }

    /// Makes a Linux guest forget the build.
    fn seal(&self, public_key: &str) -> Result<()> {
        let marker = format!("avm-sealed-{}", &self.job.id[..12]);
        let (program, args) = linux_seal_command(&marker, &self.job.user, public_key);
        let mut printed = SetupOutput::new(&self.build_dir.join("seal.log"));
        let req = GuestExec {
            program,
            args,
            shell: None,
            ..command("", ExecShell::Sh)
        };
        let result = self.session(&req, SEAL_TIMEOUT, &mut |data| printed.add(data));
        self.job.stopped()?;
        if printed.last_lines(ERROR_LINES).contains(&marker) {
            return Ok(());
        }
        let why = result.err().map(|e| format!(": {e}")).unwrap_or_default();
        Err(ControllerError::Failed(format!(
            "the guest could not be sealed{why}{}",
            printed.end()
        )))
    }

    /// Windows: the account's password is one that nobody knows again, as in
    /// a template built from an ISO. Its keys are those of the parent.
    fn forget_password(&self) -> Result<()> {
        let mut printed = SetupOutput::new(&self.build_dir.join("seal.log"));
        let req = command(windows_forget_password_script(), ExecShell::Powershell);
        let result = self.session(&req, SEAL_TIMEOUT, &mut |data| printed.add(data));
        self.job.stopped()?;
        let why = match result {
            Ok(r) if r.outcome == ExecOutcome::Exited && r.exit_code == Some(0) => return Ok(()),
            Ok(_) => String::new(),
            Err(e) => format!(": {e}"),
        };
        Err(ControllerError::Failed(format!(
            "the guest could not be sealed{why}{}",
            printed.end()
        )))
    }

    /// Turns the guest off. A guest that has to be killed, or whose QEMU
    /// dies, has unwritten data, so there is no template from it.
    fn power_off(&self, linux: bool) -> Result<()> {
        self.job.progress("turning the guest off");
        if !linux {
            // Unlike the power button, `/s` also keeps Windows from its fast
            // startup, which leaves a sleeping system on the disk. A Linux
            // guest was told by the seal, after which no key fits.
            let args = ["/s", "/f", "/t", "1"];
            let req = GuestExec {
                program: "shutdown.exe".to_owned(),
                args: args.map(str::to_owned).to_vec(),
                shell: None,
                ..command("", ExecShell::Powershell)
            };
            // The session may end with the guest.
            let _ = self.session(&req, SEAL_TIMEOUT, &mut |_| {});
        }
        for press_button in [false, true] {
            if press_button {
                let _ = self.watched.machine().powerdown();
            }
            let since = Instant::now();
            while since.elapsed() < POWER_OFF_TIMEOUT {
                if let Some(exit) = self.watched.exited() {
                    let seen = &lock(&self.watched.seen).0;
                    return if seen.turned_off {
                        Ok(())
                    } else if seen.rebooting {
                        Err(ControllerError::Failed(
                            "the guest restarted instead of turning itself off".into(),
                        ))
                    } else {
                        Err(ControllerError::Failed(format!(
                            "the build's guest ended without turning itself off ({exit})"
                        )))
                    };
                }
                self.job.stopped()?;
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        Err(ControllerError::Failed(format!(
            "the guest did not turn itself off within {}; serial log:\n{}",
            duration_text(2 * POWER_OFF_TIMEOUT),
            self.job.serial_tail(&self.build_dir)
        )))
    }
}

/// `text` as a script of `shell`, its output as it comes.
fn command(text: &str, shell: ExecShell) -> GuestExec {
    GuestExec {
        vm: String::new(),
        program: text.to_owned(),
        args: Vec::new(),
        cwd: None,
        env: Default::default(),
        timeout_secs: None,
        stream: true,
        shell: Some(shell),
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    /// The length of `arg` as the standard library quotes it on Windows: a
    /// quotation mark is escaped, and so are backslashes right before it.
    fn windows_quoted(arg: &str) -> usize {
        let (mut extra, mut backslashes) = (2, 0);
        for c in arg.chars() {
            match c {
                '\\' => backslashes += 1,
                '"' => {
                    extra += backslashes + 1;
                    backslashes = 0;
                }
                _ => backslashes = 0,
            }
        }
        arg.encode_utf16().count() + extra + backslashes
    }

    /// A script at the limit still fits a Windows host's command line.
    #[test]
    fn the_longest_script_fits_a_command_line() {
        for part in ["a", "'", "\"", "\\", "\\\"", "'\"", "\u{e4}"] {
            let mut script = String::new();
            while command_line_bytes(&script) + 8 <= MAX_SETUP_SCRIPT_BYTES {
                script.push_str(part);
            }
            let args = [
                "-c".to_owned(),
                avm_guest::LINUX_BASH_WRAPPER.to_owned(),
                "avm-bash".to_owned(),
                script,
            ];
            let remote = avm_guest::linux_exec_command("/bin/sh", &args, None, &[]);
            let quoted = windows_quoted(&avm_guest::remote_command_line(&remote));
            assert!(quoted < 30 << 10, "{part:?}: {quoted}");
        }
    }

    #[test]
    fn output_ends_with_its_last_lines() {
        let dir = std::env::temp_dir().join(format!("avm-layer-out-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut out = SetupOutput::new(&dir.join("log"));
        assert_eq!(out.end(), " and printed nothing");
        out.add(b"one\n 10%\r 55%\r100%\r\n\x1b[1mtwo\x1b[0m\n\n");
        assert_eq!(out.last_lines(2), ["100%", "two"]);
        for i in 0..5_000 {
            out.add(format!("line {i} \u{e4}\n").as_bytes());
        }
        let end = out.end();
        assert!(end.ends_with("line 4999 \u{e4}"), "{end}");
        assert!(end.len() < ERROR_BYTES + 100, "{}", end.len());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
