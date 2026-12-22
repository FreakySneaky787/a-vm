// SPDX-License-Identifier: Apache-2.0

//! Persistent VM configuration (Phase 1, slice 3).
//!
//! [`VmConfig`] describes a normal VM independently of the virtualization
//! backend. It is versioned and validated in two stages:
//!
//! 1. [`VmConfig::validate`] checks the configuration on its own (names,
//!    limits, device combinations, guest-OS requirements).
//! 2. [`VmConfig::check_host`] checks it against what a host can provide
//!    ([`HostSupport`]), e.g. that a Secure Boot + TPM 2.0 VM is refused on a
//!    Windows host with WHPX (ADR-0010).
//!
//! Both return every finding at once, split into errors (the VM must not
//! start) and warnings (the VM starts, but the user should know).
//!
//! Schema v2 (Phase 2, slice 1; ADR-0019) adds the optional [`GuestConfig`]:
//! how A-VM reaches into the guest. Version 1 documents are still read and
//! come back as version 2 without guest integration.

use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::accel::Accelerator;
use crate::host::HostOs;

/// The configuration schema version written by this build.
pub const VM_CONFIG_VERSION: u32 = 2;
/// The oldest configuration schema version this build still reads.
pub const OLDEST_VM_CONFIG_VERSION: u32 = 1;

/// Upper bound for vCPUs per VM (q35 without x2APIC).
pub const MAX_VCPUS: u32 = 255;
/// Smallest useful guest memory.
pub const MIN_MEMORY_MIB: u32 = 64;
/// Upper bound for guest memory (4 TiB).
pub const MAX_MEMORY_MIB: u32 = 4 * 1024 * 1024;
/// Longest VM name.
pub const MAX_NAME_LEN: usize = 63;
/// Longest guest user name. Windows allows 20 characters; Linux 32.
pub const MAX_LINUX_USER_LEN: usize = 32;
pub const MAX_WINDOWS_USER_LEN: usize = 20;
/// SATA ports of the q35 AHCI controller, shared by CD-ROMs and a SATA disk.
pub const SATA_PORTS: usize = 6;

/// Label for Windows 11 guests that run without TPM 2.0 and Secure Boot
/// (ADR-0010). Reports and UIs must show it verbatim.
pub const WIN11_UNSUPPORTED_LABEL: &str =
    "Windows 11 without TPM / Secure Boot (unsupported configuration)";

/// A VM definition as stored by the controller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VmConfig {
    /// Schema version; see [`VM_CONFIG_VERSION`].
    pub version: u32,
    /// Unique per user. `[A-Za-z0-9_-]`, starting with a letter or digit.
    pub name: String,
    pub guest_os: GuestOs,
    pub vcpus: u32,
    pub memory_mib: u32,
    pub firmware: Firmware,
    /// The writable system disk (qcow2). A VM may have none, e.g. a live ISO.
    #[serde(default)]
    pub system_disk: Option<DiskConfig>,
    /// Read-only ISO images, attached as CD-ROMs in this order.
    #[serde(default)]
    pub cdroms: Vec<PathBuf>,
    #[serde(default)]
    pub boot: BootDevice,
    pub network: Network,
    pub display: Display,
    /// Hyper-V enlightenments; useful for Windows guests only.
    #[serde(default)]
    pub hyperv_enlightenments: bool,
    /// Guest integration (schema v2, ADR-0019). `None`: a normal VM that A-VM
    /// does not reach into.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guest: Option<GuestConfig>,
    /// A VM that boots the live ISO of an ISO template. `None` for every
    /// other VM.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_iso: Option<LiveIso>,
}

/// The longest ready text of a live ISO, in characters.
pub const MAX_READY_TEXT_CHARS: usize = 200;

/// A VM that boots a live ISO from an ISO template: A-VM presses Enter at
/// its boot menu and decides readiness from the serial line and the
/// screen, since such a guest has no SSH access.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveIso {
    pub template_id: String,
    /// SHA-256 of the ISO, lowercase hex, for reports.
    pub iso_sha256: String,
    /// Press Enter once the boot menu stands still.
    pub boot_menu_enter: bool,
    /// Ready once this text appears on the first serial port.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready_text: Option<String>,
    /// The ISO's account for the serial console login (slice 2). Its
    /// password is kept by the store, never in the configuration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login_user: Option<String>,
    /// How the boot menu's kernel line is edited to start a login on the
    /// second serial port. Set with `login_user`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kernel_edit: Option<KernelEdit>,
}

/// The boot loader whose kernel line A-VM edits, read from the ISO when
/// its template is made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "loader", rename_all = "snake_case")]
pub enum KernelEdit {
    /// GRUB: the 0-based line of the `linux` command in GRUB's editor for
    /// the default entry (its `setparams` line is line 0).
    Grub { line: u32 },
    /// isolinux/syslinux: the default entry's command line.
    Isolinux,
}

/// The longest login name of a live ISO's account.
pub const MAX_LOGIN_USER_CHARS: usize = 32;

/// How A-VM reaches into a guest: the guest family's conventions and the
/// account the SSH channel logs in as (ADR-0019). The credentials themselves
/// (client key, pinned host key) are not part of the configuration; the
/// controller keeps them per VM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuestConfig {
    pub profile: GuestProfile,
    /// Account in the guest. Never a host account.
    pub user: String,
    /// A cloud-init NoCloud directory (`meta-data`, `user-data`) presented
    /// to the guest read-only as a `cidata` volume. Linux guests from a
    /// template or a cloud image use it for their first-boot setup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed_dir: Option<PathBuf>,
    /// A Linux guest without the QEMU Guest Agent: its template was built
    /// without network access and without the pinned package (ADR-0020), so
    /// readiness is checked over SSH alone. Windows guests never run the
    /// agent, whatever this says.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub agentless: bool,
}

impl GuestConfig {
    /// Whether runs of this guest get a QEMU Guest Agent channel and
    /// readiness waits for the agent (ADR-0019).
    pub fn uses_agent(&self) -> bool {
        self.profile == GuestProfile::Linux && !self.agentless
    }
}

/// How a template's guest got the QEMU Guest Agent (ADR-0020).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuestAgentSource {
    /// The pinned package from the guest tools directory, installed
    /// offline from the build's seed volume.
    Pinned,
    /// The guest's package manager, from its distribution's mirrors.
    PackageManager,
    /// No agent: Windows templates, and Linux templates built without
    /// network access and without the pinned package.
    None,
}

impl GuestAgentSource {
    pub fn as_str(self) -> &'static str {
        match self {
            GuestAgentSource::Pinned => "pinned",
            GuestAgentSource::PackageManager => "package_manager",
            GuestAgentSource::None => "none",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        [
            GuestAgentSource::Pinned,
            GuestAgentSource::PackageManager,
            GuestAgentSource::None,
        ]
        .into_iter()
        .find(|a| a.as_str() == s)
    }
}

/// Conventions of a guest family for guest integration: shell, paths,
/// readiness method (ADR-0019).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuestProfile {
    /// POSIX shell over SSH; readiness through the QEMU Guest Agent.
    Linux,
    /// PowerShell over Windows OpenSSH Server; readiness through SSH.
    Windows,
}

impl GuestProfile {
    pub fn as_str(self) -> &'static str {
        match self {
            GuestProfile::Linux => "linux",
            GuestProfile::Windows => "windows",
        }
    }

    /// The profile that fits a guest OS; `None` for [`GuestOs::Other`].
    pub fn for_os(os: GuestOs) -> Option<Self> {
        match os {
            GuestOs::Linux => Some(GuestProfile::Linux),
            GuestOs::Windows10 | GuestOs::Windows11 => Some(GuestProfile::Windows),
            GuestOs::Other => None,
        }
    }

    /// Whether `user` is an acceptable account name for this profile. The
    /// rules are stricter than the guest OS requires: the name ends up in
    /// command lines (`user@host`) and must never look like an option.
    pub fn is_valid_user(self, user: &str) -> bool {
        let mut chars = user.chars();
        let Some(first) = chars.next() else {
            return false;
        };
        match self {
            GuestProfile::Linux => {
                user.len() <= MAX_LINUX_USER_LEN
                    && (first.is_ascii_lowercase() || first == '_')
                    && chars.all(|c| {
                        c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-'
                    })
            }
            GuestProfile::Windows => {
                user.len() <= MAX_WINDOWS_USER_LEN
                    && (first.is_ascii_alphanumeric() || first == '_')
                    && !user.ends_with('.')
                    && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
            }
        }
    }
}

/// The guest operating system family, used for defaults and requirements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuestOs {
    Linux,
    Windows10,
    Windows11,
    Other,
}

impl GuestOs {
    pub const ALL: [GuestOs; 4] = [
        GuestOs::Linux,
        GuestOs::Windows10,
        GuestOs::Windows11,
        GuestOs::Other,
    ];

    pub fn is_windows(self) -> bool {
        matches!(self, GuestOs::Windows10 | GuestOs::Windows11)
    }

    /// The name used in configurations and the database.
    pub fn as_str(self) -> &'static str {
        match self {
            GuestOs::Linux => "linux",
            GuestOs::Windows10 => "windows10",
            GuestOs::Windows11 => "windows11",
            GuestOs::Other => "other",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        GuestOs::ALL.into_iter().find(|os| os.as_str() == s)
    }
}

/// Firmware and platform security of a VM.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Firmware {
    /// Legacy BIOS (SeaBIOS).
    Bios,
    /// UEFI (OVMF) without Secure Boot and without a TPM.
    Uefi,
    /// UEFI with Secure Boot (enrolled keys, needs SMM) and an emulated
    /// TPM 2.0. What Windows 11 requires.
    UefiSecureBootTpm,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiskConfig {
    /// Absolute path of the qcow2 image.
    pub path: PathBuf,
    pub bus: DiskBus,
}

/// How the system disk is attached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiskBus {
    /// virtio-blk: fastest, needs guest drivers (present in Linux).
    Virtio,
    /// AHCI/SATA on the q35 chipset: supported by Windows Setup natively.
    Sata,
}

/// The emulated network card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NicModel {
    VirtioNet,
    /// Intel e1000e: supported by Windows natively.
    E1000e,
}

/// The first boot device.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BootDevice {
    #[default]
    Disk,
    /// The first CD-ROM, e.g. for an OS installation.
    Cdrom,
}

/// Guest networking. Bridged networking is not part of Phase 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum Network {
    /// No network card.
    None,
    /// User-mode NAT; the guest reaches the outside, nothing reaches the guest.
    Nat { nic: NicModel },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Display {
    /// Headless: serial console only.
    None,
    /// A standard VGA adapter, viewable through the console.
    Vga,
}

/// One validation finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConfigIssue {
    /// The configuration field the finding is about, e.g. `memory_mib`.
    pub field: &'static str,
    pub message: String,
}

impl fmt::Display for ConfigIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.field, self.message)
    }
}

/// Result of a validation stage.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Validation {
    /// The VM must not start while any error remains.
    pub errors: Vec<ConfigIssue>,
    /// The VM may start; the user should see these.
    pub warnings: Vec<ConfigIssue>,
}

impl Validation {
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty()
    }

    fn error(&mut self, field: &'static str, message: impl Into<String>) {
        self.errors.push(ConfigIssue {
            field,
            message: message.into(),
        });
    }

    fn warning(&mut self, field: &'static str, message: impl Into<String>) {
        self.warnings.push(ConfigIssue {
            field,
            message: message.into(),
        });
    }

    /// Appends the findings of another stage.
    pub fn merge(&mut self, other: Validation) {
        self.errors.extend(other.errors);
        self.warnings.extend(other.warnings);
    }
}

/// Why a stored configuration cannot be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigParseError {
    /// The document is not valid JSON for this schema.
    Invalid(String),
    /// Written by a schema version this build does not read.
    UnsupportedVersion(u32),
}

impl fmt::Display for ConfigParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigParseError::Invalid(e) => write!(f, "invalid VM configuration: {e}"),
            ConfigParseError::UnsupportedVersion(v) => write!(
                f,
                "unsupported VM configuration version {v} (this build reads versions \
                 {OLDEST_VM_CONFIG_VERSION} to {VM_CONFIG_VERSION})"
            ),
        }
    }
}

impl std::error::Error for ConfigParseError {}

/// What a host and its runtime can provide to a VM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostSupport {
    pub os: HostOs,
    pub accelerator: Accelerator,
    /// An emulated TPM 2.0 is available (swtpm plus a QEMU TPM backend).
    pub tpm: bool,
    /// The accelerator supports SMM, which Secure Boot firmware requires.
    pub smm: bool,
    /// Logical host CPUs, if known.
    pub logical_cpus: Option<u32>,
    /// Physical host memory in MiB, if known.
    pub memory_mib: Option<u64>,
}

impl HostSupport {
    /// Capabilities as established in Phase 0: QEMU for Windows has no TPM
    /// backend, and WHPX has no SMM (ADR-0010). Linux hosts have both,
    /// provided swtpm is installed (`tpm_installed`).
    pub fn from_platform(os: HostOs, accelerator: Accelerator, tpm_installed: bool) -> Self {
        HostSupport {
            os,
            accelerator,
            tpm: os != HostOs::Windows && tpm_installed,
            smm: accelerator != Accelerator::Whpx,
            logical_cpus: None,
            memory_mib: None,
        }
    }
}

fn is_valid_name(name: &str) -> bool {
    name.len() <= MAX_NAME_LEN
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

impl VmConfig {
    /// A configuration with sensible defaults for `guest_os`. Callers still
    /// have to set disks and media.
    pub fn with_defaults(name: &str, guest_os: GuestOs) -> Self {
        let windows = guest_os.is_windows();
        VmConfig {
            version: VM_CONFIG_VERSION,
            name: name.to_owned(),
            guest_os,
            vcpus: if windows { 4 } else { 2 },
            memory_mib: if windows { 8192 } else { 2048 },
            firmware: match guest_os {
                GuestOs::Windows11 => Firmware::UefiSecureBootTpm,
                GuestOs::Windows10 | GuestOs::Linux => Firmware::Uefi,
                GuestOs::Other => Firmware::Bios,
            },
            system_disk: None,
            cdroms: Vec::new(),
            boot: BootDevice::Disk,
            network: Network::Nat {
                nic: if windows {
                    NicModel::E1000e
                } else {
                    NicModel::VirtioNet
                },
            },
            display: if windows || guest_os == GuestOs::Other {
                Display::Vga
            } else {
                Display::None
            },
            hyperv_enlightenments: windows,
            guest: None,
            live_iso: None,
        }
    }

    /// The disk bus the defaults pick for `guest_os`.
    pub fn default_disk_bus(guest_os: GuestOs) -> DiskBus {
        if guest_os.is_windows() {
            DiskBus::Sata
        } else {
            DiskBus::Virtio
        }
    }

    /// Reads a stored configuration. Unknown fields and unknown schema
    /// versions are rejected. A version 1 document is upgraded: it comes
    /// back as version 2 without guest integration, which is all that
    /// changed.
    pub fn from_json(json: &str) -> Result<Self, ConfigParseError> {
        #[derive(Deserialize)]
        struct VersionOnly {
            version: u32,
        }
        let version = serde_json::from_str::<VersionOnly>(json)
            .map_err(|e| ConfigParseError::Invalid(e.to_string()))?
            .version;
        if !(OLDEST_VM_CONFIG_VERSION..=VM_CONFIG_VERSION).contains(&version) {
            return Err(ConfigParseError::UnsupportedVersion(version));
        }
        let mut config: VmConfig =
            serde_json::from_str(json).map_err(|e| ConfigParseError::Invalid(e.to_string()))?;
        if version == 1 {
            if config.guest.is_some() {
                return Err(ConfigParseError::Invalid(
                    "field `guest` needs configuration version 2".into(),
                ));
            }
            config.version = VM_CONFIG_VERSION;
        }
        Ok(config)
    }

    /// Serializes the configuration for storage.
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("VmConfig always serializes")
    }

    /// Checks the configuration on its own: [`VmConfig::validate_definition`]
    /// plus [`VmConfig::check_bootable`]. A VM must pass this to start.
    pub fn validate(&self) -> Validation {
        let mut v = self.validate_definition();
        v.merge(self.check_bootable());
        v
    }

    /// Checks everything except whether the VM can boot yet. A stored
    /// definition may be incomplete: no system disk or no ISO yet.
    pub fn validate_definition(&self) -> Validation {
        let mut v = Validation::default();

        if self.version != VM_CONFIG_VERSION {
            v.error(
                "version",
                format!("must be {VM_CONFIG_VERSION}, found {}", self.version),
            );
        }
        if !is_valid_name(&self.name) {
            v.error(
                "name",
                format!(
                    "{:?} is not a valid name: 1-{MAX_NAME_LEN} characters of A-Z, a-z, 0-9, \
                     '-' and '_', starting with a letter or digit",
                    self.name
                ),
            );
        }
        if !(1..=MAX_VCPUS).contains(&self.vcpus) {
            v.error("vcpus", format!("must be between 1 and {MAX_VCPUS}"));
        }
        if !(MIN_MEMORY_MIB..=MAX_MEMORY_MIB).contains(&self.memory_mib) {
            v.error(
                "memory_mib",
                format!("must be between {MIN_MEMORY_MIB} and {MAX_MEMORY_MIB} MiB"),
            );
        }

        if let Some(disk) = &self.system_disk
            && !disk.path.is_absolute()
        {
            v.error("system_disk", "path must be absolute");
        }
        if self.cdroms.iter().any(|p| !p.is_absolute()) {
            v.error("cdroms", "every path must be absolute");
        }
        let sata_disk = self
            .system_disk
            .as_ref()
            .is_some_and(|d| d.bus == DiskBus::Sata);
        if self.cdroms.len() + usize::from(sata_disk) > SATA_PORTS {
            v.error(
                "cdroms",
                format!(
                    "at most {SATA_PORTS} SATA devices (CD-ROMs plus a SATA system disk) are possible"
                ),
            );
        }

        if self.guest_os.is_windows() {
            if self.display == Display::None {
                v.error(
                    "display",
                    "Windows guests need a display adapter; Setup stalls without one",
                );
            }
            if self.system_disk.as_ref().map(|d| d.bus) == Some(DiskBus::Virtio) {
                v.warning(
                    "system_disk",
                    "Windows has no built-in virtio-blk driver; installation needs the virtio \
                     drivers, otherwise use the SATA bus",
                );
            }
            if self.network
                == (Network::Nat {
                    nic: NicModel::VirtioNet,
                })
            {
                v.warning(
                    "network",
                    "Windows has no built-in virtio-net driver; the guest is offline until the \
                     virtio drivers are installed",
                );
            }
        }

        if let Some(guest) = &self.guest {
            self.validate_guest(guest, &mut v);
        }
        if let Some(live) = &self.live_iso {
            self.validate_live_iso(live, &mut v);
        }

        if self.guest_os == GuestOs::Windows11 {
            match self.firmware {
                Firmware::Bios => v.error("firmware", "Windows 11 requires UEFI"),
                Firmware::Uefi => v.warning("firmware", WIN11_UNSUPPORTED_LABEL),
                Firmware::UefiSecureBootTpm => {}
            }
            if self.memory_mib < 4096 || self.vcpus < 2 {
                v.warning(
                    "memory_mib",
                    "Windows 11 requires at least 4096 MiB and 2 vCPUs; Setup refuses less \
                     unless its hardware checks are bypassed",
                );
            }
        }

        v
    }

    fn validate_live_iso(&self, live: &LiveIso, v: &mut Validation) {
        if self.guest.is_some() {
            v.error("live_iso", "a live ISO VM has no guest integration (guest)");
        }
        if self.cdroms.is_empty() {
            v.error("live_iso", "a live ISO VM needs its ISO as a CD-ROM");
        }
        if self.boot != BootDevice::Cdrom {
            v.error("live_iso", "a live ISO VM boots from its CD-ROM");
        }
        if self.display != Display::Vga {
            v.error(
                "live_iso",
                "a live ISO VM needs a screen (display: vga) for its boot menu, readiness and screenshots",
            );
        }
        if let Some(text) = &live.ready_text
            && (text.is_empty()
                || text.chars().count() > MAX_READY_TEXT_CHARS
                || text.chars().any(char::is_control))
        {
            v.error(
                "live_iso",
                format!(
                    "the ready text must be 1-{MAX_READY_TEXT_CHARS} characters without line \
                     breaks or other control characters"
                ),
            );
        }
        if live.login_user.is_some() != live.kernel_edit.is_some() {
            v.error(
                "live_iso",
                "a serial console login needs its kernel line edit, and the other way round",
            );
        }
        if let Some(user) = &live.login_user {
            let mut chars = user.chars();
            let valid = (1..=MAX_LOGIN_USER_CHARS).contains(&user.chars().count())
                && chars
                    .next()
                    .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
                && chars
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
            if !valid {
                v.error(
                    "live_iso",
                    format!(
                        "the login user must be 1-{MAX_LOGIN_USER_CHARS} characters of a-z, 0-9, \
                         '_' and '-', starting with a letter or '_'"
                    ),
                );
            }
            if live.ready_text.is_some() {
                v.error(
                    "live_iso",
                    "with a serial console login the VM is ready once the login works; \
                     leave out the ready text",
                );
            }
        }
        if live.iso_sha256.len() != 64
            || !live
                .iso_sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            v.error("live_iso", "iso_sha256 must be 64 lowercase hex digits");
        }
    }

    fn validate_guest(&self, guest: &GuestConfig, v: &mut Validation) {
        match GuestProfile::for_os(self.guest_os) {
            None => v.error(
                "guest",
                "guest integration needs a Linux or Windows guest, not `other`",
            ),
            Some(expected) if expected != guest.profile => v.error(
                "guest",
                format!(
                    "profile {} does not fit a {} guest; use {}",
                    guest.profile.as_str(),
                    self.guest_os.as_str(),
                    expected.as_str()
                ),
            ),
            Some(_) => {}
        }
        if !guest.profile.is_valid_user(&guest.user) {
            let rule = match guest.profile {
                GuestProfile::Linux => format!(
                    "1-{MAX_LINUX_USER_LEN} characters of a-z, 0-9, '_' and '-', starting with \
                     a-z or '_'"
                ),
                GuestProfile::Windows => format!(
                    "1-{MAX_WINDOWS_USER_LEN} characters of A-Z, a-z, 0-9, '_', '-' and '.', \
                     starting with a letter, digit or '_', not ending with '.'"
                ),
            };
            v.error(
                "guest",
                format!("{:?} is not a valid guest user: {rule}", guest.user),
            );
        }
        if guest.seed_dir.as_ref().is_some_and(|p| !p.is_absolute()) {
            v.error("guest", "seed_dir must be absolute");
        }
        if self.network == Network::None {
            v.error(
                "network",
                "guest integration uses SSH through the NAT network; a VM without a network \
                 card cannot be reached",
            );
        }
    }

    /// Whether the boot device exists: a system disk for disk boot, an ISO
    /// for CD-ROM boot.
    pub fn check_bootable(&self) -> Validation {
        let mut v = Validation::default();
        match self.boot {
            BootDevice::Disk if self.system_disk.is_none() => {
                v.error("boot", "boots from the disk, but the VM has no system disk");
            }
            BootDevice::Cdrom if self.cdroms.is_empty() => {
                v.error("boot", "boots from a CD-ROM, but no ISO is attached");
            }
            _ => {}
        }
        v
    }

    /// Checks the configuration against what `host` can provide.
    pub fn check_host(&self, host: &HostSupport) -> Validation {
        let mut v = Validation::default();

        if self.firmware == Firmware::UefiSecureBootTpm {
            if !host.smm {
                v.error(
                    "firmware",
                    format!(
                        "Secure Boot needs SMM, which the {} accelerator does not support; \
                         use `uefi` instead",
                        host.accelerator.as_str()
                    ),
                );
            }
            if !host.tpm {
                let why = if host.os == HostOs::Windows {
                    "QEMU for Windows has no TPM backend"
                } else {
                    "swtpm is not installed"
                };
                v.error(
                    "firmware",
                    format!("a TPM 2.0 is not available on this host: {why}"),
                );
            }
        }

        if let Some(host_mem) = host.memory_mib
            && u64::from(self.memory_mib) > host_mem
        {
            v.error(
                "memory_mib",
                format!(
                    "{} MiB exceeds the host's {host_mem} MiB of memory",
                    self.memory_mib
                ),
            );
        }
        if let Some(cpus) = host.logical_cpus
            && self.vcpus > cpus
        {
            v.warning(
                "vcpus",
                format!(
                    "{} vCPUs exceed the host's {cpus} logical CPUs; the guest will be slow",
                    self.vcpus
                ),
            );
        }
        if !host.accelerator.is_hardware() {
            let extra = if self.guest_os.is_windows() {
                "; Windows guests are impractically slow without it"
            } else {
                ""
            };
            v.warning(
                "accelerator",
                format!("no hardware acceleration, the guest runs under TCG emulation{extra}"),
            );
        }
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn linux() -> VmConfig {
        let mut c = VmConfig::with_defaults("debian-13", GuestOs::Linux);
        c.system_disk = Some(DiskConfig {
            path: abs("disk.qcow2"),
            bus: DiskBus::Virtio,
        });
        c
    }

    fn win11() -> VmConfig {
        let mut c = VmConfig::with_defaults("win11", GuestOs::Windows11);
        c.system_disk = Some(DiskConfig {
            path: abs("win11.qcow2"),
            bus: VmConfig::default_disk_bus(GuestOs::Windows11),
        });
        c
    }

    fn abs(name: &str) -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(format!(r"C:\vms\{name}"))
        } else {
            PathBuf::from(format!("/vms/{name}"))
        }
    }

    fn fields(issues: &[ConfigIssue]) -> Vec<&'static str> {
        issues.iter().map(|i| i.field).collect()
    }

    fn linux_host() -> HostSupport {
        HostSupport::from_platform(HostOs::Linux, Accelerator::Kvm, true)
    }

    fn windows_host() -> HostSupport {
        HostSupport::from_platform(HostOs::Windows, Accelerator::Whpx, true)
    }

    #[test]
    fn defaults_are_valid_for_every_guest_os() {
        for os in [
            GuestOs::Linux,
            GuestOs::Windows10,
            GuestOs::Windows11,
            GuestOs::Other,
        ] {
            let mut c = VmConfig::with_defaults("vm", os);
            c.system_disk = Some(DiskConfig {
                path: abs("d.qcow2"),
                bus: VmConfig::default_disk_bus(os),
            });
            let v = c.validate();
            assert!(v.is_ok(), "{os:?}: {:?}", v.errors);
            assert!(v.warnings.is_empty(), "{os:?}: {:?}", v.warnings);
            assert!(c.check_host(&linux_host()).is_ok(), "{os:?}");
        }
    }

    #[test]
    fn json_round_trip_and_format() {
        let c = win11();
        let json = c.to_json();
        assert_eq!(VmConfig::from_json(&json).unwrap(), c);
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["version"], 2);
        assert_eq!(value["guest_os"], "windows11");
        // Without guest integration the field is left out.
        assert!(value.get("guest").is_none());
        assert_eq!(value["firmware"], "uefi_secure_boot_tpm");
        assert_eq!(value["network"]["mode"], "nat");
        assert_eq!(value["network"]["nic"], "e1000e");
        assert_eq!(value["system_disk"]["bus"], "sata");
    }

    #[test]
    fn rejects_other_versions_and_unknown_fields() {
        let mut value: serde_json::Value = serde_json::from_str(&linux().to_json()).unwrap();
        for unsupported in [0, 3] {
            value["version"] = unsupported.into();
            assert_eq!(
                VmConfig::from_json(&value.to_string()),
                Err(ConfigParseError::UnsupportedVersion(unsupported))
            );
        }
        value["version"] = 2.into();
        value["shared_folder"] = "/home".into();
        assert!(matches!(
            VmConfig::from_json(&value.to_string()),
            Err(ConfigParseError::Invalid(_))
        ));
        assert!(matches!(
            VmConfig::from_json("{}"),
            Err(ConfigParseError::Invalid(_))
        ));
    }

    #[test]
    fn optional_fields_have_defaults() {
        let json = r#"{"version":1,"name":"live","guest_os":"linux","vcpus":1,
            "memory_mib":1024,"firmware":"bios","network":{"mode":"none"},
            "display":"vga","cdroms":["/isos/live.iso"],"boot":"cdrom"}"#;
        let c = VmConfig::from_json(json).unwrap();
        assert_eq!(c.system_disk, None);
        assert!(!c.hyperv_enlightenments);
        assert_eq!(c.network, Network::None);
        if cfg!(unix) {
            assert!(c.validate().is_ok(), "{:?}", c.validate().errors);
        }
    }

    #[test]
    fn validates_names() {
        for good in ["a", "debian-13", "Win_11", &"x".repeat(MAX_NAME_LEN)] {
            let mut c = linux();
            c.name = good.to_owned();
            assert!(c.validate().is_ok(), "{good}");
        }
        for bad in [
            "",
            "-lead",
            "_lead",
            "has space",
            "comma,inject",
            "ümlaut",
            &"x".repeat(MAX_NAME_LEN + 1),
        ] {
            let mut c = linux();
            c.name = bad.to_owned();
            assert_eq!(fields(&c.validate().errors), ["name"], "{bad:?}");
        }
    }

    type Breaker = Box<dyn Fn(&mut VmConfig)>;

    fn live() -> VmConfig {
        let mut c = VmConfig::with_defaults("live", GuestOs::Linux);
        c.cdroms = vec![abs("live.iso")];
        c.boot = BootDevice::Cdrom;
        c.display = Display::Vga;
        c.live_iso = Some(LiveIso {
            template_id: "t1".into(),
            iso_sha256: "a".repeat(64),
            boot_menu_enter: true,
            ready_text: Some("done failed=0".into()),
            login_user: None,
            kernel_edit: None,
        });
        c
    }

    #[test]
    fn live_iso_login_rules() {
        let with_login = |c: &mut VmConfig| {
            let l = c.live_iso.as_mut().unwrap();
            l.ready_text = None;
            l.login_user = Some("user".into());
            l.kernel_edit = Some(KernelEdit::Isolinux);
        };
        let mut ok = live();
        with_login(&mut ok);
        assert!(ok.validate().is_ok(), "{:?}", ok.validate().errors);
        assert_eq!(VmConfig::from_json(&ok.to_json()).unwrap(), ok);
        let broken: Vec<Breaker> = vec![
            Box::new(|c| c.live_iso.as_mut().unwrap().kernel_edit = None),
            Box::new(|c| c.live_iso.as_mut().unwrap().login_user = Some("Root User".into())),
            Box::new(|c| c.live_iso.as_mut().unwrap().login_user = Some("x".repeat(33))),
            Box::new(|c| c.live_iso.as_mut().unwrap().ready_text = Some("done".into())),
            Box::new(|c| c.live_iso.as_mut().unwrap().login_user = None),
        ];
        for (i, f) in broken.iter().enumerate() {
            let mut c = live();
            with_login(&mut c);
            f(&mut c);
            assert!(
                c.validate().errors.iter().any(|e| e.field == "live_iso"),
                "case {i}: {:?}",
                c.validate().errors
            );
        }
        // Configs from slice 1 have neither field.
        let old = r#"{"template_id":"t","iso_sha256":"x","boot_menu_enter":true}"#;
        let parsed: LiveIso = serde_json::from_str(old).unwrap();
        assert_eq!(parsed.login_user, None);
        assert_eq!(parsed.kernel_edit, None);
        assert_eq!(
            serde_json::to_value(KernelEdit::Grub { line: 2 }).unwrap(),
            serde_json::json!({"loader": "grub", "line": 2})
        );
    }

    #[test]
    fn live_iso_round_trips_and_is_absent_from_old_configs() {
        let plain = linux();
        let json = plain.to_json();
        assert!(!json.contains("live_iso"), "{json}");
        assert_eq!(VmConfig::from_json(&json).unwrap().live_iso, None);
        let c = live();
        assert_eq!(VmConfig::from_json(&c.to_json()).unwrap(), c);
    }

    #[test]
    fn live_iso_rules() {
        assert!(live().validate().is_ok(), "{:?}", live().validate().errors);
        let broken: Vec<Breaker> = vec![
            Box::new(|c| {
                c.guest = Some(GuestConfig {
                    profile: GuestProfile::Linux,
                    user: "avm".into(),
                    seed_dir: None,
                    agentless: false,
                })
            }),
            Box::new(|c| c.cdroms.clear()),
            Box::new(|c| c.boot = BootDevice::Disk),
            // Its boot menu, readiness and screenshots need a screen.
            Box::new(|c| c.display = Display::None),
            Box::new(|c| c.live_iso.as_mut().unwrap().ready_text = Some(String::new())),
            Box::new(|c| {
                c.live_iso.as_mut().unwrap().ready_text = Some("x".repeat(MAX_READY_TEXT_CHARS + 1))
            }),
            Box::new(|c| c.live_iso.as_mut().unwrap().ready_text = Some("a\nb".into())),
            Box::new(|c| c.live_iso.as_mut().unwrap().iso_sha256 = "ABC".into()),
            Box::new(|c| c.live_iso.as_mut().unwrap().iso_sha256 = "A".repeat(64)),
        ];
        for (i, f) in broken.iter().enumerate() {
            let mut c = live();
            f(&mut c);
            assert!(
                c.validate().errors.iter().any(|e| e.field == "live_iso"),
                "case {i}: {:?}",
                c.validate().errors
            );
        }
    }

    #[test]
    fn validates_limits() {
        let mut c = linux();
        c.vcpus = 0;
        c.memory_mib = MIN_MEMORY_MIB - 1;
        assert_eq!(fields(&c.validate().errors), ["vcpus", "memory_mib"]);
        c.vcpus = MAX_VCPUS + 1;
        c.memory_mib = MAX_MEMORY_MIB + 1;
        assert_eq!(fields(&c.validate().errors), ["vcpus", "memory_mib"]);
        c.vcpus = MAX_VCPUS;
        c.memory_mib = MAX_MEMORY_MIB;
        assert!(c.validate().is_ok());
    }

    #[test]
    fn requires_absolute_paths() {
        let mut c = linux();
        c.system_disk.as_mut().unwrap().path = PathBuf::from("disk.qcow2");
        c.cdroms.push(PathBuf::from("relative.iso"));
        assert_eq!(fields(&c.validate().errors), ["system_disk", "cdroms"]);
    }

    #[test]
    fn counts_sata_ports() {
        let mut c = win11();
        c.cdroms = (0..SATA_PORTS - 1)
            .map(|i| abs(&format!("{i}.iso")))
            .collect();
        assert!(c.validate().is_ok());
        c.cdroms.push(abs("one-too-many.iso"));
        assert_eq!(fields(&c.validate().errors), ["cdroms"]);
        // A virtio disk frees the port.
        c.system_disk.as_mut().unwrap().bus = DiskBus::Virtio;
        assert!(c.validate().is_ok());
    }

    #[test]
    fn needs_something_to_boot() {
        let mut c = linux();
        c.system_disk = None;
        assert_eq!(fields(&c.validate().errors), ["boot"]);
        // An incomplete definition may still be stored.
        assert!(c.validate_definition().is_ok());
        assert_eq!(fields(&c.check_bootable().errors), ["boot"]);
        c.boot = BootDevice::Cdrom;
        assert_eq!(fields(&c.validate().errors), ["boot"]);
        c.cdroms.push(abs("install.iso"));
        assert!(c.validate().is_ok());
    }

    #[test]
    fn windows_rules() {
        let mut c = win11();
        c.display = Display::None;
        c.system_disk.as_mut().unwrap().bus = DiskBus::Virtio;
        c.network = Network::Nat {
            nic: NicModel::VirtioNet,
        };
        let v = c.validate();
        assert_eq!(fields(&v.errors), ["display"]);
        assert_eq!(fields(&v.warnings), ["system_disk", "network"]);
    }

    #[test]
    fn windows11_firmware_and_minimums() {
        let mut c = win11();
        c.firmware = Firmware::Bios;
        assert_eq!(fields(&c.validate().errors), ["firmware"]);

        c.firmware = Firmware::Uefi;
        let v = c.validate();
        assert!(v.is_ok());
        assert_eq!(v.warnings[0].message, WIN11_UNSUPPORTED_LABEL);

        c.firmware = Firmware::UefiSecureBootTpm;
        c.memory_mib = 2048;
        assert_eq!(fields(&c.validate().warnings), ["memory_mib"]);

        // Windows 10 has no such requirements.
        let mut w10 = c.clone();
        w10.guest_os = GuestOs::Windows10;
        w10.firmware = Firmware::Bios;
        assert!(w10.validate().warnings.is_empty());
        assert!(w10.validate().is_ok());
    }

    #[test]
    fn secure_boot_tpm_is_refused_on_windows_hosts() {
        let v = win11().check_host(&windows_host());
        assert_eq!(fields(&v.errors), ["firmware", "firmware"]);
        assert!(v.errors[0].message.contains("SMM"));
        assert!(v.errors[1].message.contains("QEMU for Windows has no TPM"));

        // The ADR-0010 profile passes the host check and keeps its label.
        let mut bypass = win11();
        bypass.firmware = Firmware::Uefi;
        assert!(bypass.check_host(&windows_host()).is_ok());
        assert_eq!(
            bypass.validate().warnings[0].message,
            WIN11_UNSUPPORTED_LABEL
        );
    }

    #[test]
    fn secure_boot_tpm_on_linux_needs_swtpm() {
        assert!(win11().check_host(&linux_host()).is_ok());
        let no_swtpm = HostSupport::from_platform(HostOs::Linux, Accelerator::Kvm, false);
        let v = win11().check_host(&no_swtpm);
        assert_eq!(fields(&v.errors), ["firmware"]);
        assert!(v.errors[0].message.contains("swtpm"));
        // TCG has SMM but warns about speed.
        let tcg = HostSupport::from_platform(HostOs::Linux, Accelerator::Tcg, true);
        let v = win11().check_host(&tcg);
        assert!(v.is_ok());
        assert!(v.warnings[0].message.contains("impractically slow"));
    }

    #[test]
    fn host_resources() {
        let mut host = linux_host();
        host.memory_mib = Some(16 * 1024);
        host.logical_cpus = Some(4);
        let mut c = linux();
        c.memory_mib = 16 * 1024;
        c.vcpus = 4;
        let v = c.check_host(&host);
        assert!(v.is_ok() && v.warnings.is_empty());

        c.memory_mib = 16 * 1024 + 1;
        c.vcpus = 5;
        let v = c.check_host(&host);
        assert_eq!(fields(&v.errors), ["memory_mib"]);
        assert_eq!(fields(&v.warnings), ["vcpus"]);
    }

    #[test]
    fn merge_collects_both_stages() {
        let mut c = win11();
        c.name = String::new();
        let mut v = c.validate();
        v.merge(c.check_host(&windows_host()));
        assert_eq!(fields(&v.errors), ["name", "firmware", "firmware"]);
    }

    fn with_guest(mut c: VmConfig, profile: GuestProfile, user: &str) -> VmConfig {
        c.guest = Some(GuestConfig {
            profile,
            user: user.to_owned(),
            seed_dir: None,
            agentless: false,
        });
        c
    }

    #[test]
    fn agentless_is_omitted_unless_set() {
        let mut c = with_guest(linux(), GuestProfile::Linux, "avm");
        let value: serde_json::Value = serde_json::from_str(&c.to_json()).unwrap();
        assert!(value["guest"].get("agentless").is_none());
        assert!(c.guest.as_ref().unwrap().uses_agent());

        c.guest.as_mut().unwrap().agentless = true;
        let json = c.to_json();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["guest"]["agentless"], true);
        assert_eq!(VmConfig::from_json(&json).unwrap(), c);
        assert!(!c.guest.as_ref().unwrap().uses_agent());

        // Windows guests never use the agent.
        let w = with_guest(win11(), GuestProfile::Windows, "avm");
        assert!(!w.guest.as_ref().unwrap().uses_agent());
    }

    #[test]
    fn guest_agent_source_names() {
        for a in [
            GuestAgentSource::Pinned,
            GuestAgentSource::PackageManager,
            GuestAgentSource::None,
        ] {
            assert_eq!(GuestAgentSource::parse(a.as_str()), Some(a));
            let json = serde_json::to_string(&a).unwrap();
            assert_eq!(json, format!("\"{}\"", a.as_str()));
        }
        assert_eq!(GuestAgentSource::parse("apt"), None);
    }

    #[test]
    fn reads_version_1_as_version_2_without_guest() {
        let mut value: serde_json::Value = serde_json::from_str(&linux().to_json()).unwrap();
        value["version"] = 1.into();
        let c = VmConfig::from_json(&value.to_string()).unwrap();
        assert_eq!(c.version, VM_CONFIG_VERSION);
        assert_eq!(c, linux());
        // A version 1 document cannot carry the version 2 field.
        value["guest"] = serde_json::json!({"profile": "linux", "user": "avm"});
        assert!(matches!(
            VmConfig::from_json(&value.to_string()),
            Err(ConfigParseError::Invalid(_))
        ));
    }

    #[test]
    fn guest_config_round_trip() {
        let mut c = with_guest(linux(), GuestProfile::Linux, "avm");
        c.guest.as_mut().unwrap().seed_dir = Some(abs("seed"));
        let json = c.to_json();
        assert_eq!(VmConfig::from_json(&json).unwrap(), c);
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["guest"]["profile"], "linux");
        assert_eq!(value["guest"]["user"], "avm");
        assert!(c.validate().is_ok(), "{:?}", c.validate().errors);
        let w = with_guest(win11(), GuestProfile::Windows, "avm");
        assert!(w.validate().is_ok(), "{:?}", w.validate().errors);
        assert_eq!(VmConfig::from_json(&w.to_json()).unwrap(), w);
    }

    #[test]
    fn guest_profile_must_fit_the_guest_os() {
        let c = with_guest(linux(), GuestProfile::Windows, "avm");
        assert_eq!(fields(&c.validate().errors), ["guest"]);
        let w = with_guest(win11(), GuestProfile::Linux, "avm");
        assert_eq!(fields(&w.validate().errors), ["guest"]);
        let mut other = with_guest(linux(), GuestProfile::Linux, "avm");
        other.guest_os = GuestOs::Other;
        assert_eq!(fields(&other.validate().errors), ["guest"]);
        assert!(other.validate().errors[0].message.contains("`other`"));
    }

    #[test]
    fn guest_user_names() {
        for good in [
            "avm",
            "_svc",
            "test-user_1",
            &"a".repeat(MAX_LINUX_USER_LEN),
        ] {
            let c = with_guest(linux(), GuestProfile::Linux, good);
            assert!(c.validate().is_ok(), "{good}");
        }
        for bad in [
            "",
            "-oProxyCommand=x",
            "Avm",
            "1avm",
            "a b",
            "a@b",
            "root;id",
            &"a".repeat(MAX_LINUX_USER_LEN + 1),
        ] {
            let c = with_guest(linux(), GuestProfile::Linux, bad);
            assert_eq!(fields(&c.validate().errors), ["guest"], "{bad:?}");
        }
        for good in [
            "avm",
            "Administrator",
            "test.user",
            "1st",
            &"A".repeat(MAX_WINDOWS_USER_LEN),
        ] {
            let c = with_guest(win11(), GuestProfile::Windows, good);
            assert!(c.validate().is_ok(), "{good}");
        }
        for bad in [
            "",
            "-avm",
            ".avm",
            "avm.",
            "do\\main",
            "a b",
            &"A".repeat(MAX_WINDOWS_USER_LEN + 1),
        ] {
            let c = with_guest(win11(), GuestProfile::Windows, bad);
            assert_eq!(fields(&c.validate().errors), ["guest"], "{bad:?}");
        }
    }

    #[test]
    fn guest_integration_needs_nat_and_an_absolute_seed() {
        let mut c = with_guest(linux(), GuestProfile::Linux, "avm");
        c.network = Network::None;
        c.guest.as_mut().unwrap().seed_dir = Some(PathBuf::from("seed"));
        assert_eq!(fields(&c.validate().errors), ["guest", "network"]);
    }

    #[test]
    fn guest_os_names() {
        for os in GuestOs::ALL {
            assert_eq!(GuestOs::parse(os.as_str()), Some(os));
            let json = serde_json::to_value(os).unwrap();
            assert_eq!(json, os.as_str());
        }
        assert_eq!(GuestOs::parse("windows"), None);
    }
}
