// SPDX-License-Identifier: Apache-2.0

//! Unattended Windows installation media for A-VM test templates.
//!
//! Produces `autounattend.xml` plus a first-logon setup script, either packed
//! into a small ISO or written to a folder that QEMU exposes as a FAT volume
//! (both with volume label `AVMSETUP`). Windows Setup picks up
//! `autounattend.xml` from the root of attached removable media automatically.
//!
//! The user supplies the Windows installation media and is responsible for
//! licensing. A-VM never ships Windows media or product keys; the generated
//! answer file contains no product key.

use std::fmt;
use std::path::{Path, PathBuf};

use crate::encoding::powershell_encoded_command;

const SETUP_SCRIPT: &str = include_str!("../assets/windows-setup.ps1");

/// Volume label of the setup ISO; the first-logon bootstrap looks for it.
pub const SETUP_VOLUME_LABEL: &str = "AVMSETUP";

/// Prefix of the COM1 line that carries the guest's SSH host public key.
pub const HOSTKEY_PREFIX: &str = "avm-hostkey ";
/// Prefix of the COM1 line written when the first-logon setup fails.
pub const SETUP_FAILED_PREFIX: &str = "avm-setup-failed";

/// The pinned Win32-OpenSSH MSI (`poc/openssh-windows.json`), as
/// `scripts/fetch-openssh-windows.sh` stores it in the guest tools
/// directory.
pub const OPENSSH_MSI_FILE: &str = "OpenSSH-Win64-v10.4.0.0.msi";
/// SHA-512 of [`OPENSSH_MSI_FILE`]; A-VM refuses any other file.
pub const OPENSSH_MSI_SHA512: &str = "f19ac2d068ecc700574e8d79e6f28ac3ce11c908eb3b9268a208d5088265a9da7578cad4f66731af89d34f6d47636558ec911c0e024e30ae7c8c93b6ab5b03ad";
/// Name of the MSI on the setup volume; the setup script installs it
/// offline when present and otherwise uses Windows Update.
pub const OPENSSH_MSI_ON_VOLUME: &str = "openssh.msi";

/// Where `scripts/fetch-openssh-windows.sh` puts guest tools:
/// `AVM_GUEST_TOOLS_DIR`, else `%LOCALAPPDATA%\a-vm\guest-tools` on Windows
/// and `$XDG_CACHE_HOME/a-vm/guest-tools` (default `~/.cache`) elsewhere.
pub fn default_guest_tools_dir(
    get: &dyn Fn(&str) -> Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    if let Some(dir) = get("AVM_GUEST_TOOLS_DIR") {
        return Some(PathBuf::from(dir));
    }
    let base = if cfg!(windows) {
        PathBuf::from(get("LOCALAPPDATA")?)
    } else {
        match get("XDG_CACHE_HOME") {
            Some(dir) if !dir.is_empty() => PathBuf::from(dir),
            _ => PathBuf::from(get("HOME")?).join(".cache"),
        }
    };
    Some(base.join("a-vm").join("guest-tools"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsUnattend {
    /// Image name inside `install.wim`, e.g. `Windows 11 Pro`.
    pub image_name: String,
    pub computer_name: String,
    /// Local administrator account created by Setup.
    pub admin_user: String,
    /// Used for the one-time auto-logon only; SSH password login is disabled.
    pub admin_password: String,
    /// `ssh-ed25519 <base64> [comment]` allowed to log in as `admin_user`.
    pub authorized_key: String,
    /// Written to COM1 when setup has finished successfully.
    pub ready_marker: String,
    /// Skip Setup's TPM 2.0, Secure Boot and RAM checks (`LabConfig`). Only
    /// for hosts that cannot provide a TPM or Secure Boot (ADR-0010); the
    /// result is not a Microsoft-supported Windows 11 configuration.
    pub bypass_hardware_checks: bool,
}

/// `HKLM\SYSTEM\Setup\LabConfig` values that make Windows 11 Setup skip its
/// hardware checks.
const LABCONFIG_BYPASSES: [&str; 3] = ["BypassTPMCheck", "BypassSecureBootCheck", "BypassRAMCheck"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidValue {
    pub field: &'static str,
}

impl fmt::Display for InvalidValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid value for {}", self.field)
    }
}

impl std::error::Error for InvalidValue {}

fn check(field: &'static str, ok: bool) -> Result<(), InvalidValue> {
    if ok {
        Ok(())
    } else {
        Err(InvalidValue { field })
    }
}

fn all(value: &str, allowed: impl Fn(char) -> bool) -> bool {
    !value.is_empty() && value.chars().all(allowed)
}

impl WindowsUnattend {
    /// Every value ends up in XML or in a PowerShell single-quoted string;
    /// the character sets below make escaping unnecessary.
    pub fn validate(&self) -> Result<(), InvalidValue> {
        check(
            "image_name",
            self.image_name.len() <= 64
                && all(&self.image_name, |c| c.is_ascii_alphanumeric() || c == ' '),
        )?;
        check(
            "computer_name",
            self.computer_name.len() <= 15
                && all(&self.computer_name, |c| {
                    c.is_ascii_alphanumeric() || c == '-'
                }),
        )?;
        check(
            "admin_user",
            self.admin_user.len() <= 20 && all(&self.admin_user, |c| c.is_ascii_alphanumeric()),
        )?;
        check(
            "admin_password",
            (12..=64).contains(&self.admin_password.len())
                && all(&self.admin_password, |c| {
                    c.is_ascii_alphanumeric() || c == '-'
                }),
        )?;
        let parts: Vec<&str> = self.authorized_key.split(' ').collect();
        check(
            "authorized_key",
            matches!(parts.len(), 2 | 3)
                && parts[0] == "ssh-ed25519"
                && all(parts[1], |c| c.is_ascii_alphanumeric() || "+/=".contains(c))
                && parts
                    .get(2)
                    .is_none_or(|c| all(c, |c| c.is_ascii_alphanumeric() || "@._-".contains(c))),
        )?;
        check(
            "ready_marker",
            self.ready_marker.len() <= 63
                && all(&self.ready_marker, |c| {
                    c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'
                }),
        )
    }

    /// The first-logon setup script with placeholders filled in.
    /// Lines end in `\n` whatever the checkout used: on a Windows checkout
    /// (`core.autocrlf`) the embedded asset has CRLF, and converting that to
    /// CRLF again gave `\r\r\n`, which breaks PowerShell's backtick line
    /// continuation (found 2026-12-16).
    pub fn setup_script(&self) -> String {
        SETUP_SCRIPT
            .replace("\r\n", "\n")
            .replace("{{AUTHORIZED_KEY}}", &self.authorized_key)
            .replace("{{READY_MARKER}}", &self.ready_marker)
    }

    /// Short bootstrap run by FirstLogonCommands: finds the setup CD by its
    /// volume label and runs the setup script from it.
    pub fn bootstrap_command(&self) -> String {
        let script = format!(
            "$v = Get-Volume -FileSystemLabel '{SETUP_VOLUME_LABEL}' | Select-Object -First 1; \
             & ($v.DriveLetter + ':\\setup.ps1')"
        );
        format!(
            "powershell.exe -NoProfile -ExecutionPolicy Bypass -EncodedCommand {}",
            powershell_encoded_command(&script)
        )
    }

    /// `RunSynchronous` block for the windowsPE pass; empty unless
    /// [`WindowsUnattend::bypass_hardware_checks`] is set.
    fn labconfig_xml(&self) -> String {
        if !self.bypass_hardware_checks {
            return String::new();
        }
        let commands: String = LABCONFIG_BYPASSES
            .iter()
            .enumerate()
            .map(|(i, value)| {
                format!(
                    "\n        <RunSynchronousCommand wcm:action=\"add\"><Order>{}</Order>\
                     <Path>reg.exe add HKLM\\SYSTEM\\Setup\\LabConfig /v {value} /t REG_DWORD /d 1 /f</Path>\
                     </RunSynchronousCommand>",
                    i + 1
                )
            })
            .collect();
        format!(
            "\n      <!-- No TPM / Secure Boot on this host; unsupported configuration. -->\
             \n      <RunSynchronous>{commands}\n      </RunSynchronous>"
        )
    }

    /// Renders `autounattend.xml` for x64 UEFI installs on disk 0.
    pub fn autounattend_xml(&self) -> String {
        const COMPONENT: &str = r#"processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS""#;
        let locale = "<InputLocale>en-US</InputLocale><SystemLocale>en-US</SystemLocale>\
                      <UILanguage>en-US</UILanguage><UserLocale>en-US</UserLocale>";
        format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<!-- Generated by A-VM. Contains no product key. -->
<unattend xmlns="urn:schemas-microsoft-com:unattend" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State">
  <settings pass="windowsPE">
    <component name="Microsoft-Windows-International-Core-WinPE" {COMPONENT}>
      <SetupUILanguage><UILanguage>en-US</UILanguage></SetupUILanguage>
      {locale}
    </component>
    <component name="Microsoft-Windows-Setup" {COMPONENT}>
      <DiskConfiguration>
        <Disk wcm:action="add">
          <DiskID>0</DiskID>
          <WillWipeDisk>true</WillWipeDisk>
          <CreatePartitions>
            <CreatePartition wcm:action="add"><Order>1</Order><Type>EFI</Type><Size>300</Size></CreatePartition>
            <CreatePartition wcm:action="add"><Order>2</Order><Type>MSR</Type><Size>16</Size></CreatePartition>
            <CreatePartition wcm:action="add"><Order>3</Order><Type>Primary</Type><Extend>true</Extend></CreatePartition>
          </CreatePartitions>
          <ModifyPartitions>
            <ModifyPartition wcm:action="add"><Order>1</Order><PartitionID>1</PartitionID><Format>FAT32</Format><Label>System</Label></ModifyPartition>
            <ModifyPartition wcm:action="add"><Order>2</Order><PartitionID>2</PartitionID></ModifyPartition>
            <ModifyPartition wcm:action="add"><Order>3</Order><PartitionID>3</PartitionID><Format>NTFS</Format><Label>Windows</Label><Letter>C</Letter></ModifyPartition>
          </ModifyPartitions>
        </Disk>
      </DiskConfiguration>
      <ImageInstall>
        <OSImage>
          <InstallFrom>
            <MetaData wcm:action="add"><Key>/IMAGE/NAME</Key><Value>{image}</Value></MetaData>
          </InstallFrom>
          <InstallTo><DiskID>0</DiskID><PartitionID>3</PartitionID></InstallTo>
        </OSImage>
      </ImageInstall>{labconfig}
      <UserData>
        <AcceptEula>true</AcceptEula>
        <!-- Empty key: install unactivated; never show the key dialog. -->
        <ProductKey><Key></Key><WillShowUI>Never</WillShowUI></ProductKey>
      </UserData>
    </component>
  </settings>
  <settings pass="specialize">
    <component name="Microsoft-Windows-Shell-Setup" {COMPONENT}>
      <ComputerName>{computer}</ComputerName>
      <TimeZone>UTC</TimeZone>
    </component>
    <component name="Microsoft-Windows-Deployment" {COMPONENT}>
      <RunSynchronous>
        <RunSynchronousCommand wcm:action="add">
          <Order>1</Order>
          <Description>Test VMs: no automatic device encryption</Description>
          <Path>reg.exe add HKLM\SYSTEM\CurrentControlSet\Control\BitLocker /v PreventDeviceEncryption /t REG_DWORD /d 1 /f</Path>
        </RunSynchronousCommand>
        <RunSynchronousCommand wcm:action="add">
          <Order>2</Order>
          <Description>Test VMs: no automatic Windows Update (set before first logon so it cannot compete with the OpenSSH download)</Description>
          <Path>reg.exe add HKLM\SOFTWARE\Policies\Microsoft\Windows\WindowsUpdate\AU /v NoAutoUpdate /t REG_DWORD /d 1 /f</Path>
        </RunSynchronousCommand>
      </RunSynchronous>
    </component>
  </settings>
  <settings pass="oobeSystem">
    <component name="Microsoft-Windows-International-Core" {COMPONENT}>
      {locale}
    </component>
    <component name="Microsoft-Windows-Shell-Setup" {COMPONENT}>
      <OOBE>
        <HideEULAPage>true</HideEULAPage>
        <HideOEMRegistrationScreen>true</HideOEMRegistrationScreen>
        <HideOnlineAccountScreens>true</HideOnlineAccountScreens>
        <HideWirelessSetupInOOBE>true</HideWirelessSetupInOOBE>
        <ProtectYourPC>3</ProtectYourPC>
      </OOBE>
      <UserAccounts>
        <LocalAccounts>
          <LocalAccount wcm:action="add">
            <Name>{user}</Name>
            <Group>Administrators</Group>
            <Password><Value>{password}</Value><PlainText>true</PlainText></Password>
          </LocalAccount>
        </LocalAccounts>
      </UserAccounts>
      <AutoLogon>
        <Username>{user}</Username>
        <Enabled>true</Enabled>
        <LogonCount>1</LogonCount>
        <Password><Value>{password}</Value><PlainText>true</PlainText></Password>
      </AutoLogon>
      <FirstLogonCommands>
        <SynchronousCommand wcm:action="add">
          <Order>1</Order>
          <Description>A-VM guest setup</Description>
          <CommandLine>{bootstrap}</CommandLine>
          <RequiresUserInput>false</RequiresUserInput>
        </SynchronousCommand>
      </FirstLogonCommands>
    </component>
  </settings>
</unattend>
"#,
            image = self.image_name,
            computer = self.computer_name,
            user = self.admin_user,
            password = self.admin_password,
            bootstrap = self.bootstrap_command(),
            labconfig = self.labconfig_xml(),
        )
    }
}

/// Validates `unattend` and writes `autounattend.xml` and `setup.ps1` into
/// `dir`. Exposed as-is with QEMU `vvfat` (label [`SETUP_VOLUME_LABEL`]) the
/// folder needs no image tool on the host. Returns both file paths.
pub fn write_setup_files(
    unattend: &WindowsUnattend,
    dir: &Path,
) -> Result<(PathBuf, PathBuf), String> {
    unattend.validate().map_err(|e| e.to_string())?;
    let xml = dir.join("autounattend.xml");
    let script = dir.join("setup.ps1");
    std::fs::write(&xml, unattend.autounattend_xml()).map_err(|e| e.to_string())?;
    // CRLF line endings for Windows PowerShell 5.1.
    std::fs::write(&script, unattend.setup_script().replace('\n', "\r\n"))
        .map_err(|e| e.to_string())?;
    Ok((xml, script))
}

/// The `LabConfig` values for an interactive install from the user's ISO.
/// Beyond the template build's three, the CPU and storage checks are
/// skipped too: the user picks the disk size and QEMU's CPU model.
const INTERACTIVE_BYPASSES: [&str; 5] = [
    "BypassTPMCheck",
    "BypassSecureBootCheck",
    "BypassRAMCheck",
    "BypassCPUCheck",
    "BypassStorageCheck",
];

/// `autounattend.xml` for an **interactive** Windows 11 installation from the
/// user's own ISO on a VM without TPM and Secure Boot (ADR-0010: WHPX has
/// neither). It answers nothing the user would see:
/// - Windows PE: the `LabConfig` keys, so Setup's hardware check passes;
/// - specialize: `BypassNRO`, so the out-of-box experience offers a local
///   account without internet.
///
/// Every page of Setup stays interactive. The result is not a
/// Microsoft-supported Windows 11 configuration.
pub fn hardware_bypass_xml() -> String {
    const COMPONENT: &str = r#"processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS""#;
    let labconfig: String = INTERACTIVE_BYPASSES
        .iter()
        .enumerate()
        .map(|(i, value)| {
            format!(
                "\n        <RunSynchronousCommand wcm:action=\"add\"><Order>{}</Order>\
                 <Path>reg.exe add HKLM\\SYSTEM\\Setup\\LabConfig /v {value} /t REG_DWORD /d 1 /f</Path>\
                 </RunSynchronousCommand>",
                i + 1
            )
        })
        .collect();
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<!-- Generated by A-VM for an interactive install (no TPM / Secure Boot on this host; unsupported configuration). -->
<unattend xmlns="urn:schemas-microsoft-com:unattend" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State">
  <settings pass="windowsPE">
    <component name="Microsoft-Windows-Setup" {COMPONENT}>
      <RunSynchronous>{labconfig}
      </RunSynchronous>
    </component>
  </settings>
  <settings pass="specialize">
    <component name="Microsoft-Windows-Deployment" {COMPONENT}>
      <RunSynchronous>
        <RunSynchronousCommand wcm:action="add"><Order>1</Order><Path>reg.exe add HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\OOBE /v BypassNRO /t REG_DWORD /d 1 /f</Path></RunSynchronousCommand>
      </RunSynchronous>
    </component>
  </settings>
</unattend>
"#
    )
}

/// Writes [`hardware_bypass_xml`] as `autounattend.xml` into `dir`, for a
/// `vvfat` volume labelled [`SETUP_VOLUME_LABEL`].
pub fn write_hardware_bypass(dir: &Path) -> Result<PathBuf, String> {
    let xml = dir.join("autounattend.xml");
    std::fs::write(&xml, hardware_bypass_xml().replace('\n', "\r\n")).map_err(|e| e.to_string())?;
    Ok(xml)
}

/// Extracts the SSH host public key reported on COM1, if present and valid.
pub fn parse_host_key(serial_log: &str) -> Option<String> {
    serial_log.lines().rev().find_map(|line| {
        let start = line.find(HOSTKEY_PREFIX)?;
        let key = line[start + HOSTKEY_PREFIX.len()..].trim();
        let parts: Vec<&str> = key.split(' ').collect();
        let valid = parts.len() >= 2
            && parts[0] == "ssh-ed25519"
            && all(parts[1], |c| c.is_ascii_alphanumeric() || "+/=".contains(c));
        valid.then(|| format!("{} {}", parts[0], parts[1]))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::base64_decode;

    fn unattend() -> WindowsUnattend {
        WindowsUnattend {
            image_name: "Windows 11 Pro".into(),
            computer_name: "AVM-WIN11".into(),
            admin_user: "avm".into(),
            admin_password: "Avm-0123456789abcdef".into(),
            authorized_key: "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIA client@avm".into(),
            ready_marker: "avm-ready-123".into(),
            bypass_hardware_checks: false,
        }
    }

    #[test]
    fn openssh_pin_matches_the_manifest() {
        let manifest: serde_json::Value =
            serde_json::from_str(include_str!("../../../poc/openssh-windows.json")).unwrap();
        assert_eq!(manifest["file"], OPENSSH_MSI_FILE);
        assert_eq!(manifest["sha512"], OPENSSH_MSI_SHA512);
        let url = manifest["url"].as_str().unwrap();
        assert!(url.ends_with(&format!("/{OPENSSH_MSI_FILE}")), "{url}");
    }

    #[test]
    fn guest_tools_dir_per_platform() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| std::ffi::OsString::from(*v))
            }
        };
        assert_eq!(
            default_guest_tools_dir(&env(&[("AVM_GUEST_TOOLS_DIR", "/x/tools")])),
            Some(PathBuf::from("/x/tools"))
        );
        if cfg!(windows) {
            assert_eq!(
                default_guest_tools_dir(&env(&[("LOCALAPPDATA", "C:\\L")])),
                Some(PathBuf::from("C:\\L\\a-vm\\guest-tools"))
            );
        } else {
            assert_eq!(
                default_guest_tools_dir(&env(&[("HOME", "/h")])),
                Some(PathBuf::from("/h/.cache/a-vm/guest-tools"))
            );
            assert_eq!(
                default_guest_tools_dir(&env(&[("HOME", "/h"), ("XDG_CACHE_HOME", "/c")])),
                Some(PathBuf::from("/c/a-vm/guest-tools"))
            );
        }
    }

    #[test]
    fn setup_installs_openssh_from_the_volume_before_windows_update() {
        let script = unattend().setup_script();
        let msi = script.find(OPENSSH_MSI_ON_VOLUME).unwrap();
        let wu = script.find("Add-WindowsCapability").unwrap();
        assert!(msi < wu);
        assert!(script.contains("msiexec.exe"));
    }

    #[test]
    fn a_vm_from_the_template_does_not_log_in_by_itself() {
        // The answer file needs one automatic login for this script; Windows
        // would do another one at the first start of every VM.
        assert!(unattend().autounattend_xml().contains("<AutoLogon>"));
        let script = unattend().setup_script();
        let off = script
            .find("-Name AutoAdminLogon -Value '0'")
            .expect("the automatic login is turned off");
        assert!(script.contains("-Name AutoLogonCount"));
        assert!(off < script.find("Send-Com1 'avm-ready-123'").unwrap());
    }

    #[test]
    fn labconfig_bypass_only_when_requested() {
        let xml = unattend().autounattend_xml();
        assert!(!xml.contains("LabConfig"));

        let mut u = unattend();
        u.bypass_hardware_checks = true;
        let xml = u.autounattend_xml();
        let pe = &xml[xml.find(r#"<settings pass="windowsPE">"#).unwrap()
            ..xml.find(r#"<settings pass="specialize">"#).unwrap()];
        for value in ["BypassTPMCheck", "BypassSecureBootCheck", "BypassRAMCheck"] {
            assert!(
                pe.contains(&format!(
                    r"reg.exe add HKLM\SYSTEM\Setup\LabConfig /v {value} /t REG_DWORD /d 1 /f"
                )),
                "{value} missing from the windowsPE pass"
            );
        }
        // RunSynchronous sits between ImageInstall and UserData (schema order).
        let run = pe.find("<RunSynchronous>").unwrap();
        assert!(pe.find("</ImageInstall>").unwrap() < run && run < pe.find("<UserData>").unwrap());
        assert_eq!(xml.matches("<settings pass=").count(), 3);
    }

    #[test]
    fn writes_setup_files_for_vvfat() {
        let dir = std::env::temp_dir().join(format!("avm-setup-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (xml, script) = write_setup_files(&unattend(), &dir).unwrap();
        assert!(std::fs::read_to_string(&xml).unwrap().contains("<unattend"));
        let ps = std::fs::read_to_string(&script).unwrap();
        assert!(ps.contains("\r\n") && !ps.replace("\r\n", "").contains('\n'));
        // Every line ends in exactly one CR: a backtick continuation must
        // be followed by the line break, or PowerShell runs the next line
        // as its own command (a checkout with CRLF gave `\r\r\n`).
        assert!(!ps.contains("\r\r"));
        assert!(ps.contains("`\r\n"));
        let mut bad = unattend();
        bad.computer_name = "BAD NAME".into();
        assert!(write_setup_files(&bad, &dir).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_interactive_answer_file_only_skips_checks() {
        let xml = hardware_bypass_xml();
        for value in INTERACTIVE_BYPASSES {
            assert!(
                xml.contains(&format!("/v {value} /t REG_DWORD /d 1")),
                "{value}"
            );
        }
        assert!(xml.contains("OOBE /v BypassNRO"));
        // Nothing that answers a page of Setup: no image, disk, account or key.
        for answered in [
            "ImageInstall",
            "DiskConfiguration",
            "UserAccounts",
            "ProductKey",
            "AutoLogon",
            "oobeSystem",
        ] {
            assert!(!xml.contains(answered), "{answered}");
        }
        assert_eq!(xml.matches("<settings ").count(), 2);
    }

    #[test]
    fn renders_answer_file() {
        let u = unattend();
        u.validate().unwrap();
        let xml = u.autounattend_xml();
        assert!(xml.contains("<Value>Windows 11 Pro</Value>"));
        assert!(xml.contains("<ComputerName>AVM-WIN11</ComputerName>"));
        assert!(xml.contains("<Name>avm</Name>"));
        assert!(xml.contains("PreventDeviceEncryption"));
        let specialize = &xml[xml.find(r#"<settings pass="specialize">"#).unwrap()
            ..xml.find(r#"<settings pass="oobeSystem">"#).unwrap()];
        assert!(specialize.contains(r"WindowsUpdate\AU /v NoAutoUpdate /t REG_DWORD /d 1"));
        assert!(
            xml.contains("<ProductKey><Key></Key><WillShowUI>Never</WillShowUI></ProductKey>"),
            "A-VM must not embed product keys"
        );
        assert_eq!(
            xml.matches("<Key>").count(),
            2,
            "empty product key + image metadata key"
        );
        assert_eq!(xml.matches("<settings pass=").count(), 3);
    }

    #[test]
    fn bootstrap_fits_command_line_limit_and_decodes() {
        let cmd = unattend().bootstrap_command();
        assert!(cmd.len() < 1024, "FirstLogonCommands CommandLine limit");
        let b64 = cmd.rsplit(' ').next().unwrap();
        let bytes = base64_decode(b64).unwrap();
        let utf16: Vec<u16> = bytes
            .chunks(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let script = String::from_utf16(&utf16).unwrap();
        assert!(script.contains("-FileSystemLabel 'AVMSETUP'"));
        assert!(script.contains(":\\setup.ps1"));
    }

    #[test]
    fn fills_setup_script_placeholders() {
        let script = unattend().setup_script();
        assert!(!script.contains("{{"));
        assert!(script.contains("'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIA client@avm'"));
        assert!(script.contains("Send-Com1 'avm-ready-123'"));
        assert!(script.contains("PasswordAuthentication no"));
        assert!(
            script.contains("-Profile Any"),
            "SSH must be reachable on Public networks"
        );
        assert!(script.contains("NoAutoUpdate"));
        // Native images are compiled before the template is reported ready.
        let ngen = script.find("executeQueuedItems").unwrap();
        assert!(ngen < script.find("avm-ready-123").unwrap());
    }

    #[test]
    fn rejects_injection_into_xml_or_powershell() {
        let mut u = unattend();
        u.image_name = "Pro</Value><x>".into();
        assert_eq!(
            u.validate(),
            Err(InvalidValue {
                field: "image_name"
            })
        );
        let mut u = unattend();
        u.authorized_key = "ssh-ed25519 AAAA x'; Remove-Item C:\\ -Recurse; '".into();
        assert!(u.validate().is_err());
        let mut u = unattend();
        u.admin_password = "short".into();
        assert!(u.validate().is_err());
        let mut u = unattend();
        u.admin_password = "aaaaaaaaaaaa<&>".into();
        assert!(u.validate().is_err());
        let mut u = unattend();
        u.computer_name = "THIS-NAME-IS-TOO-LONG".into();
        assert!(u.validate().is_err());
    }

    #[test]
    fn parses_host_key_from_serial_log() {
        let log = "noise\r\navm-setup: start\r\navm-hostkey ssh-ed25519 AAAAC3Nza+/= avm-win11\\avm@AVM\r\n";
        assert_eq!(
            parse_host_key(log).as_deref(),
            Some("ssh-ed25519 AAAAC3Nza+/=")
        );
        assert_eq!(parse_host_key("avm-hostkey ssh-rsa AAAA"), None);
        assert_eq!(parse_host_key("nothing here"), None);
    }
}
