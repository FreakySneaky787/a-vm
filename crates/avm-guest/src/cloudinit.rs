// SPDX-License-Identifier: Apache-2.0

//! cloud-init NoCloud seed generation.
//!
//! The seed is a volume labelled `cidata` containing `meta-data` and
//! `user-data`. A-VM writes it as a plain directory that QEMU exposes as a
//! FAT volume (`vvfat`), so no host tool is needed.
//!
//! Every value is validated against a strict character set before it is
//! written into YAML, so no input can add or change cloud-init directives.

use std::fmt;
use std::path::Path;

use crate::encoding::base64_encode;
use crate::testnet::TestNetwork;

/// The pinned QEMU Guest Agent package for Debian 13 amd64
/// (`poc/qemu-guest-agent-debian.json`), as
/// `scripts/fetch-qemu-guest-agent-debian.sh` stores it in the guest tools
/// directory. Not part of A-VM and not bundled (GPL-2.0, part of QEMU).
pub const PINNED_AGENT_FILE: &str = "qemu-guest-agent_10.0.13+ds-0+deb13u1_amd64.deb";
/// SHA-512 of [`PINNED_AGENT_FILE`]; A-VM refuses any other file.
pub const PINNED_AGENT_SHA512: &str = "da1aeda2f9705ca1b5e614b6fc63ff33899b3c64910b0b868c4f64bba2161ed19686e74928d93775bcc9498cecb12be4b3e8006ab1f6ca2c5d655017f187b492";
/// Name of the pinned package on a template build's seed volume.
pub const PINNED_AGENT_ON_SEED: &str = "qga.deb";

/// The build script that installs the agent (ADR-0020).
const AGENT_SCRIPT: &str = include_str!("../assets/linux-build-agent.sh");
/// The build script that moves GRUB off `gfxterm`, so that the screen of a
/// UEFI VM shows the console (ADR-0020, amendment of 2026-12-20).
const CONSOLE_SCRIPT: &str = include_str!("../assets/linux-build-console.sh");
/// Where the build seed puts its scripts in the guest; removed before sealing.
const BUILD_SCRIPT_DIR: &str = "/var/lib/avm-build";
/// A build script with `\n` line endings whatever the checkout used: a
/// Windows checkout (`core.autocrlf`) embeds it with CRLF, and `sh` in the
/// guest would take the `\r` as part of each word.
fn lf(script: &str) -> String {
    script.replace("\r\n", "\n")
}

fn agent_script() -> String {
    lf(AGENT_SCRIPT)
}

fn console_script() -> String {
    lf(CONSOLE_SCRIPT)
}

/// A `write_files` entry for a fixed build script.
fn build_script_file(name: &str, script: &str) -> String {
    guest_file(&format!("{BUILD_SCRIPT_DIR}/{name}"), "0700", script)
}

/// A `write_files` entry.
fn guest_file(path: &str, permissions: &str, content: &str) -> String {
    format!(
        "  - path: {path}\n    permissions: '{permissions}'\n    \
         encoding: b64\n    content: {}\n",
        base64_encode(content.as_bytes())
    )
}

/// Longest package manager attempt a build may ask for.
pub const MAX_AGENT_TIMEOUT_SECS: u32 = 3600;

/// SSH access to provision into the guest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshProvisioning {
    /// Login user created by cloud-init (password login stays disabled).
    pub user: String,
    /// `ssh-ed25519 <base64> [comment]` allowed to log in as `user`.
    pub authorized_key: String,
    /// OpenSSH ed25519 private host key; pinned by the host in `known_hosts`.
    pub host_private_key: String,
    pub host_public_key: String,
}

/// Inputs for a NoCloud seed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoCloudSeed {
    /// Unique per run; cloud-init re-runs first-boot modules when it changes.
    pub instance_id: String,
    pub hostname: String,
    /// Printed to the guest console by cloud-init once boot has finished.
    pub ready_marker: String,
    pub ssh: Option<SshProvisioning>,
    /// Template build: install the QEMU Guest Agent (ADR-0020).
    pub agent: Option<AgentInstall>,
    /// systemd units to start after package installation, before the ready
    /// marker. Needed for services such as Debian's `qemu-guest-agent`, which
    /// is only started by udev at boot and therefore not after a first-boot
    /// install.
    pub start_services: Vec<String>,
    /// Template build (ADR-0020): after the packages are installed, check
    /// that each package's main program exists, reset cloud-init and the
    /// machine id so that every VM made from the disk is a new instance,
    /// print [`sealed_marker`] of the ready marker to the serial port, and
    /// power off.
    pub seal: Option<Seal>,
    /// The private network of a test with several VMs (ADR-0041).
    pub test_network: Option<TestNetwork>,
}

/// How a template build installs the QEMU Guest Agent. The guest prints
/// [`agent_marker`] with the way it got one, or `none` (ADR-0020).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentInstall {
    /// The pinned package is on the seed volume as [`PINNED_AGENT_ON_SEED`];
    /// it is tried first and needs no network.
    pub pinned: bool,
    /// Without it, or if it does not fit the image, the guest's package
    /// manager may try its mirrors.
    pub package_manager: bool,
    /// Longest time for the package manager, 1 to
    /// [`MAX_AGENT_TIMEOUT_SECS`].
    pub timeout_secs: u32,
}

/// The serial line on which a build reports how its guest got the agent:
/// `<ready marker>-agent-<pinned|package_manager|none>`.
pub fn agent_marker(ready_marker: &str, how: &str) -> String {
    format!("{ready_marker}-agent-{how}")
}

/// How the guest of a build got its agent, read from its serial output:
/// `pinned`, `package_manager` or `none`; `None` if it did not say.
///
/// Only a whole line counts, after terminal escape sequences are removed:
/// another process on the serial console (the getty resetting the
/// terminal) can write them in front of the marker on the same line
/// (seen under WHPX, 2026-12-17).
pub fn agent_from_serial(serial: &str, ready_marker: &str) -> Option<&'static str> {
    let lines: Vec<String> = serial
        .lines()
        .map(|l| strip_terminal_escapes(l).trim().to_owned())
        .collect();
    ["pinned", "package_manager", "none"]
        .into_iter()
        .find(|how| {
            let line = agent_marker(ready_marker, how);
            lines.contains(&line)
        })
}

/// `s` without terminal escape sequences (CSI `ESC [ … final`, OSC
/// `ESC ] … BEL|ESC \`, `ESC ( B` and the like, and two-character `ESC x`) and other control
/// characters except tabs.
pub fn strip_terminal_escapes(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                // CSI: parameter and intermediate bytes, then a final byte.
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&c) {
                            break;
                        }
                    }
                }
                // OSC: up to BEL or ST (ESC \).
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' {
                            break;
                        }
                        if c == '\u{1b}' {
                            if chars.peek() == Some(&'\\') {
                                chars.next();
                            }
                            break;
                        }
                    }
                }
                // `ESC ( B` and the like: intermediate bytes, then a final
                // byte.
                Some(c) if ('\u{20}'..='\u{2f}').contains(&c) => {
                    for c in chars.by_ref() {
                        if ('\u{30}'..='\u{7e}').contains(&c) {
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\t' => out.push(c),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// What a template build must find before it seals the disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seal {
    /// Absolute guest paths that must be executable, e.g. `/usr/sbin/qemu-ga`.
    pub require_executables: Vec<String>,
}

/// The line a sealed template build prints to the serial port. Only a
/// build that printed it may become a template.
pub fn sealed_marker(ready_marker: &str) -> String {
    format!("{ready_marker}-sealed")
}

/// An absolute guest path of safe characters: `/[A-Za-z0-9._/-]+`.
fn check_guest_executable(value: &str) -> Result<(), SeedError> {
    let ok = value.starts_with('/')
        && value.len() > 1
        && value.len() <= 200
        && !value.contains("..")
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._/-".contains(c));
    if ok {
        Ok(())
    } else {
        Err(invalid("require_executables", value))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeedError {
    InvalidValue { field: &'static str, value: String },
    Io(String),
}

impl fmt::Display for SeedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SeedError::InvalidValue { field, value } => {
                let shown: String = value.chars().take(40).collect();
                write!(f, "invalid {field} {shown:?}")
            }
            SeedError::Io(m) => write!(f, "seed I/O error: {m}"),
        }
    }
}

impl std::error::Error for SeedError {}

fn invalid(field: &'static str, value: &str) -> SeedError {
    SeedError::InvalidValue {
        field,
        value: value.to_owned(),
    }
}

/// `[a-z0-9-]`, 1–63 chars, not starting with `-`.
fn check_label(field: &'static str, value: &str) -> Result<(), SeedError> {
    let ok = !value.is_empty()
        && value.len() <= 63
        && value
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !value.starts_with('-');
    if ok {
        Ok(())
    } else {
        Err(invalid(field, value))
    }
}

/// systemd unit name: `[a-z0-9][a-z0-9.@_-]*`, at most 100 chars.
fn check_service(value: &str) -> Result<(), SeedError> {
    let mut chars = value.chars();
    let ok = chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || ".@_-".contains(c))
        && value.len() <= 100;
    if ok {
        Ok(())
    } else {
        Err(invalid("start_service", value))
    }
}

fn is_base64(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "+/=".contains(c))
}

/// `ssh-ed25519 <base64> [comment]` with a conservative comment charset.
fn check_public_key(field: &'static str, value: &str) -> Result<(), SeedError> {
    let parts: Vec<&str> = value.split(' ').collect();
    let ok = matches!(parts.len(), 2 | 3)
        && parts[0] == "ssh-ed25519"
        && is_base64(parts[1])
        && parts.get(2).is_none_or(|c| {
            c.chars()
                .all(|c| c.is_ascii_alphanumeric() || "@._-".contains(c))
        });
    if ok {
        Ok(())
    } else {
        Err(invalid(field, value))
    }
}

fn check_private_key(value: &str) -> Result<(), SeedError> {
    let lines: Vec<&str> = value.trim_end().lines().collect();
    let ok = lines.len() >= 3
        && lines[0] == "-----BEGIN OPENSSH PRIVATE KEY-----"
        && lines[lines.len() - 1] == "-----END OPENSSH PRIVATE KEY-----"
        && lines[1..lines.len() - 1].iter().all(|l| is_base64(l));
    if ok {
        Ok(())
    } else {
        Err(invalid("host_private_key", "<redacted>"))
    }
}

impl NoCloudSeed {
    pub fn validate(&self) -> Result<(), SeedError> {
        check_label("instance_id", &self.instance_id)?;
        check_label("hostname", &self.hostname)?;
        check_label("ready_marker", &self.ready_marker)?;
        // The account may use sudo without a password, as a Windows guest's
        // account is an administrator: tests install their build tools
        // (ADR-0020). It has no password, so only A-VM's key reaches it.
        if let Some(ssh) = &self.ssh {
            check_label("user", &ssh.user)?;
            check_public_key("authorized_key", &ssh.authorized_key)?;
            check_public_key("host_public_key", &ssh.host_public_key)?;
            check_private_key(&ssh.host_private_key)?;
        }
        if let Some(agent) = &self.agent
            && !(1..=MAX_AGENT_TIMEOUT_SECS).contains(&agent.timeout_secs)
        {
            return Err(invalid("agent timeout", &agent.timeout_secs.to_string()));
        }
        self.start_services
            .iter()
            .try_for_each(|s| check_service(s))?;
        if let Some(network) = &self.test_network {
            network
                .validate()
                .map_err(|e| invalid("test network", &e))?;
        }
        if let Some(seal) = &self.seal {
            seal.require_executables
                .iter()
                .try_for_each(|e| check_guest_executable(e))?;
        }
        Ok(())
    }

    pub fn meta_data(&self) -> String {
        format!(
            "instance-id: {}\nlocal-hostname: {}\n",
            self.instance_id, self.hostname
        )
    }

    /// Renders `user-data`. Call [`NoCloudSeed::validate`] first.
    pub fn user_data(&self) -> String {
        let mut out = format!(
            "#cloud-config\nhostname: {}\nssh_pwauth: false\nfinal_message: \"{}\"\n",
            self.hostname, self.ready_marker
        );
        if let Some(ssh) = &self.ssh {
            out.push_str(&format!(
                "users:\n  - name: {}\n    lock_passwd: true\n    shell: /bin/bash\n    \
                 sudo: \"ALL=(ALL) NOPASSWD:ALL\"\n    ssh_authorized_keys:\n      - {}\n",
                ssh.user, ssh.authorized_key
            ));
            out.push_str("ssh_deletekeys: true\nssh_keys:\n");
            out.push_str("  ed25519_private: |\n");
            for line in ssh.host_private_key.trim_end().lines() {
                out.push_str("    ");
                out.push_str(line);
                out.push('\n');
            }
            out.push_str(&format!("  ed25519_public: {}\n", ssh.host_public_key));
        }
        // Fixed scripts; the agent script's arguments below are validated
        // words. Only a template build (sealed) changes the boot loader.
        if self.test_network.is_some() {
            // Where the image has cloud-init write /etc/hosts at every boot.
            out.push_str("manage_etc_hosts: false\n");
        }
        if self.agent.is_some() || self.seal.is_some() || self.test_network.is_some() {
            out.push_str("write_files:\n");
            if let Some(network) = &self.test_network {
                let hosts = network.linux_hosts_file(&self.hostname);
                out.push_str(&guest_file("/etc/hosts", "0644", &hosts));
            }
            if self.agent.is_some() {
                out.push_str(&build_script_file("agent.sh", &agent_script()));
            }
            if self.seal.is_some() {
                out.push_str(&build_script_file("console.sh", &console_script()));
            }
        }
        if self.agent.is_some() || !self.start_services.is_empty() || self.seal.is_some() {
            // List form: cloud-init executes it directly, without a shell.
            out.push_str("runcmd:\n");
            if let Some(agent) = &self.agent {
                out.push_str(&format!(
                    "  - [sh, {BUILD_SCRIPT_DIR}/agent.sh, {}, {}, {}, \"{}\"]\n",
                    self.ready_marker,
                    if agent.pinned { "pinned" } else { "none" },
                    if agent.package_manager {
                        "online"
                    } else {
                        "offline"
                    },
                    agent.timeout_secs
                ));
            }
            if self.seal.is_some() {
                out.push_str(&format!("  - [sh, {BUILD_SCRIPT_DIR}/console.sh]\n"));
            }
            for s in &self.start_services {
                out.push_str(&format!("  - [systemctl, start, {s}]\n"));
            }
        }
        if let Some(seal) = &self.seal {
            // One shell line whose parts all come from validated values:
            // paths of safe characters and a marker of [a-z0-9-]. Any failed
            // step skips the marker, so the host sees the build as failed.
            let mut steps: Vec<String> = seal
                .require_executables
                .iter()
                .map(|e| format!("test -x {e}"))
                .collect();
            // The build scripts (console.sh at least) are gone from the template.
            steps.push(format!("rm -rf {BUILD_SCRIPT_DIR}"));
            steps.push("cloud-init clean --logs --machine-id".into());
            steps.push(format!(
                "echo {} > /dev/ttyS0",
                sealed_marker(&self.ready_marker)
            ));
            out.push_str(&format!("  - [sh, -c, \"{}\"]\n", steps.join(" && ")));
            // Powers off after the final stage, also when a step failed.
            out.push_str("power_state:\n  mode: poweroff\n  condition: true\n  timeout: 60\n");
        }
        out
    }
}

/// Volume label cloud-init's NoCloud datasource looks for.
pub const SEED_LABEL: &str = "cidata";

/// Validates `seed` and writes `meta-data`, `user-data` and, for a test
/// network, `network-config` into `dir`.
///
/// The directory itself can be the seed medium (QEMU `vvfat`, labelled
/// [`SEED_LABEL`]). Every file in it becomes visible to the guest, so it
/// holds nothing else except what the guest is meant to read: the pinned
/// agent package of a template build ([`PINNED_AGENT_ON_SEED`]).
pub fn write_seed_files(seed: &NoCloudSeed, dir: &Path) -> Result<(), SeedError> {
    seed.validate()?;
    std::fs::write(dir.join("meta-data"), seed.meta_data())
        .map_err(|e| SeedError::Io(e.to_string()))?;
    std::fs::write(dir.join("user-data"), seed.user_data())
        .map_err(|e| SeedError::Io(e.to_string()))?;
    if let Some(network) = &seed.test_network {
        std::fs::write(dir.join("network-config"), network.cloud_init_config())
            .map_err(|e| SeedError::Io(e.to_string()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST_PRIV: &str = "-----BEGIN OPENSSH PRIVATE KEY-----\n\
                             b3BlbnNzaC1rZXktdjEAAAAABG5vbmU=\n\
                             AAAAC3NzaC1lZDI1NTE5\n\
                             -----END OPENSSH PRIVATE KEY-----\n";

    fn seed() -> NoCloudSeed {
        NoCloudSeed {
            instance_id: "avm-123".into(),
            hostname: "avm-guest".into(),
            ready_marker: "avm-ready-123".into(),
            ssh: None,
            agent: None,
            start_services: vec![],
            seal: None,
            test_network: None,
        }
    }

    fn ssh() -> SshProvisioning {
        SshProvisioning {
            user: "avm".into(),
            authorized_key: "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIA client@avm".into(),
            host_private_key: HOST_PRIV.into(),
            host_public_key: "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIB host@avm".into(),
        }
    }

    #[test]
    fn renders_minimal_seed() {
        let s = seed();
        s.validate().unwrap();
        assert_eq!(
            s.meta_data(),
            "instance-id: avm-123\nlocal-hostname: avm-guest\n"
        );
        let user = s.user_data();
        assert!(user.starts_with("#cloud-config\n"));
        assert!(user.contains("final_message: \"avm-ready-123\"\n"));
        assert!(user.contains("ssh_pwauth: false"));
        assert!(!user.contains("users:"));
    }

    #[test]
    fn renders_ssh_and_services() {
        let mut s = seed();
        s.ssh = Some(ssh());
        s.start_services = vec!["qemu-guest-agent".into()];
        s.validate().unwrap();
        let user = s.user_data();
        assert!(user.contains(
            "users:\n  - name: avm\n    lock_passwd: true\n    shell: /bin/bash\n    \
             sudo: \"ALL=(ALL) NOPASSWD:ALL\"\n    ssh_authorized_keys:\n      - ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIA client@avm\n"
        ));
        assert!(
            user.contains(
                "  ed25519_private: |\n    -----BEGIN OPENSSH PRIVATE KEY-----\n    b3Bl"
            )
        );
        // An empty ssh_genkeytypes list fails cloud-init schema validation;
        // providing ssh_keys already suppresses host key generation.
        assert!(!user.contains("ssh_genkeytypes"));
        assert!(user.contains("ssh_deletekeys: true\nssh_keys:\n"));
        assert!(user.ends_with("runcmd:\n  - [systemctl, start, qemu-guest-agent]\n"));
        assert!(!user.contains("package"));
    }

    #[test]
    fn rejects_yaml_injection() {
        let mut s = seed();
        s.hostname = "x\nruncmd: [reboot]".into();
        assert!(matches!(
            s.validate(),
            Err(SeedError::InvalidValue {
                field: "hostname",
                ..
            })
        ));

        let mut s = seed();
        s.ready_marker = "ok\"".into();
        assert!(s.validate().is_err());

        let mut s = seed();
        s.agent = Some(AgentInstall {
            pinned: true,
            package_manager: true,
            timeout_secs: 0,
        });
        assert!(s.validate().is_err());
        s.agent.as_mut().unwrap().timeout_secs = MAX_AGENT_TIMEOUT_SECS + 1;
        assert!(s.validate().is_err());

        let mut s = seed();
        s.start_services = vec!["ssh, reboot".into()];
        assert!(s.validate().is_err());
        s.start_services = vec!["ssh]".into()];
        assert!(s.validate().is_err());

        let mut s = seed();
        let mut bad = ssh();
        bad.authorized_key = "ssh-ed25519 AAAA x\nruncmd: [reboot]".into();
        s.ssh = Some(bad);
        assert!(s.validate().is_err());

        let mut s = seed();
        let mut bad = ssh();
        bad.host_private_key = format!("{HOST_PRIV}runcmd: [reboot]\n");
        s.ssh = Some(bad);
        assert!(s.validate().is_err());

        let mut s = seed();
        let mut bad = ssh();
        bad.authorized_key = "ssh-rsa AAAA".into();
        s.ssh = Some(bad);
        assert!(s.validate().is_err());
    }

    #[test]
    fn writes_exactly_the_two_seed_files() {
        let dir = std::env::temp_dir().join(format!("avm-seed-files-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        write_seed_files(&seed(), &dir).unwrap();
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        let user = std::fs::read_to_string(dir.join("user-data")).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(names, ["meta-data", "user-data"]);
        assert!(user.starts_with("#cloud-config\n"));
    }

    #[test]
    fn invalid_seed_writes_nothing() {
        let dir = std::env::temp_dir().join(format!("avm-seed-bad-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut s = seed();
        s.hostname = "bad host".into();
        assert!(write_seed_files(&s, &dir).is_err());
        let count = std::fs::read_dir(&dir).unwrap().count();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(count, 0);
    }

    #[test]
    fn private_key_never_appears_in_errors() {
        let mut s = seed();
        let mut bad = ssh();
        bad.host_private_key = "secret material".into();
        s.ssh = Some(bad);
        let msg = s.validate().unwrap_err().to_string();
        assert!(!msg.contains("secret"));
    }

    #[test]
    fn renders_a_sealing_template_build() {
        let mut s = seed();
        s.agent = Some(AgentInstall {
            pinned: true,
            package_manager: false,
            timeout_secs: 600,
        });
        s.seal = Some(Seal {
            require_executables: vec!["/usr/sbin/sshd".into()],
        });
        s.validate().unwrap();
        let user = s.user_data();
        // No package module: it would wait for the network.
        assert!(!user.contains("package_update"));
        assert!(!user.contains("packages:"));
        let script = base64_encode(agent_script().as_bytes());
        let console = base64_encode(console_script().as_bytes());
        assert!(user.contains(&format!(
            "write_files:\n  - path: /var/lib/avm-build/agent.sh\n    permissions: '0700'\n    \
             encoding: b64\n    content: {script}\n\
             \x20 - path: /var/lib/avm-build/console.sh\n    permissions: '0700'\n    \
             encoding: b64\n    content: {console}\n"
        )));
        assert!(user.contains(
            "runcmd:\n  - [sh, /var/lib/avm-build/agent.sh, avm-ready-123, pinned, offline, \"600\"]\n\
             \x20 - [sh, /var/lib/avm-build/console.sh]\n\
             \x20 - [sh, -c, \"test -x /usr/sbin/sshd && rm -rf /var/lib/avm-build && \
             cloud-init clean --logs --machine-id && echo avm-ready-123-sealed > /dev/ttyS0\"]\n"
        ));
        assert!(user.contains("power_state:\n  mode: poweroff\n  condition: true\n"));
        assert_eq!(sealed_marker("avm-ready-123"), "avm-ready-123-sealed");
        // Without a seal there is neither a seal step nor a power-off, and
        // a VM's own seed leaves its boot loader alone.
        assert!(!seed().user_data().contains("power_state"));
        assert!(!seed().user_data().contains("console.sh"));
    }

    #[test]
    fn a_build_without_an_agent_still_moves_grub_off_gfxterm() {
        let mut s = seed();
        s.seal = Some(Seal {
            require_executables: vec![],
        });
        s.validate().unwrap();
        let user = s.user_data();
        assert!(!user.contains("agent.sh"));
        assert!(user.contains("write_files:\n  - path: /var/lib/avm-build/console.sh\n"));
        assert!(user.contains("runcmd:\n  - [sh, /var/lib/avm-build/console.sh]\n"));
        assert!(user.contains("\"rm -rf /var/lib/avm-build && cloud-init clean"));
    }

    #[test]
    fn console_script_moves_grub_to_the_firmware_console() {
        let script = console_script();
        assert!(!script.contains('\r'));
        // Only a GRUB that draws with gfxterm is touched, through a drop-in
        // the image's own update-grub reads, and undone if that fails.
        assert!(script.contains("grep -q '^terminal_output .*gfxterm' \"$cfg\""));
        assert!(script.contains("drop=/etc/default/grub.d/90-avm-console.cfg"));
        assert!(script.contains("GRUB_TERMINAL_OUTPUT=\\\"$new\\\""));
        assert!(script.contains("rm -f \"$drop\""));
        // It never fails the build.
        assert!(!script.contains("exit 1"));
    }

    #[test]
    fn agent_install_without_the_pinned_package() {
        let mut s = seed();
        s.agent = Some(AgentInstall {
            pinned: false,
            package_manager: true,
            timeout_secs: 900,
        });
        s.validate().unwrap();
        assert!(s.user_data().contains(
            "  - [sh, /var/lib/avm-build/agent.sh, avm-ready-123, none, online, \"900\"]\n"
        ));
    }

    /// The getty's prompt has no line end, so whatever is written to the
    /// serial console next continues its line. The build's own script runs
    /// here, with a file as the serial console.
    #[cfg(unix)]
    #[test]
    fn the_agent_report_is_read_after_a_login_prompt() {
        let dir = std::env::temp_dir().join(format!("avm-agent-report-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let serial = dir.join("serial.log");
        std::fs::write(&serial, "Debian GNU/Linux 13 ttyS0\n\navm-template login: ").unwrap();
        let script = include_str!("../assets/linux-build-agent.sh")
            .replace("> /dev/ttyS0", &format!(">> '{}'", serial.display()));
        // Without programs: an agent of this host would end the prompt's
        // line with a message of its own.
        let status = std::process::Command::new("/bin/sh")
            .args(["-c", &script, "agent.sh", "avm-ready-123"])
            .args(["-", "offline", "1"])
            .env("PATH", &dir)
            .status()
            .unwrap();
        let output = std::fs::read_to_string(&serial).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(status.success());
        assert_eq!(
            agent_from_serial(&output, "avm-ready-123"),
            Some("none"),
            "{output}"
        );
    }

    #[test]
    fn reads_the_agent_marker() {
        let serial = "boot\r\navm-build: the pinned guest agent package does not fit\r\n\
                      avm-ready-123-agent-package_manager\r\nmore\n";
        assert_eq!(
            agent_from_serial(serial, "avm-ready-123"),
            Some("package_manager")
        );
        assert_eq!(agent_from_serial(serial, "avm-ready-999"), None);
        // Only whole lines count, not a mention inside another line.
        let echoed = "+ echo avm-ready-123-agent-pinned > /dev/ttyS0\n";
        assert_eq!(agent_from_serial(echoed, "avm-ready-123"), None);
        // A terminal reset written on the same line by another process
        // (a real build's serial log, 2026-12-17).
        let reset = "x\n\u{1b}[!p\u{1b}]104\u{7}\u{1b}[?7h\u{1b}[6n\u{1b}[32766;32766H\u{1b}[6n\
                     avm-ready-123-agent-pinned\r\n";
        assert_eq!(agent_from_serial(reset, "avm-ready-123"), Some("pinned"));
        assert_eq!(
            strip_terminal_escapes("a\u{1b}]0;title\u{1b}\\b\u{1b}(Bc\u{0}d\te"),
            "abcd\te"
        );
        assert_eq!(
            agent_marker("avm-ready-123", "none"),
            "avm-ready-123-agent-none"
        );
    }

    #[test]
    fn agent_pin_matches_the_manifest() {
        let manifest: serde_json::Value =
            serde_json::from_str(include_str!("../../../poc/qemu-guest-agent-debian.json"))
                .unwrap();
        assert_eq!(manifest["file"], PINNED_AGENT_FILE);
        assert_eq!(manifest["sha512"], PINNED_AGENT_SHA512);
    }

    #[test]
    fn agent_script_reports_on_the_serial_port() {
        // The host reads exactly these words (agent_from_serial).
        assert!(AGENT_SCRIPT.contains("\"$marker-agent-$how\" > /dev/ttyS0"));
        for how in ["how=pinned", "how=package_manager", "how=none"] {
            assert!(AGENT_SCRIPT.contains(how), "{how}");
        }
        assert!(AGENT_SCRIPT.contains(&format!("$dir/{PINNED_AGENT_ON_SEED}")));
        assert!(!agent_script().contains('\r'));
    }

    #[test]
    fn seal_paths_are_checked() {
        for bad in [
            "qemu-ga",
            "/usr/bin/x; reboot",
            "/a/../b",
            "/a b",
            "/",
            "/$(id)",
        ] {
            let mut s = seed();
            s.seal = Some(Seal {
                require_executables: vec![bad.into()],
            });
            assert!(s.validate().is_err(), "{bad:?}");
        }
    }
}

#[cfg(test)]
mod test_network_tests {
    use std::net::Ipv4Addr;

    use super::*;

    #[test]
    fn a_guest_on_a_test_network_gets_its_addresses_and_names() {
        let mut seed = NoCloudSeed {
            instance_id: "avm-1".into(),
            hostname: "run-1-db".into(),
            ready_marker: "avm-ready-1".into(),
            ssh: None,
            agent: None,
            start_services: vec![],
            seal: None,
            test_network: None,
        };
        let dir = std::env::temp_dir().join(format!("avm-seed-net-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        write_seed_files(&seed, &dir).unwrap();
        // Without one, cloud-init keeps its own ways.
        assert!(!dir.join("network-config").exists());
        assert!(!seed.user_data().contains("hosts"));

        seed.test_network = Some(TestNetwork {
            outside_mac: "52:54:00:12:34:56".into(),
            mac: "52:54:00:d5:4d:0a".into(),
            address: Ipv4Addr::new(10, 1, 2, 10),
            network: Ipv4Addr::new(10, 1, 2, 0),
            prefix_len: 24,
            hosts: vec![(Ipv4Addr::new(10, 1, 2, 10), "target".into())],
        });
        write_seed_files(&seed, &dir).unwrap();
        let network = std::fs::read_to_string(dir.join("network-config")).unwrap();
        assert!(network.contains("addresses: [10.1.2.10/24]"), "{network}");
        let user = seed.user_data();
        // Debian's images write the file anew at every boot otherwise.
        assert!(user.contains("manage_etc_hosts: false\n"), "{user}");
        let hosts = base64_encode(
            seed.test_network
                .as_ref()
                .unwrap()
                .linux_hosts_file("run-1-db")
                .as_bytes(),
        );
        assert!(
            user.contains(&format!(
                "write_files:\n  - path: /etc/hosts\n    permissions: '0644'\n    \
                 encoding: b64\n    content: {hosts}\n"
            )),
            "{user}"
        );
        seed.test_network.as_mut().unwrap().hosts[0].1 = "a b".into();
        assert!(write_seed_files(&seed, &dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
