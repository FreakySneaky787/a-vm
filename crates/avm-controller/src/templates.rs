// SPDX-License-Identifier: Apache-2.0

//! Templates and VMs made from them (Phase 2 slice 2, ADR-0019, ADR-0020).
//!
//! A Linux template is built from a cloud image in a background job:
//! 1. the image is checked and converted into `templates/<id>/base.qcow2`;
//! 2. one build boot with a cloud-init seed installs the QEMU Guest Agent,
//!    resets cloud-init and the machine id, prints a sealed marker to the
//!    serial port and powers off (sshd must be there). The agent comes from
//!    the pinned package on the seed volume when it was fetched, else from
//!    the guest's package manager; without either (no network, or
//!    `offline`, which cuts the build guest off the network) the template
//!    has no agent and its VMs are checked for readiness over SSH alone;
//! 3. only a build that printed the marker becomes `ready`; its base disk is
//!    made read-only and its SHA-512 recorded.
//!
//! A Windows template is built from the user's installation ISO (Phase 2
//! slice 6): an unattended install from the ISO, with the answer file on a
//! removable USB volume, creates the guest account with the template's SSH
//! client key, installs OpenSSH Server, prints the host key to COM1 and
//! powers off. Under WHPX every guest reboot ends QEMU, so the build starts
//! it again on the same disk. Windows 11 gets Secure Boot and a TPM where
//! the host has both; elsewhere Setup's hardware checks are bypassed, which
//! is an unsupported Windows 11 configuration (ADR-0010).
//!
//! A VM from a Linux template gets a qcow2 overlay on the base, its own SSH
//! client key and host key, and a cloud-init seed that creates the guest
//! account with that client key and installs that host key at its first
//! boot. A VM from a Windows template gets an overlay and a copy of the
//! template's client key, and shares the template's host key (Windows has
//! no cloud-init; ADR-0020). The controller records the key's path and the
//! pinned host key in `guest_access`; the private keys never leave the data
//! directory.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use avm_domain::{
    BootDevice, ClientKind, DiskConfig, Firmware, GuestAgentSource, GuestConfig, GuestOs,
    GuestProfile, LiveIso, VmConfig, format_size,
};
use avm_guest::cloudinit::{
    AgentInstall, PINNED_AGENT_FILE, PINNED_AGENT_ON_SEED, PINNED_AGENT_SHA512, agent_from_serial,
};
use avm_guest::windows::{
    OPENSSH_MSI_FILE, OPENSSH_MSI_ON_VOLUME, OPENSSH_MSI_SHA512, SETUP_FAILED_PREFIX,
    SETUP_VOLUME_LABEL, parse_host_key,
};
use avm_guest::{
    NoCloudSeed, Seal, SshProvisioning, WindowsUnattend, sealed_marker, write_seed_files,
    write_setup_files,
};
use avm_storage::{
    AuditEvent, DataLayout, GuestAccess, NewDisk, NewTemplate, OverlayBase, Store, TemplateRecord,
    TemplateState, create_private_dir, is_valid_id,
};
use avm_vm::{Backend, LaunchRequest, Machine, SetupVolume};

use crate::Caller;
use crate::import::check_importable;
use crate::model::{CreateTemplate, CreateVmFromTemplate, TemplateDeleted, TemplateView};
use crate::{
    Controller, ControllerError, DiskImages, GuestChannel, KeyGen, Live, Result, VmDetail,
    check_disk_size, refuse_invalid, remove_file, vm_target,
};

/// Guest account of a template unless the request names another.
pub const DEFAULT_GUEST_USER: &str = "avm";
/// Default and longest build boot.
pub const DEFAULT_BUILD_TIMEOUT_SECS: u32 = 1800;
/// Default for a Windows build: the install took 23 min on a desktop and
/// 110 min on a laptop under WHPX.
pub const DEFAULT_WINDOWS_BUILD_TIMEOUT_SECS: u32 = 3 * 3600;
/// The image installed from a Windows ISO unless the request names another.
pub const DEFAULT_WINDOWS_EDITION: &str = "Windows 11 Pro";
/// System disk of a Windows template (thin: qcow2 grows on use).
const WINDOWS_DISK_BYTES: u64 = 64 << 30;
/// Computer name of every Windows template guest.
const WINDOWS_COMPUTER_NAME: &str = "AVM-WIN11";
/// Windows Setup reboots two or three times; more means a reboot loop.
const MAX_SETUP_BOOTS: u32 = 8;
/// The ISO's boot manager waits a few seconds for a key press. The build
/// presses Space until OVMF reports on the serial port that it started the
/// DVD, plus [`BOOT_KEY_AFTER_DVD`]; without that line, for
/// [`BOOT_KEY_WINDOW`]. Firmware start took over 20 s under WHPX on a laptop
/// (2026-12-16), and a fixed 20 s window missed the prompt.
const BOOT_KEY_WINDOW: Duration = Duration::from_secs(60);
const BOOT_KEY_AFTER_DVD: Duration = Duration::from_secs(10);
const BOOT_KEY_MAX: Duration = Duration::from_secs(120);

/// OVMF's serial line when it starts booting the DVD.
fn dvd_boot_started(serial: &str) -> bool {
    serial
        .lines()
        .any(|l| l.contains("BdsDxe: starting Boot") && l.contains("DVD-ROM"))
}

/// OVMF fell through to its built-in shell: nothing bootable started.
fn in_firmware_shell(serial: &str) -> bool {
    serial
        .lines()
        .any(|l| l.contains("BdsDxe: starting Boot") && l.contains("EFI Internal Shell"))
}
/// The setup script ends with `Stop-Computer`.
const SETUP_POWEROFF_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// After that, the power button gets this long.
const POWERDOWN_TIMEOUT: Duration = Duration::from_secs(180);
/// A screenshot of a running Windows build, for people to look at.
const SCREENSHOT_EVERY: Duration = Duration::from_secs(60);
/// The template's SSH client key; VMs from it get a copy.
pub(crate) const TEMPLATE_KEY: &str = "guest_key";
pub const MAX_BUILD_TIMEOUT_SECS: u32 = 4 * 3600;
/// Shortest template id prefix accepted as a reference.
pub const MIN_TEMPLATE_PREFIX: usize = 4;
/// Longest time a Linux build gives the guest's package manager for the
/// agent, when the pinned package is not there or does not fit the image.
const AGENT_PACKAGE_MANAGER_SECS: u32 = 600;
/// The SSH server the guest channel needs (ADR-0019). Cloud images ship it.
const SSH_SERVER: &str = "/usr/sbin/sshd";
/// File name of a template's base disk in its directory.
pub(crate) const BASE_DISK: &str = "base.qcow2";
/// An ISO template's copy of its ISO, in the template directory.
const LIVE_ISO: &str = "live.iso";
/// An ISO template's last screen of a failed probe boot.
const PROBE_SHOT: &str = "probe.png";
/// How long an ISO template's probe boot may take unless the request says.
pub const DEFAULT_LIVE_ISO_PROBE_SECS: u32 = 600;
/// The empty disk of a VM from an ISO template unless the request says.
pub const LIVE_ISO_DISK_BYTES: u64 = 20 << 30;
/// Longest error kept for a failed build.
const MAX_BUILD_ERROR: usize = 2000;

/// A running template build.
pub(crate) struct TemplateJob {
    progress: String,
    cancel: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

fn template_target(id: &str) -> Option<String> {
    Some(format!("template:{id}"))
}

/// A cloud-init host name from a VM name: lowercase, `_` becomes `-`.
fn hostname_for(name: &str) -> String {
    name.chars()
        .map(|c| match c {
            '_' => '-',
            c => c.to_ascii_lowercase(),
        })
        .collect()
}

pub(crate) fn truncate(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut cut = max;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}…", &text[..cut])
}

/// The last `lines` lines of a text file, without escape sequences and
/// control characters (a guest wrote them), or an empty string.
fn file_tail(path: &Path, lines: usize) -> String {
    let text = std::fs::read(path)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    let all: Vec<&str> = text.lines().collect();
    let tail: Vec<String> = all[all.len().saturating_sub(lines)..]
        .iter()
        .map(|l| crate::diagnostics::clean(l))
        .collect();
    tail.join("\n")
}

/// The shutdowns a build machine reported.
#[derive(Default)]
pub(crate) struct Shutdowns {
    /// The last one was a guest reboot.
    pub(crate) rebooting: bool,
    /// The last one was the guest turning itself off.
    pub(crate) turned_off: bool,
    /// Its reason, e.g. `guest-reset`.
    last: String,
}

impl Shutdowns {
    /// Notes `event`; returns whether there was one.
    pub(crate) fn watch(&mut self, event: Option<avm_vm::MachineEvent>) -> bool {
        match event {
            Some(avm_vm::MachineEvent::Shutdown {
                guest,
                reboot,
                reason,
            }) => {
                self.rebooting = reboot;
                self.turned_off = guest && !reboot;
                self.last = reason;
                true
            }
            Some(_) => true,
            None => false,
        }
    }
}

/// Renames the logs of a finished boot of a template build to
/// `<name>-boot<n>.<ext>`, because the next launch starts them afresh.
fn keep_boot_logs(backend: &dyn Backend, build_dir: &Path, boot: u32) {
    for log in backend.log_files(build_dir) {
        let path = &log.path;
        let (Some(stem), Some(ext)) = (path.file_stem(), path.extension()) else {
            continue;
        };
        let name = format!(
            "{}-boot{boot}.{}",
            stem.to_string_lossy(),
            ext.to_string_lossy()
        );
        let _ = std::fs::rename(path, build_dir.join(name));
    }
}

/// Makes a file read-only for everyone (the immutable base disk).
fn make_read_only(path: &Path) -> std::io::Result<()> {
    let mut perms = std::fs::metadata(path)?.permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        perms.set_mode(0o444);
    }
    #[cfg(not(unix))]
    perms.set_readonly(true);
    std::fs::set_permissions(path, perms)
}

/// Removes a template directory, including its read-only base disk.
fn remove_template_dir(dir: &Path) -> std::io::Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            make_deletable(&entry.path());
        }
    }
    std::fs::remove_dir_all(dir)
}

/// Windows refuses to delete read-only files, such as a template's disk.
fn make_deletable(path: &Path) {
    if cfg!(windows)
        && let Ok(meta) = std::fs::metadata(path)
    {
        let mut perms = meta.permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        let _ = std::fs::set_permissions(path, perms);
    }
}

impl Live {
    fn template_jobs(
        &self,
    ) -> std::sync::MutexGuard<'_, std::collections::HashMap<String, TemplateJob>> {
        self.templates.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn set_progress(&self, id: &str, progress: &str) {
        if let Some(job) = self.template_jobs().get_mut(id) {
            job.progress = progress.to_owned();
        }
    }

    fn progress(&self, id: &str) -> Option<String> {
        self.template_jobs().get(id).map(|j| j.progress.clone())
    }
}

/// What a build works with: the template's defaults, guest account, time
/// limit and source.
pub(crate) type BuildPlan = (VmConfig, String, Duration, BuildSource);

/// What a build starts from.
pub(crate) enum BuildSource {
    /// A Linux cloud image. `offline`: the build guest reaches nothing
    /// outside its VM.
    CloudImage { image: PathBuf, offline: bool },
    /// The user's Windows installation ISO and the image to install from it.
    WindowsIso { iso: PathBuf, edition: String },
    /// A Linux live ISO (spec 2026-12-21): copied and booted once as a
    /// probe. Its settings are in the template's `live_iso`.
    LiveIso { iso: PathBuf },
    /// Another template and a setup script (ADR-0038).
    Layer(Box<crate::layers::Layer>),
}

/// What a finished build recorded.
pub(crate) struct Built {
    pub(crate) sha512: String,
    pub(crate) size: u64,
    /// The host key all VMs of the template share (Windows).
    pub(crate) host_public_key: Option<String>,
    /// How the guest got the QEMU Guest Agent.
    pub(crate) guest_agent: GuestAgentSource,
    /// Extra words for the audit detail.
    pub(crate) note: String,
    /// The template's defaults as the build finished them (ISO templates:
    /// the ISO's checksum), to record with the template.
    pub(crate) config: Option<VmConfig>,
}

/// Everything the build thread needs.
pub(crate) struct BuildJob {
    pub(crate) live: Arc<Live>,
    pub(crate) images: Arc<dyn DiskImages>,
    pub(crate) backend: Arc<dyn Backend>,
    pub(crate) channel: Arc<dyn GuestChannel>,
    pub(crate) keygen: Arc<dyn KeyGen>,
    pub(crate) layout: DataLayout,
    pub(crate) run_dir: PathBuf,
    pub(crate) id: String,
    pub(crate) source: BuildSource,
    /// The template's defaults; the build boots with them.
    pub(crate) config: VmConfig,
    pub(crate) user: String,
    pub(crate) timeout: Duration,
    pub(crate) cancel: Arc<AtomicBool>,
    /// Where `scripts/fetch-openssh-windows.sh` puts the Win32-OpenSSH MSI
    /// and `scripts/fetch-qemu-guest-agent-debian.sh` the agent package.
    pub(crate) guest_tools: Option<PathBuf>,
    /// ISO templates with a login: the password the probe logs in with.
    pub(crate) login_password: Option<String>,
}

/// A pinned file in `guest_tools`: `Ok(None)` if it is not there, an error
/// if a file is there but is not the pinned one.
fn pinned_tool(
    guest_tools: Option<&Path>,
    file: &str,
    sha512: &str,
    what: &str,
    script: &str,
) -> Result<Option<PathBuf>> {
    let Some(path) = guest_tools.map(|d| d.join(file)) else {
        return Ok(None);
    };
    if !path.is_file() {
        return Ok(None);
    }
    let digest = avm_qemu::sha512_file(&path)
        .map_err(|e| ControllerError::Failed(format!("reading {}: {e}", path.display())))?;
    if digest != sha512 {
        return Err(ControllerError::Failed(format!(
            "{} is not the pinned {what} (SHA-512 differs); delete it and run {script} again",
            path.display()
        )));
    }
    Ok(Some(path))
}

/// The pinned QEMU Guest Agent package for Debian 13 in `guest_tools`
/// (ADR-0020), like [`openssh_msi`].
pub(crate) fn pinned_agent(guest_tools: Option<&Path>) -> Result<Option<PathBuf>> {
    pinned_tool(
        guest_tools,
        PINNED_AGENT_FILE,
        PINNED_AGENT_SHA512,
        "QEMU Guest Agent package",
        "scripts/fetch-qemu-guest-agent-debian.sh",
    )
}

/// The pinned Win32-OpenSSH MSI in `guest_tools`: `Ok(None)` if it is not
/// there, an error if a file is there but is not the pinned one.
pub(crate) fn openssh_msi(guest_tools: Option<&Path>) -> Result<Option<PathBuf>> {
    pinned_tool(
        guest_tools,
        OPENSSH_MSI_FILE,
        OPENSSH_MSI_SHA512,
        "Win32-OpenSSH release",
        "scripts/fetch-openssh-windows.sh",
    )
}

/// Refuses the name of a template that exists.
pub(crate) fn check_name(store: &Store, name: &str) -> Result<()> {
    if store.template_by_name(name)?.is_some() {
        return Err(ControllerError::Conflict(format!(
            "a template named {name:?} already exists"
        )));
    }
    Ok(())
}

impl BuildJob {
    pub(crate) fn progress(&self, what: &str) {
        self.live.set_progress(&self.id, what);
    }

    pub(crate) fn dir(&self) -> Result<PathBuf> {
        self.layout
            .template_dir(&self.id)
            .map_err(|e| ControllerError::Internal(e.to_string()))
    }

    /// Runs the build.
    fn run(&self) -> Result<Built> {
        match &self.source {
            BuildSource::CloudImage { image, offline } => self.run_linux(image, *offline),
            BuildSource::WindowsIso { iso, edition } => self.run_windows(iso, edition),
            BuildSource::LiveIso { iso } => {
                let copy = self.dir()?.join(LIVE_ISO);
                let built = self.run_live_iso(iso, &copy);
                if built.is_err() {
                    let _ = remove_file(&copy);
                }
                built
            }
            BuildSource::Layer(layer) => self.run_layer(layer),
        }
    }

    /// Copies a live ISO into the template directory and boots it once:
    /// the template is ready if the copy reaches its ready condition
    /// ([`crate::liveiso`]).
    fn run_live_iso(&self, iso: &Path, copy: &Path) -> Result<Built> {
        use crate::liveiso::{LiveReady, Readiness, TICK};
        use avm_vm::bootmenu::{BootMenu, MenuAction, fingerprint};

        let dir = self.dir()?;
        create_private_dir(&dir).map_err(|e| ControllerError::Internal(e.to_string()))?;
        self.progress("copying the ISO");
        let (sha256, size) = (|| {
            let mut file = std::fs::File::create(copy)?;
            let hashed = crate::media::hash_file(iso, Some(&mut file))?;
            file.sync_all()?;
            Ok::<_, std::io::Error>(hashed)
        })()
        .map_err(|e| {
            ControllerError::Failed(format!("cannot copy the ISO {}: {e}", iso.display()))
        })?;
        make_read_only(copy).map_err(|e| ControllerError::Internal(e.to_string()))?;
        self.stopped()?;

        let mut config = self.config.clone();
        let Some(live) = config.live_iso.as_mut() else {
            return Err(ControllerError::Internal(
                "an ISO template without live_iso".into(),
            ));
        };
        live.iso_sha256 = sha256.clone();
        let live = live.clone();

        self.progress("booting the ISO once to check it");
        let probe_dir = dir.join("probe");
        let login = match (&live.login_user, &self.login_password) {
            (Some(user), Some(password)) => Some((user.clone(), password.clone())),
            (None, _) => None,
            (Some(_), None) => {
                return Err(ControllerError::Internal(
                    "an ISO template with a login but no password".into(),
                ));
            }
        };
        let request = LaunchRequest {
            vm_id: self.id.clone(),
            config: config.clone(),
            vm_dir: probe_dir.clone(),
            run_dir: self.run_dir.clone(),
            ssh_forward_port: None,
            qga_socket: None,
            restrict_network: false,
            test_port: None,
            setup_volume: None,
            boot_keys: false,
            // This probe presses the key itself (it launches without the
            // supervisor).
            boot_menu_enter: false,
            shell_serial: login.is_some(),
            append_serial: false,
        };
        let mut machine = self
            .backend
            .launch(&request)
            .map_err(|e| ControllerError::Failed(format!("the ISO did not start: {e}")))?;
        let shot = dir.join(PROBE_SHOT);
        let serial_path = self
            .backend
            .log_files(&probe_dir)
            .into_iter()
            .find(|f| f.name == "serial")
            .map(|f| f.path);
        let started = Instant::now();
        let line = login.as_ref().and_then(|_| {
            self.backend.serial_connector(&request).map(|connect| {
                avm_vm::serialline::SerialLine::start(
                    probe_dir.join(avm_vm::serialline::CONSOLE_LOG),
                    connect,
                )
            })
        });
        // A login needs its kernel line edit, which the menu handling types.
        let mut menu = (live.boot_menu_enter || live.kernel_edit.is_some())
            .then(|| BootMenu::new(started, live.kernel_edit.is_some()));
        let mut ready = if login.is_some() {
            LiveReady::with_login()
        } else {
            LiveReady::new(live.ready_text.clone())
        };
        let mut last_poke = started;
        let outcome = loop {
            let now = Instant::now();
            let fp = machine
                .screendump(&shot)
                .ok()
                .and_then(|()| std::fs::read(&shot).ok())
                .map(|png| fingerprint(&png));
            match menu.as_mut().map(|m| m.next(now, fp)) {
                Some(MenuAction::PressEnter) => {
                    let _ = machine.send_key("ret");
                }
                Some(MenuAction::StopCountdown) => {
                    let _ = machine.send_key(avm_vm::bootmenu::COUNTDOWN_STOP_KEY);
                }
                Some(MenuAction::EditKernelLine) => {
                    if let (Some(edit), Some(m)) = (&live.kernel_edit, menu.as_mut()) {
                        // The keys and the check share the one machine.
                        let shared = std::cell::RefCell::new(&mut machine);
                        let opened = avm_vm::bootmenu::type_edit(
                            edit,
                            m.screen_before_edit(),
                            &mut |k| {
                                let _ = shared.borrow_mut().send_key(k);
                            },
                            &mut || {
                                shared.borrow_mut().screendump(&shot).ok()?;
                                std::fs::read(&shot).ok().map(|png| fingerprint(&png))
                            },
                        );
                        if !opened {
                            m.editor_did_not_open();
                        }
                    }
                }
                _ => {}
            }
            let serial = match &line {
                Some(line) => String::from_utf8_lossy(&line.received().1).into_owned(),
                None => serial_path
                    .as_deref()
                    .and_then(|p| std::fs::read(p).ok())
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .unwrap_or_default(),
            };
            let menu_done = menu.as_ref().is_none_or(BootMenu::done);
            let stage = match ready.next(now, &serial, fp, menu_done) {
                Readiness::Ready => match (&line, &login) {
                    (Some(line), Some((user, password))) => {
                        self.progress("logging in on the serial console");
                        let counter = Arc::clone(line);
                        let cancel = Arc::clone(&self.cancel);
                        match crate::serialshell::SerialSession::login(
                            line,
                            Box::new(move || Some(counter.boots())),
                            user,
                            password,
                            started + self.timeout,
                            &|| !cancel.load(Ordering::SeqCst),
                        ) {
                            Ok(session) => {
                                session.close();
                                break Ok(());
                            }
                            Err(why) => break Err(why),
                        }
                    }
                    _ => break Ok(()),
                },
                Readiness::Waiting(stage) => stage,
            };
            if let Some(line) = &line
                && stage == "login prompt"
                && last_poke.elapsed() >= crate::serialshell::READY_POKE
                && let Ok(claim) = line.claim()
            {
                let _ = claim.line().send(b"\r");
                last_poke = Instant::now();
            }
            if let Some(exit) = machine.exited() {
                break Err(format!(
                    "the ISO's VM ended ({exit}) before {}",
                    crate::liveiso::waiting_message(stage)
                ));
            }
            if self.cancel.load(Ordering::SeqCst) {
                break Err("the build was stopped".into());
            }
            if started.elapsed() >= self.timeout {
                break Err(format!(
                    "the probe boot did not reach {} within {} s",
                    crate::liveiso::waiting_message(stage),
                    self.timeout.as_secs()
                ));
            }
            let _ = machine.next_event(TICK);
        };
        let _ = machine.kill();
        drop(machine);
        if let Some(line) = &line {
            line.stop();
        }
        let _ = std::fs::remove_dir_all(&self.run_dir);
        if let Err(why) = outcome {
            return Err(ControllerError::Failed(format!(
                "{why}; last screen: {}; serial:\n{}",
                shot.display(),
                serial_path
                    .as_deref()
                    .map(|p| file_tail(p, 20))
                    .unwrap_or_default()
            )));
        }
        let _ = remove_file(&shot);
        let _ = std::fs::remove_dir_all(&probe_dir);
        self.progress("recording the ISO");
        let sha512 = avm_qemu::sha512_file(copy)
            .map_err(|e| ControllerError::Internal(format!("{}: {e}", copy.display())))?;
        Ok(Built {
            sha512,
            size,
            host_public_key: None,
            guest_agent: GuestAgentSource::None,
            note: format!(", live ISO sha256 {sha256}"),
            config: Some(config),
        })
    }

    pub(crate) fn stopped(&self) -> Result<()> {
        if self.cancel.load(Ordering::SeqCst) {
            return Err(ControllerError::Failed("the build was stopped".into()));
        }
        Ok(())
    }

    /// Builds a Linux template from a cloud image. `offline`: the build
    /// guest reaches nothing outside its VM.
    fn run_linux(&self, image: &Path, offline: bool) -> Result<Built> {
        let dir = self.dir()?;
        let base = dir.join(BASE_DISK);

        self.progress("checking the image");
        let info = self
            .images
            .inspect(image)
            .map_err(ControllerError::Failed)?;
        check_importable(&info, image)?;

        self.progress("converting the image");
        create_private_dir(&dir).map_err(|e| ControllerError::Internal(e.to_string()))?;
        self.images
            .convert(image, &info.format, &base)
            .map_err(ControllerError::Failed)?;

        self.progress("writing the build seed");
        let seed_dir = dir.join("build-seed");
        create_private_dir(&seed_dir).map_err(|e| ControllerError::Internal(e.to_string()))?;
        let pinned = match pinned_agent(self.guest_tools.as_deref())? {
            Some(package) => {
                std::fs::copy(&package, seed_dir.join(PINNED_AGENT_ON_SEED)).map_err(|e| {
                    ControllerError::Internal(format!("copying {}: {e}", package.display()))
                })?;
                true
            }
            None => false,
        };
        let marker = format!("avm-build-{}", &self.id[..12]);
        let seed = NoCloudSeed {
            instance_id: format!("avm-build-{}", self.id),
            hostname: "avm-template".into(),
            ready_marker: marker.clone(),
            ssh: None,
            agent: Some(AgentInstall {
                pinned,
                package_manager: !offline,
                timeout_secs: AGENT_PACKAGE_MANAGER_SECS,
            }),
            start_services: Vec::new(),
            seal: Some(Seal {
                require_executables: vec![SSH_SERVER.into()],
            }),
            test_network: None,
        };
        write_seed_files(&seed, &seed_dir).map_err(|e| ControllerError::Failed(e.to_string()))?;

        self.progress(if offline {
            "booting without network access to install the guest agent"
        } else {
            "booting to install the guest agent"
        });
        let mut config = self.config.clone();
        config.system_disk = Some(DiskConfig {
            path: base.clone(),
            bus: VmConfig::default_disk_bus(config.guest_os),
        });
        config.guest = Some(GuestConfig {
            profile: GuestProfile::Linux,
            user: self.user.clone(),
            seed_dir: Some(seed_dir.clone()),
            agentless: false,
        });
        let build_dir = dir.join("build");
        let request = LaunchRequest {
            vm_id: self.id.clone(),
            config,
            vm_dir: build_dir.clone(),
            run_dir: self.run_dir.clone(),
            ssh_forward_port: None,
            qga_socket: None,
            restrict_network: offline,
            test_port: None,
            setup_volume: None,
            boot_keys: false,
            boot_menu_enter: false,
            shell_serial: false,
            append_serial: false,
        };
        let mut machine = self
            .backend
            .launch(&request)
            .map_err(|e| ControllerError::Failed(format!("the build boot failed: {e}")))?;
        let started = Instant::now();
        let exit = loop {
            if let Some(exit) = machine.exited() {
                break exit;
            }
            if self.cancel.load(Ordering::SeqCst) {
                let _ = machine.kill();
                return Err(ControllerError::Failed("the build was stopped".into()));
            }
            if started.elapsed() >= self.timeout {
                let _ = machine.kill();
                return Err(ControllerError::Failed(format!(
                    "the build boot did not power off within {} s; serial log:\n{}",
                    self.timeout.as_secs(),
                    self.serial_tail(&build_dir)
                )));
            }
            let _ = machine.next_event(Duration::from_millis(500));
        };
        drop(machine);
        let _ = std::fs::remove_dir_all(&self.run_dir);

        let serial = self
            .backend
            .log_files(&build_dir)
            .into_iter()
            .find(|f| f.name == "serial")
            .map(|f| f.path);
        let sealed = sealed_marker(&marker);
        let output = serial
            .as_deref()
            .and_then(|p| std::fs::read(p).ok())
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        if !output.contains(&sealed) {
            return Err(ControllerError::Failed(format!(
                "the build boot ended ({exit}) without sealing the disk; cloud-init failed \
                 or the image has no SSH server ({SSH_SERVER}). Serial log:\n{}",
                self.serial_tail(&build_dir)
            )));
        }
        let guest_agent = agent_from_serial(&output, &marker)
            .and_then(GuestAgentSource::parse)
            .ok_or_else(|| {
                ControllerError::Failed(format!(
                    "the build boot sealed the disk without reporting the guest agent. \
                     Serial log:\n{}",
                    self.serial_tail(&build_dir)
                ))
            })?;
        let _ = std::fs::remove_dir_all(&seed_dir);

        let (sha512, size) = self.seal_base(&base)?;
        let note = match guest_agent {
            GuestAgentSource::Pinned => ", guest agent from the pinned package",
            GuestAgentSource::PackageManager => ", guest agent from the package manager",
            GuestAgentSource::None => ", no guest agent (readiness over SSH only)",
        };
        Ok(Built {
            sha512,
            size,
            host_public_key: None,
            guest_agent,
            note: note.to_owned(),
            config: None,
        })
    }

    /// Makes the base disk read-only and returns its SHA-512 and size.
    pub(crate) fn seal_base(&self, base: &Path) -> Result<(String, u64)> {
        self.progress("recording the base disk");
        make_read_only(base).map_err(|e| ControllerError::Internal(e.to_string()))?;
        let size = self
            .images
            .inspect(base)
            .map_err(ControllerError::Failed)?
            .virtual_size;
        let sha512 = avm_qemu::sha512_file(base)
            .map_err(|e| ControllerError::Internal(format!("hashing the base disk: {e}")))?;
        Ok((sha512, size))
    }

    /// Builds a Windows template from the user's installation ISO.
    fn run_windows(&self, iso: &Path, edition: &str) -> Result<Built> {
        let dir = self.dir()?;
        let base = dir.join(BASE_DISK);
        create_private_dir(&dir).map_err(|e| ControllerError::Internal(e.to_string()))?;

        self.progress("hashing the ISO");
        let iso_sha512 = avm_qemu::sha512_file(iso)
            .map_err(|e| ControllerError::Failed(format!("reading the ISO: {e}")))?;
        self.stopped()?;

        self.progress("creating the system disk");
        self.images
            .create(&base, WINDOWS_DISK_BYTES)
            .map_err(ControllerError::Failed)?;

        self.progress("writing the answer file");
        let key_path = dir.join(TEMPLATE_KEY);
        let key = self
            .keygen
            .generate(&key_path, &format!("avm-template-{}", &self.id[..8]))
            .map_err(|e| ControllerError::Failed(format!("generating the client key: {e}")))?;
        // The private key comes from the OS random source via ssh-keygen;
        // its digest is an unpredictable password without another
        // dependency. It is used for the one-time automatic logon only, and
        // password logins over SSH are disabled in the guest.
        let digest = avm_qemu::sha512_file(&key_path)
            .map_err(|e| ControllerError::Internal(format!("reading the client key: {e}")))?;
        let build_dir = dir.join("build");
        let setup_dir = build_dir.join("setup");
        create_private_dir(&build_dir).map_err(|e| ControllerError::Internal(e.to_string()))?;
        create_private_dir(&setup_dir).map_err(|e| ControllerError::Internal(e.to_string()))?;
        let marker = format!("avm-ready-{}", &self.id[..12]);
        let unattend = WindowsUnattend {
            image_name: edition.to_owned(),
            computer_name: WINDOWS_COMPUTER_NAME.to_owned(),
            admin_user: self.user.clone(),
            admin_password: format!("Avm-{}", &digest[..24]),
            authorized_key: key.public_key,
            ready_marker: marker.clone(),
            bypass_hardware_checks: self.config.firmware != Firmware::UefiSecureBootTpm,
        };
        let mut offline_ssh = false;
        let installed = write_setup_files(&unattend, &setup_dir)
            .map_err(ControllerError::Failed)
            .and_then(|_| self.stage_openssh(&setup_dir))
            .and_then(|staged| {
                offline_ssh = staged;
                self.install_windows(&base, iso, &build_dir, &setup_dir, &marker)
            });
        // The answer file holds the account's password: it never stays.
        let _ = std::fs::remove_dir_all(&setup_dir);
        let _ = std::fs::remove_dir_all(&self.run_dir);
        let host_public_key = installed?;
        self.drop_firmware_state(&build_dir);
        let (sha512, size) = self.seal_base(&base)?;
        Ok(Built {
            sha512,
            size,
            host_public_key: Some(host_public_key),
            // No QGA in Windows guests (ADR-0019 D4).
            guest_agent: GuestAgentSource::None,
            note: format!(
                ", ISO SHA-512 {}…, OpenSSH {}",
                &iso_sha512[..16],
                if offline_ssh {
                    "from the pinned Win32-OpenSSH MSI"
                } else {
                    "from Windows Update"
                }
            ),
            config: None,
        })
    }

    /// Deletes the build's firmware variables and TPM state: they belong to
    /// the build's guest; each VM from the template gets its own.
    pub(crate) fn drop_firmware_state(&self, build_dir: &Path) {
        let Ok(entries) = std::fs::read_dir(build_dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("uefi-vars.") {
                let _ = std::fs::remove_file(entry.path());
            } else if name == "tpm" {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }

    /// Puts the verified Win32-OpenSSH MSI on the setup volume, so the
    /// guest installs its SSH server offline. Without it the guest uses
    /// Windows Update (needs internet in the guest).
    /// Returns whether it did.
    fn stage_openssh(&self, setup_dir: &Path) -> Result<bool> {
        let Some(msi) = openssh_msi(self.guest_tools.as_deref())? else {
            return Ok(false);
        };
        std::fs::copy(&msi, setup_dir.join(OPENSSH_MSI_ON_VOLUME))
            .map_err(|e| ControllerError::Internal(format!("copying {}: {e}", msi.display())))?;
        Ok(true)
    }

    /// Runs Windows Setup until the guest reports that its setup finished
    /// and powers off. Returns the guest's SSH host key.
    fn install_windows(
        &self,
        base: &Path,
        iso: &Path,
        build_dir: &Path,
        setup_dir: &Path,
        marker: &str,
    ) -> Result<String> {
        let mut config = self.config.clone();
        config.system_disk = Some(DiskConfig {
            path: base.to_path_buf(),
            bus: VmConfig::default_disk_bus(config.guest_os),
        });
        config.cdroms = vec![iso.to_path_buf()];
        config.boot = BootDevice::Cdrom;
        config.guest = None;
        let request = LaunchRequest {
            vm_id: self.id.clone(),
            config,
            vm_dir: build_dir.to_path_buf(),
            run_dir: self.run_dir.clone(),
            ssh_forward_port: None,
            qga_socket: None,
            restrict_network: false,
            test_port: None,
            setup_volume: Some(SetupVolume {
                dir: setup_dir.to_path_buf(),
                label: SETUP_VOLUME_LABEL.to_owned(),
            }),
            // This build presses the key itself (it launches without the
            // supervisor).
            boot_keys: false,
            boot_menu_enter: false,
            shell_serial: false,
            append_serial: false,
        };
        let launch = || {
            self.backend
                .launch(&request)
                .map_err(|e| ControllerError::Failed(format!("the install boot failed: {e}")))
        };
        let serial_path = self
            .backend
            .log_files(build_dir)
            .into_iter()
            .find(|f| f.name == "serial")
            .map(|f| f.path)
            .ok_or_else(|| ControllerError::Internal("the backend keeps no serial log".into()))?;
        let screen = build_dir.join("screen.png");
        let read_serial = || {
            std::fs::read(&serial_path)
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default()
        };
        let fail = |machine: &mut Box<dyn Machine>, why: String| -> ControllerError {
            let shot = machine.screendump(&screen).is_ok();
            let _ = machine.kill();
            let mut message = why;
            if shot {
                message.push_str(&format!("; last screen: {}", screen.display()));
            }
            let tail = file_tail(&serial_path, 10);
            if !tail.is_empty() {
                message.push_str(&format!("; serial log:\n{tail}"));
            }
            ControllerError::Failed(message)
        };

        // A guest reboot arrives as a shutdown with a reset reason; under
        // WHPX QEMU then ends (`-action reboot=shutdown`). Any other end of
        // QEMU is a failure, never a reason to start it again.
        let mut seen = Shutdowns::default();

        self.progress("starting Windows Setup");
        let mut machine = launch()?;
        // The ISO's boot manager waits a few seconds for a key press.
        let pressing = Instant::now();
        let mut until = pressing + BOOT_KEY_WINDOW;
        let mut dvd_seen = false;
        while Instant::now() < until && machine.send_key("spc").is_ok() {
            seen.watch(machine.next_event(Duration::from_millis(300)));
            if !dvd_seen && dvd_boot_started(&read_serial()) {
                dvd_seen = true;
                until = (Instant::now() + BOOT_KEY_AFTER_DVD).min(pressing + BOOT_KEY_MAX);
            }
        }

        let started = Instant::now();
        let mut last_shot = Instant::now();
        let mut boots = 1u32;
        loop {
            let serial = read_serial();
            if let Some(line) = serial.lines().find(|l| l.contains(SETUP_FAILED_PREFIX)) {
                return Err(fail(
                    &mut machine,
                    format!("the guest's setup failed: {}", line.trim()),
                ));
            }
            if serial.contains(marker) {
                break;
            }
            if in_firmware_shell(&serial) {
                return Err(fail(
                    &mut machine,
                    format!(
                        "boot {boots} reached the UEFI shell instead of Windows: the firmware \
                         found nothing to boot{}",
                        if boots == 1 {
                            " (the ISO's \"press any key\" prompt was missed)"
                        } else {
                            ""
                        }
                    ),
                ));
            }
            let minutes = started.elapsed().as_secs() / 60;
            match serial.lines().rev().find(|l| l.contains("avm-setup:")) {
                Some(line) => self.progress(&format!(
                    "installing, {minutes} min, boot {boots}: {}",
                    line.trim()
                )),
                None => self.progress(&format!("installing, {minutes} min, boot {boots}")),
            }
            if let Some(exit) = machine.exited() {
                // Events still queued tell whether the guest rebooted.
                for _ in 0..20 {
                    if !seen.watch(machine.next_event(Duration::from_millis(50))) {
                        break;
                    }
                }
                // Under WHPX a guest reboot ends QEMU; start it again on the
                // same disk and firmware variables. The answer file is still
                // attached. Each boot keeps its logs (`<log>-boot<n>`).
                if seen.rebooting && self.backend.reboot_relaunches() && boots < MAX_SETUP_BOOTS {
                    drop(machine);
                    keep_boot_logs(&*self.backend, build_dir, boots);
                    boots += 1;
                    seen.rebooting = false;
                    machine = launch()?;
                    continue;
                }
                let mut why = format!("QEMU ended before setup finished ({exit}, boot {boots}");
                if !seen.last.is_empty() {
                    why.push_str(&format!(", last shutdown: {}", seen.last));
                }
                why.push(')');
                let tail = machine.log_tail();
                if !tail.is_empty() {
                    why.push_str(&format!(": {tail}"));
                }
                return Err(fail(&mut machine, why));
            }
            if self.cancel.load(Ordering::SeqCst) {
                let _ = machine.kill();
                return Err(ControllerError::Failed("the build was stopped".into()));
            }
            if started.elapsed() >= self.timeout {
                return Err(fail(
                    &mut machine,
                    format!(
                        "the installation did not finish within {} min",
                        self.timeout.as_secs() / 60
                    ),
                ));
            }
            if last_shot.elapsed() >= SCREENSHOT_EVERY {
                let _ = machine.screendump(&screen);
                last_shot = Instant::now();
            }
            seen.watch(machine.next_event(Duration::from_secs(2)));
        }

        self.progress("setup finished; waiting for Windows to power off");
        let mut deadline = Instant::now() + SETUP_POWEROFF_TIMEOUT;
        let mut pressed = false;
        while machine.exited().is_none() {
            if Instant::now() >= deadline {
                if pressed {
                    let _ = machine.kill();
                    break;
                }
                let _ = machine.powerdown();
                pressed = true;
                deadline = Instant::now() + POWERDOWN_TIMEOUT;
            }
            let _ = machine.next_event(Duration::from_millis(500));
        }
        drop(machine);
        parse_host_key(&read_serial()).ok_or_else(|| {
            ControllerError::Failed(format!(
                "Windows finished its setup but did not report its SSH host key on the serial \
                 port; serial log:\n{}",
                file_tail(&serial_path, 10)
            ))
        })
    }

    pub(crate) fn serial_tail(&self, build_dir: &Path) -> String {
        self.backend
            .log_files(build_dir)
            .into_iter()
            .find(|f| f.name == "serial")
            .map(|f| file_tail(&f.path, 30))
            .unwrap_or_default()
    }

    /// Runs the build and records its outcome.
    fn finish(self) {
        let outcome = self.run();
        let mut store = self.live.store();
        let (ok, detail) = match &outcome {
            Ok(built) => match built
                .config
                .as_ref()
                .map_or(Ok(()), |c| store.set_template_config(&self.id, c))
                .and_then(|()| {
                    store.mark_template_ready(
                        &self.id,
                        &built.sha512,
                        built.size,
                        built.host_public_key.as_deref(),
                        built.guest_agent,
                    )
                }) {
                Ok(_) => (
                    true,
                    format!("ready, base disk {}{}", format_size(built.size), built.note),
                ),
                Err(e) => {
                    let message = format!("recording the template failed: {e}");
                    let _ = store.mark_template_failed(&self.id, &message);
                    (false, message)
                }
            },
            Err(e) => {
                let message = truncate(&e.to_string(), MAX_BUILD_ERROR);
                if let Err(e) = store.mark_template_failed(&self.id, &message) {
                    eprintln!(
                        "avm-controller: cannot record the failed build {}: {e}",
                        self.id
                    );
                }
                // The full reason is in the record. The audit log stays when
                // the template is deleted, so it never gets what a guest
                // printed.
                let detail = avm_domain::report::without_guest_output(&message);
                (false, truncate(&detail, 300))
            }
        };
        if let Err(e) = store.append_audit(&AuditEvent {
            client: ClientKind::Avmd,
            client_detail: None,
            action: "template.build".into(),
            target: template_target(&self.id),
            ok,
            detail: Some(detail),
        }) {
            eprintln!(
                "avm-controller: cannot audit the build of template {}: {e}",
                self.id
            );
        }
        drop(store);
        if let Some(job) = self.live.template_jobs().get_mut(&self.id) {
            // The thread handle stays until someone joins it.
            job.progress = if ok { "done" } else { "failed" }.into();
        }
    }
}

impl Controller {
    /// A template by name, else by id or a unique id prefix.
    pub(crate) fn find_template(store: &Store, reference: &str) -> Result<TemplateRecord> {
        if let Some(t) = store.template_by_name(reference)? {
            return Ok(t);
        }
        let lower = reference.to_ascii_lowercase();
        if lower.len() >= MIN_TEMPLATE_PREFIX {
            let mut found = store.templates_with_prefix(&lower)?;
            match found.len() {
                1 => return Ok(found.remove(0)),
                0 => {}
                n => {
                    return Err(ControllerError::invalid(format!(
                        "{n} templates have ids starting with {lower:?}; give more characters"
                    )));
                }
            }
        }
        Err(ControllerError::NotFound(format!(
            "no template named {reference:?}"
        )))
    }

    fn template_view(&self, store: &Store, t: TemplateRecord) -> Result<TemplateView> {
        let mut vms = Vec::new();
        if t.config.live_iso.is_some() {
            for vm in store.list_vms()? {
                if vm
                    .config
                    .live_iso
                    .as_ref()
                    .is_some_and(|l| l.template_id == t.id)
                {
                    vms.push(vm.config.name);
                }
            }
        }
        for disk in store.disks_of_template(&t.id)? {
            if let Some(vm_id) = &disk.vm_id
                && let Some(vm) = store.vm(vm_id)?
            {
                vms.push(vm.config.name);
            }
        }
        let parent = match &t.parent_id {
            Some(id) => store.template(id)?.map(|p| p.name),
            None => None,
        };
        let children = store.templates_from(&t.id)?;
        let progress = if t.state == TemplateState::Building {
            self.live.progress(&t.id)
        } else {
            None
        };
        Ok(TemplateView {
            state: t.state.as_str(),
            progress,
            firmware: t.config.firmware,
            id: t.id,
            name: t.name,
            guest_os: t.guest_os,
            disk_path: t.disk_path,
            size_bytes: t.size_bytes,
            disk_sha512: t.disk_sha512,
            guest_user: t.guest_user,
            source: t.source,
            guest_agent: t.guest_agent,
            error: t.error,
            created_ms: t.created_ms,
            ready_ms: t.ready_ms,
            vms,
            parent,
            parent_id: t.parent_id,
            setup_sha256: t.setup_sha256,
            children: children.into_iter().map(|c| c.name).collect(),
            kind: if t.config.live_iso.is_some() {
                "live_iso"
            } else {
                "disk"
            },
            boot_menu_enter: t.config.live_iso.as_ref().map(|l| l.boot_menu_enter),
            ready_text: t
                .config
                .live_iso
                .as_ref()
                .and_then(|l| l.ready_text.clone()),
            // Known once the ISO is copied.
            iso_sha256: t
                .config
                .live_iso
                .as_ref()
                .filter(|_| t.state == TemplateState::Ready)
                .map(|l| l.iso_sha256.clone()),
            login_user: t
                .config
                .live_iso
                .as_ref()
                .and_then(|l| l.login_user.clone()),
        })
    }

    pub fn list_templates(&self) -> Result<Vec<TemplateView>> {
        let store = self.store();
        store
            .list_templates()?
            .into_iter()
            .map(|t| self.template_view(&store, t))
            .collect()
    }

    pub fn show_template(&self, reference: &str) -> Result<TemplateView> {
        let store = self.store();
        let t = Self::find_template(&store, reference)?;
        self.template_view(&store, t)
    }

    /// `req` with its image or ISO checked for the caller (ADR-0027).
    fn checked_sources(&self, client: &Caller, req: &CreateTemplate) -> Result<CreateTemplate> {
        let mut req = req.clone();
        if let Some(image) = &req.image {
            req.image = Some(self.host_path(client, image, "the image")?);
        }
        if let Some(iso) = &req.iso {
            req.iso = Some(self.host_path(client, iso, "the ISO")?);
        }
        if let Some(setup) = &req.setup {
            req.setup = Some(self.host_path(client, setup, "the setup script")?);
        }
        Ok(req)
    }

    /// Starts building a template and returns it in state `building`.
    /// Progress and the outcome are visible through
    /// [`Controller::show_template`]; the outcome is also audited as
    /// `template.build`.
    pub fn create_template(&self, client: &Caller, req: &CreateTemplate) -> Result<TemplateView> {
        let checked = self.checked_sources(client, req);
        let mut store = self.store();
        let planned = self.audited(&mut store, client, "template.create", None, |store| {
            let req = checked?;
            let planned = self.plan_template(store, &req)?;
            let record = store.insert_template(&planned.0)?;
            if let Some(password) = &req.login_password {
                store.set_template_login(&record.id, password)?;
            }
            let detail = format!("from {}", planned.0.source);
            let target = template_target(&record.id);
            Ok(((record, planned.1), target, Some(detail)))
        });
        let (record, (config, user, timeout, source)) = planned?;
        let cancel = Arc::new(AtomicBool::new(false));
        let job = BuildJob {
            live: Arc::clone(&self.live),
            images: Arc::clone(&self.images),
            backend: Arc::clone(&self.backend),
            channel: Arc::clone(&self.channel),
            keygen: Arc::clone(&self.keygen),
            layout: self.layout.clone(),
            // Short: AF_UNIX socket paths in it are limited to 100 bytes.
            run_dir: self.run_root.join("t").join(&record.id),
            id: record.id.clone(),
            source,
            config,
            user,
            timeout,
            cancel: Arc::clone(&cancel),
            guest_tools: self.guest_tools.clone(),
            login_password: req.login_password.clone(),
        };
        // Registered before the thread starts, so its progress has a home.
        self.live.template_jobs().insert(
            record.id.clone(),
            TemplateJob {
                progress: "starting".into(),
                cancel,
                thread: None,
            },
        );
        let thread = std::thread::Builder::new()
            .name(format!("avm-template-{}", &record.id[..8]))
            .spawn(move || job.finish())
            .map_err(|e| ControllerError::Internal(format!("cannot start the build: {e}")))?;
        if let Some(entry) = self.live.template_jobs().get_mut(&record.id) {
            entry.thread = Some(thread);
        }
        self.template_view(&store, record)
    }

    /// The request checks; returns the template to record, its VM defaults,
    /// guest account, build timeout and what the build starts from.
    fn plan_template(
        &self,
        store: &Store,
        req: &CreateTemplate,
    ) -> Result<(NewTemplate, BuildPlan)> {
        if let Some(layer) = self.plan_layer(store, req)? {
            return Ok(layer);
        }
        let windows = match req.guest_os {
            GuestOs::Linux => false,
            GuestOs::Windows11 => true,
            other => {
                return Err(ControllerError::invalid(format!(
                    "templates for {} guests are not available; A-VM builds Linux templates \
                     from a cloud image and Windows 11 templates from an installation ISO",
                    other.as_str()
                )));
            }
        };
        let source_file = |path: &Option<PathBuf>, what: &str| -> Result<PathBuf> {
            let Some(path) = path else {
                return Err(ControllerError::invalid(format!(
                    "a {} template needs {what}",
                    req.guest_os.as_str()
                )));
            };
            if !path.is_absolute() {
                return Err(ControllerError::invalid(format!(
                    "the path must be absolute: {}",
                    path.display()
                )));
            }
            if !path.is_file() {
                return Err(ControllerError::NotFound(format!(
                    "no file at {}",
                    path.display()
                )));
            }
            Ok(path.clone())
        };
        let mut config = VmConfig::with_defaults(&req.name, req.guest_os);
        let (source, label) = if windows {
            if req.offline {
                return Err(ControllerError::invalid(
                    "offline applies to Linux templates; a Windows build needs no network \
                     access once the pinned OpenSSH MSI is fetched (avm doctor)",
                ));
            }
            if req.image.is_some() {
                return Err(ControllerError::invalid(
                    "a Windows template is installed from an ISO (iso), not from an image",
                ));
            }
            let iso = source_file(&req.iso, "the installation ISO (iso)")?;
            let edition = req
                .edition
                .clone()
                .unwrap_or_else(|| DEFAULT_WINDOWS_EDITION.to_owned());
            if edition.is_empty()
                || edition.len() > 64
                || !edition
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == ' ')
            {
                return Err(ControllerError::invalid(format!(
                    "{edition:?} is not an edition name such as \"Windows 11 Pro\" (letters, \
                     digits and spaces, at most 64)"
                )));
            }
            // Secure Boot and a TPM where the host has both; otherwise
            // Setup's checks are bypassed (ADR-0010).
            config.firmware = match req.firmware {
                Some(f) => f,
                None => {
                    let host = self.backend.host().map_err(ControllerError::Failed)?;
                    if host.tpm && host.smm {
                        Firmware::UefiSecureBootTpm
                    } else {
                        Firmware::Uefi
                    }
                }
            };
            if config.firmware == Firmware::Bios {
                return Err(ControllerError::invalid(
                    "Windows 11 needs UEFI firmware (uefi or uefi-secure-boot-tpm)",
                ));
            }
            let mut label = format!("Windows ISO {} (edition {edition:?})", iso.display());
            if config.firmware != Firmware::UefiSecureBootTpm {
                label.push_str(
                    "; no TPM and no Secure Boot, Setup checks bypassed: an unsupported \
                     Windows 11 configuration",
                );
            }
            (BuildSource::WindowsIso { iso, edition }, label)
        } else if let Some(iso_path) = &req.iso {
            // A Linux live ISO (spec 2026-12-21).
            if req.image.is_some() {
                return Err(ControllerError::invalid(
                    "a Linux template comes from an ISO (iso) or a cloud image (image), not both",
                ));
            }
            if req.offline || req.edition.is_some() {
                return Err(ControllerError::invalid(
                    "offline and edition do not apply to an ISO template, which is booted as \
                     it is",
                ));
            }
            let iso = source_file(&Some(iso_path.clone()), "an ISO (iso)")?;
            match crate::media::is_disc_image(&iso) {
                Ok(true) => {}
                Ok(false) => {
                    return Err(ControllerError::invalid(format!(
                        "{} is not an ISO image",
                        iso.display()
                    )));
                }
                Err(e) => {
                    return Err(ControllerError::Failed(format!("{}: {e}", iso.display())));
                }
            }
            if let Some(f) = req.firmware {
                config.firmware = f;
            }
            config.boot = BootDevice::Cdrom;
            // Watched on its screen: boot menu, stillness, screenshots and
            // the console.
            config.display = avm_domain::Display::Vga;
            // The real path and checksum follow once the id is known and the
            // ISO is copied; these make the definition complete meanwhile.
            config.cdroms = vec![iso.clone()];
            let kernel_edit = match (&req.login_user, &req.login_password) {
                (None, None) => None,
                (Some(_), None) => {
                    return Err(ControllerError::invalid(
                        "login_user needs login_password (the live system's password)",
                    ));
                }
                (None, Some(_)) => {
                    return Err(ControllerError::invalid("login_password needs login_user"));
                }
                (Some(_), Some(password)) => {
                    if req.ready_text.is_some() {
                        return Err(ControllerError::invalid(
                            "ready_text and a login exclude each other: a VM with a login \
                             is ready at its login prompt",
                        ));
                    }
                    if password.is_empty()
                        || password.len() > 256
                        || password.chars().any(char::is_control)
                    {
                        return Err(ControllerError::invalid(
                            "login_password must be 1 to 256 characters without control \
                             characters",
                        ));
                    }
                    // How A-VM puts the getty on the kernel line, from the
                    // ISO's own boot loader; the copy is the same file.
                    let edit =
                        crate::bootloader::kernel_edit(&iso, config.firmware).map_err(|why| {
                            ControllerError::invalid(format!(
                                "a login needs an ISO whose kernel line A-VM can edit: {why}"
                            ))
                        })?;
                    Some(edit)
                }
            };
            config.live_iso = Some(LiveIso {
                template_id: String::new(),
                iso_sha256: "0".repeat(64),
                boot_menu_enter: req.boot_menu_enter.unwrap_or(true),
                ready_text: req.ready_text.clone(),
                login_user: req.login_user.clone(),
                kernel_edit,
            });
            let label = format!("live ISO {}", iso.display());
            (BuildSource::LiveIso { iso }, label)
        } else {
            if req.edition.is_some() {
                return Err(ControllerError::invalid(
                    "a Linux template is built from a cloud image (image) or an ISO (iso); \
                     edition is for Windows",
                ));
            }
            if let Some(f) = req.firmware {
                config.firmware = f;
            }
            let image = source_file(&req.image, "a cloud image (image)")?;
            let mut label = format!("cloud image {}", image.display());
            if req.offline {
                label.push_str(", built without network access");
            }
            (
                BuildSource::CloudImage {
                    image,
                    offline: req.offline,
                },
                label,
            )
        };
        if config.live_iso.is_none() && (req.boot_menu_enter.is_some() || req.ready_text.is_some())
        {
            return Err(ControllerError::invalid(
                "boot_menu_enter and ready_text apply to Linux ISO templates only",
            ));
        }
        if config.live_iso.is_none() && (req.login_user.is_some() || req.login_password.is_some()) {
            return Err(ControllerError::invalid(
                "login_user and login_password apply to Linux ISO templates only",
            ));
        }
        refuse_invalid(&config)?;
        let host = self.backend.host().map_err(ControllerError::Failed)?;
        let host_check = config.check_host(&host);
        if !host_check.is_ok() {
            return Err(ControllerError::Invalid {
                message: format!("template {:?} cannot be built on this host", req.name),
                issues: host_check.errors,
            });
        }
        let profile = if windows {
            GuestProfile::Windows
        } else {
            GuestProfile::Linux
        };
        let user = req
            .user
            .clone()
            .unwrap_or_else(|| DEFAULT_GUEST_USER.to_owned());
        // Windows Setup takes the account name into the answer file, which
        // allows letters and digits only.
        let valid_user = profile.is_valid_user(&user)
            && (!windows || (user.len() <= 20 && user.chars().all(|c| c.is_ascii_alphanumeric())));
        if !valid_user {
            return Err(ControllerError::invalid(format!(
                "{user:?} is not a valid {} user name{}",
                if windows { "Windows" } else { "Linux" },
                if windows {
                    " (letters and digits, at most 20)"
                } else {
                    ""
                }
            )));
        }
        let default_timeout = if windows {
            DEFAULT_WINDOWS_BUILD_TIMEOUT_SECS
        } else if config.live_iso.is_some() {
            DEFAULT_LIVE_ISO_PROBE_SECS
        } else {
            DEFAULT_BUILD_TIMEOUT_SECS
        };
        let timeout = req.build_timeout_secs.unwrap_or(default_timeout);
        if !(60..=MAX_BUILD_TIMEOUT_SECS).contains(&timeout) {
            return Err(ControllerError::invalid(format!(
                "build_timeout_secs must be between 60 and {MAX_BUILD_TIMEOUT_SECS}"
            )));
        }
        check_name(store, &req.name)?;
        let id = store.new_id()?;
        let dir = self
            .layout
            .template_dir(&id)
            .map_err(|e| ControllerError::Internal(e.to_string()))?;
        let disk_path = if let Some(live) = config.live_iso.as_mut() {
            live.template_id = id.clone();
            let copy = dir.join(LIVE_ISO);
            config.cdroms = vec![copy.clone()];
            copy
        } else {
            dir.join(BASE_DISK)
        };
        Ok((
            NewTemplate {
                id,
                name: req.name.clone(),
                guest_os: req.guest_os,
                disk_path,
                config: config.clone(),
                guest_user: user.clone(),
                source: label,
                parent_id: None,
                setup_sha256: None,
            },
            (config, user, Duration::from_secs(timeout.into()), source),
        ))
    }

    /// [`Controller::delete_template`], ending the template's build first if
    /// it still runs. The build's machine is gone when this returns.
    pub fn stop_and_delete_template(
        &self,
        client: &Caller,
        reference: &str,
    ) -> Result<TemplateDeleted> {
        let Ok(id) = Self::find_template(&self.store(), reference).map(|t| t.id) else {
            // Refuses it, and audits that.
            return self.delete_template(client, reference);
        };
        // The build thread needs the store to finish: it is not held here.
        let thread = self.live.template_jobs().get_mut(&id).and_then(|job| {
            job.cancel.store(true, Ordering::SeqCst);
            job.thread.take()
        });
        if let Some(thread) = thread {
            let _ = thread.join();
        }
        // Another caller may be the one that joins the thread.
        while self
            .store()
            .template(&id)?
            .is_some_and(|t| t.state == TemplateState::Building)
        {
            std::thread::sleep(Duration::from_millis(100));
        }
        self.delete_template(client, &id)
    }

    /// Deletes a template that no VM and no other template uses, and its
    /// directory.
    pub fn delete_template(&self, client: &Caller, reference: &str) -> Result<TemplateDeleted> {
        let mut store = self.store();
        let found = Self::find_template(&store, reference);
        let target = found.as_ref().ok().and_then(|t| template_target(&t.id));
        self.audited(&mut store, client, "template.delete", target, |store| {
            let t = found?;
            if t.state == TemplateState::Building {
                return Err(ControllerError::InvalidState(format!(
                    "template {:?} is still being built",
                    t.name
                )));
            }
            let view = self.template_view(store, t.clone())?;
            if !view.vms.is_empty() {
                return Err(ControllerError::Conflict(format!(
                    "template {:?} is used by the VM(s) {}; delete them first",
                    t.name,
                    crate::quoted(&view.vms)
                )));
            }
            if !view.children.is_empty() {
                return Err(ControllerError::Conflict(format!(
                    "the template(s) {} are made from template {:?} and need its disk; delete \
                     them first",
                    crate::quoted(&view.children),
                    t.name
                )));
            }
            store.delete_template(&t.id)?;
            self.live.template_jobs().remove(&t.id);
            let mut leftover = Vec::new();
            if let Ok(dir) = self.layout.template_dir(&t.id)
                && remove_template_dir(&dir).is_err()
            {
                leftover.push(dir);
            }
            let detail = format!("name {:?}", t.name);
            Ok((
                TemplateDeleted {
                    id: t.id,
                    name: t.name,
                    leftover_files: leftover,
                },
                None,
                Some(detail),
            ))
        })
    }

    /// Creates a VM whose system disk is an overlay on a ready template,
    /// with its own guest credentials.
    pub fn create_vm_from_template(
        &self,
        client: &Caller,
        req: &CreateVmFromTemplate,
    ) -> Result<VmDetail> {
        let mut store = self.store();
        let created = self.audited(&mut store, client, "vm.create", None, |store| {
            let created = self.insert_from_template(store, req, None)?;
            Self::note_maker(store, client, &created.0.id);
            Ok(created)
        })?;
        drop(store);
        // As `vm.show` has it, with the guest view (template, account,
        // readiness check), which the plain detail lacks.
        self.show_vm(&created.id)
    }

    /// Creates a VM that boots an ISO template's copy of its ISO, with an
    /// empty disk of its own ([`LIVE_ISO_DISK_BYTES`] unless the request
    /// says) and no guest integration.
    fn insert_from_live_iso(
        &self,
        store: &mut Store,
        req: &CreateVmFromTemplate,
        run_id: Option<&str>,
        t: &TemplateRecord,
    ) -> Result<(VmDetail, Option<String>, Option<String>)> {
        let size = req.disk_size_bytes.unwrap_or(LIVE_ISO_DISK_BYTES);
        check_disk_size(size)?;
        let mut config = t.config.clone();
        config.name = req.name.clone();
        if let Some(v) = req.vcpus {
            config.vcpus = v;
        }
        if let Some(m) = req.memory_mib {
            config.memory_mib = m;
        }
        if let Some(d) = req.display {
            config.display = d;
        }
        config.system_disk = None;
        config.guest = None;
        refuse_invalid(&config)?;
        let vm = match run_id {
            None => store.insert_vm(&config)?,
            Some(run) => store.insert_run_vm(&config, run)?,
        };
        let disk_id = store.new_id()?;
        let disk_path = match self.layout.disk_path(&disk_id) {
            Ok(p) => p,
            Err(e) => {
                let _ = store.delete_vm(&vm.id);
                return Err(ControllerError::Internal(e.to_string()));
            }
        };
        let mut final_config = config.clone();
        final_config.system_disk = Some(DiskConfig {
            path: disk_path.clone(),
            bus: VmConfig::default_disk_bus(config.guest_os),
        });
        if let Err(e) = self.images.create(&disk_path, size) {
            let _ = store.delete_vm(&vm.id);
            return Err(ControllerError::Failed(e));
        }
        let disk = NewDisk {
            id: disk_id.clone(),
            path: disk_path.clone(),
            size_bytes: size,
        };
        if let Err(e) = store.insert_disk(&disk, Some((&vm.id, &final_config))) {
            let _ = store.delete_vm(&vm.id);
            let _ = remove_file(&disk_path);
            return Err(e.into());
        }
        let vm = store
            .vm(&vm.id)?
            .ok_or_else(|| ControllerError::Internal("created VM vanished".into()))?;
        let mut detail = format!(
            "{} vCPU, {} MiB, live ISO from template {:?} ({}), empty disk {disk_id} ({})",
            final_config.vcpus,
            final_config.memory_mib,
            t.name,
            &t.id[..8],
            format_size(size)
        );
        if let Some(run) = run_id {
            detail.push_str(&format!(", for test run {run}"));
        }
        let target = vm_target(&vm.id);
        Ok((Self::detail(store, vm)?, target, Some(detail)))
    }

    /// Creates a VM from a template: an overlay on its disk, fresh guest
    /// credentials and, for Linux, a cloud-init seed. With `run_id` the VM
    /// is the disposable VM of that test run (ADR-0024). Returns the VM,
    /// its audit target and the audit detail.
    pub(crate) fn insert_from_template(
        &self,
        store: &mut Store,
        req: &CreateVmFromTemplate,
        for_run: Option<&crate::runs::ForRun<'_>>,
    ) -> Result<(VmDetail, Option<String>, Option<String>)> {
        let run_id = for_run.map(|r| r.id);
        {
            let t = Self::find_template(store, &req.template)?;
            if t.state != TemplateState::Ready {
                return Err(ControllerError::InvalidState(format!(
                    "template {:?} is {}, not ready",
                    t.name,
                    t.state.as_str()
                )));
            }
            if t.config.live_iso.is_some() {
                return self.insert_from_live_iso(store, req, run_id, &t);
            }
            let (Some(base_sha512), Some(base_size)) = (t.disk_sha512.clone(), t.size_bytes) else {
                return Err(ControllerError::Internal(format!(
                    "template {} is ready without a digest",
                    t.id
                )));
            };
            let size = req.disk_size_bytes.unwrap_or(base_size);
            check_disk_size(size)?;
            if size < base_size {
                return Err(ControllerError::invalid(format!(
                    "the template's disk has {}; a VM's disk can only be as large or larger",
                    format_size(base_size)
                )));
            }
            let profile = GuestProfile::for_os(t.guest_os).ok_or_else(|| {
                ControllerError::Internal(format!("template {} has no guest profile", t.id))
            })?;
            let mut config = t.config.clone();
            config.name = req.name.clone();
            if let Some(v) = req.vcpus {
                config.vcpus = v;
            }
            if let Some(m) = req.memory_mib {
                config.memory_mib = m;
            }
            if let Some(d) = req.display {
                config.display = d;
            }
            config.system_disk = None;
            config.guest = None;
            refuse_invalid(&config)?;

            // The VM row first: it reserves the name and gives the id the
            // files are named after.
            let vm = match run_id {
                None => store.insert_vm(&config)?,
                Some(run) => store.insert_run_vm(&config, run)?,
            };
            let undo = |store: &mut Store, files: &[&Path], dir: Option<&Path>| {
                for f in files {
                    let _ = remove_file(f);
                }
                if let Some(d) = dir {
                    let _ = std::fs::remove_dir_all(d);
                }
                let _ = store.delete_vm(&vm.id);
            };
            let vm_dir = match self.layout.vm_dir(&vm.id) {
                Ok(d) => d,
                Err(e) => {
                    undo(store, &[], None);
                    return Err(ControllerError::Internal(e.to_string()));
                }
            };
            let network = for_run.and_then(|r| r.network.clone());
            let prepared = self.prepare_guest(&vm.id, &vm_dir, &config, profile, &t, network);
            let (guest, access) = match prepared {
                Ok(p) => p,
                Err(e) => {
                    undo(store, &[], Some(&vm_dir));
                    return Err(e);
                }
            };
            let disk_id = store.new_id()?;
            let disk_path = self
                .layout
                .disk_path(&disk_id)
                .map_err(|e| ControllerError::Internal(e.to_string()))?;
            let mut final_config = config.clone();
            final_config.system_disk = Some(DiskConfig {
                path: disk_path.clone(),
                bus: VmConfig::default_disk_bus(config.guest_os),
            });
            final_config.guest = Some(guest);
            if let Err(e) = refuse_invalid(&final_config) {
                undo(store, &[], Some(&vm_dir));
                return Err(e);
            }
            if let Err(e) = self.images.create_overlay(&t.disk_path, &disk_path, size) {
                undo(store, &[], Some(&vm_dir));
                return Err(ControllerError::Failed(e));
            }
            let disk = NewDisk {
                id: disk_id.clone(),
                path: disk_path.clone(),
                size_bytes: size,
            };
            let base = OverlayBase {
                path: t.disk_path.clone(),
                sha512: base_sha512,
                template_id: Some(t.id.clone()),
            };
            if let Err(e) = store
                .insert_overlay_disk(&disk, &base, Some((&vm.id, &final_config)))
                .map_err(ControllerError::from)
                .and_then(|_| store.set_guest_access(&vm.id, &access).map_err(Into::into))
            {
                let _ = store.delete_vm_with_disks(&vm.id, avm_storage::DiskDisposal::Delete);
                undo(store, &[&disk_path], Some(&vm_dir));
                return Err(e);
            }
            let vm = store
                .vm(&vm.id)?
                .ok_or_else(|| ControllerError::Internal("created VM vanished".into()))?;
            let mut detail = format!(
                "{} vCPU, {} MiB, from template {:?} ({}), overlay disk {disk_id} ({})",
                final_config.vcpus,
                final_config.memory_mib,
                t.name,
                &t.id[..8],
                format_size(size)
            );
            if let Some(run) = run_id {
                detail.push_str(&format!(", for test run {run}"));
            }
            let target = vm_target(&vm.id);
            Ok((Self::detail(store, vm)?, target, Some(detail)))
        }
    }

    /// Generates the VM's guest credentials and, for Linux, its cloud-init
    /// seed. Returns the guest configuration and the access to record.
    fn prepare_guest(
        &self,
        vm_id: &str,
        vm_dir: &Path,
        config: &VmConfig,
        profile: GuestProfile,
        template: &TemplateRecord,
        test_network: Option<avm_guest::testnet::TestNetwork>,
    ) -> Result<(GuestConfig, GuestAccess)> {
        create_private_dir(vm_dir).map_err(|e| ControllerError::Internal(e.to_string()))?;
        let key_path = self
            .layout
            .guest_key_path(vm_id)
            .map_err(|e| ControllerError::Internal(e.to_string()))?;
        let short = &vm_id[..8];
        match profile {
            GuestProfile::Linux => {
                let client = self
                    .keygen
                    .generate(&key_path, &format!("avm-{short}"))
                    .map_err(|e| {
                        ControllerError::Failed(format!("generating the client key: {e}"))
                    })?;
                // The guest's host key is generated here, handed to cloud-init
                // and pinned, so the first connection already verifies it.
                let host_path = vm_dir.join("host_key");
                let host = self
                    .keygen
                    .generate(&host_path, &format!("avm-host-{short}"));
                let mut host_pub = host_path.as_os_str().to_owned();
                host_pub.push(".pub");
                let _ = remove_file(&host_path);
                let _ = remove_file(Path::new(&host_pub));
                let host = host.map_err(|e| {
                    ControllerError::Failed(format!("generating the host key: {e}"))
                })?;
                let seed_dir = vm_dir.join("seed");
                create_private_dir(&seed_dir)
                    .map_err(|e| ControllerError::Internal(e.to_string()))?;
                let seed = NoCloudSeed {
                    instance_id: format!("avm-{vm_id}"),
                    hostname: hostname_for(&config.name),
                    ready_marker: format!("avm-ready-{short}"),
                    ssh: Some(SshProvisioning {
                        user: template.guest_user.clone(),
                        authorized_key: client.public_key.clone(),
                        host_private_key: host.private_key,
                        host_public_key: host.public_key.clone(),
                    }),
                    agent: None,
                    start_services: Vec::new(),
                    seal: None,
                    test_network,
                };
                write_seed_files(&seed, &seed_dir)
                    .map_err(|e| ControllerError::Failed(e.to_string()))?;
                Ok((
                    GuestConfig {
                        profile,
                        user: template.guest_user.clone(),
                        seed_dir: Some(seed_dir),
                        // Built without the agent (ADR-0020): readiness
                        // over SSH alone.
                        agentless: template.guest_agent == Some(GuestAgentSource::None),
                    },
                    GuestAccess {
                        key_path,
                        host_public_key: host.public_key,
                    },
                ))
            }
            GuestProfile::Windows => {
                let host_public_key = template.host_public_key.clone().ok_or_else(|| {
                    ControllerError::Internal(format!(
                        "Windows template {} has no host key",
                        template.id
                    ))
                })?;
                // Windows has no cloud-init that could install a per-VM key,
                // so the VM gets a copy of the key the template's account
                // authorizes (ADR-0020). The VM directory is user-only.
                let template_key = self
                    .layout
                    .template_dir(&template.id)
                    .map_err(|e| ControllerError::Internal(e.to_string()))?
                    .join(TEMPLATE_KEY);
                std::fs::copy(&template_key, &key_path).map_err(|e| {
                    ControllerError::Failed(format!(
                        "copying the template's client key {}: {e}",
                        template_key.display()
                    ))
                })?;
                Ok((
                    GuestConfig {
                        profile,
                        user: template.guest_user.clone(),
                        seed_dir: None,
                        agentless: false,
                    },
                    GuestAccess {
                        key_path,
                        host_public_key,
                    },
                ))
            }
        }
    }

    /// Crash recovery for templates: builds left `building` by an ended
    /// controller become `failed` (called from [`Controller::open`]).
    pub(crate) fn recover_templates(store: &mut Store) -> Result<Vec<String>> {
        let failed = store.mark_building_templates_failed()?;
        for id in &failed {
            store.append_audit(&AuditEvent {
                client: ClientKind::Avmd,
                client_detail: None,
                action: "template.mark_failed".into(),
                target: template_target(id),
                ok: true,
                detail: Some("building when the previous controller ended".into()),
            })?;
        }
        Ok(failed)
    }

    /// Removes what a failed build must not leave behind, as the build does
    /// itself unless `avmd` was killed: its disk or ISO, and the keys and
    /// seed that let A-VM into its guest. Those can be a VM's own
    /// ([`crate::layers`]). The logs stay. Returns whether all of it is gone.
    pub(crate) fn tidy_failed_builds(&self) -> bool {
        let templates = self.store().list_templates().unwrap_or_default();
        let mut tidy = true;
        for t in templates
            .iter()
            .filter(|t| t.state == TemplateState::Failed)
        {
            let Ok(dir) = self.layout.template_dir(&t.id) else {
                continue;
            };
            for file in [
                BASE_DISK,
                LIVE_ISO,
                TEMPLATE_KEY,
                "build_key",
                "build_key.pub",
            ] {
                let path = dir.join(file);
                make_deletable(&path);
                tidy &= remove_file(&path).is_ok();
            }
            let seed = dir.join("build-seed");
            tidy &= !seed.exists() || std::fs::remove_dir_all(&seed).is_ok();
        }
        tidy
    }

    /// Stops running template builds and waits for their threads.
    pub(crate) fn stop_template_builds(&self) {
        let threads: Vec<JoinHandle<()>> = self
            .live
            .template_jobs()
            .values_mut()
            .filter_map(|job| {
                job.cancel.store(true, Ordering::SeqCst);
                job.thread.take()
            })
            .collect();
        for thread in threads {
            let _ = thread.join();
        }
    }

    /// Waits until no template build runs (tests and orderly shutdown).
    pub fn wait_for_template_builds(&self) {
        let threads: Vec<JoinHandle<()>> = self
            .live
            .template_jobs()
            .values_mut()
            .filter_map(|job| job.thread.take())
            .collect();
        for thread in threads {
            let _ = thread.join();
        }
    }

    /// Number of template builds that have not finished. `avmd` does not
    /// exit on idle while this is above zero.
    pub fn active_builds(&self) -> usize {
        self.live
            .template_jobs()
            .values()
            .filter(|j| j.thread.as_ref().is_some_and(|t| !t.is_finished()))
            .count()
    }

    /// Whether `id` looks like a template id; used by `avmd` to route
    /// references.
    pub fn is_template_id(id: &str) -> bool {
        is_valid_id(id)
    }
}

#[cfg(test)]
mod boot_tests {
    use super::*;

    // From a laptop build under WHPX (2026-12-16) that missed the prompt.
    const MISSED: &str = "BdsDxe: loading Boot0001 \"UEFI QEMU DVD-ROM QM00003 \" from PciRoot(0x0)\r\n\
        BdsDxe: starting Boot0001 \"UEFI QEMU DVD-ROM QM00003 \" from PciRoot(0x0)\r\n\
        BdsDxe: failed to start Boot0001 \"UEFI QEMU DVD-ROM QM00003 \" from PciRoot(0x0): Time out\r\n\
        BdsDxe: loading Boot0003 \"EFI Internal Shell\" from Fv(7CB8BDC9)\r\n\
        BdsDxe: starting Boot0003 \"EFI Internal Shell\" from Fv(7CB8BDC9)\r\n\
        Shell> ";

    #[test]
    fn serial_tells_dvd_start_and_firmware_shell() {
        assert!(dvd_boot_started(MISSED));
        assert!(in_firmware_shell(MISSED));
        let booting = MISSED.lines().take(2).collect::<Vec<_>>().join("\n");
        assert!(dvd_boot_started(&booting));
        assert!(!in_firmware_shell(&booting));
        // Loading alone is not starting.
        assert!(!dvd_boot_started(MISSED.lines().next().unwrap()));
        assert!(!in_firmware_shell(""));
    }
}
