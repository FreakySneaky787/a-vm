// SPDX-License-Identifier: Apache-2.0

//! UEFI firmware selection from QEMU firmware descriptors.
//!
//! QEMU distributions describe their firmware builds with JSON descriptors
//! (`docs/interop/firmware.json` in the QEMU source), usually installed in
//! `<prefix>/share/qemu/firmware`. A-VM selects firmware by required features
//! instead of hard-coding file names.

use std::path::{Path, PathBuf};

use serde::Deserialize;

/// A split-flash UEFI firmware build: read-only code plus an NVRAM template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UefiFirmware {
    pub descriptor: PathBuf,
    pub description: String,
    pub code: PathBuf,
    pub code_format: String,
    pub vars_template: PathBuf,
    pub vars_format: String,
    pub features: Vec<String>,
}

impl UefiFirmware {
    pub fn has(&self, feature: &str) -> bool {
        self.features.iter().any(|f| f == feature)
    }

    /// Secure Boot firmware must run with SMM and secure pflash.
    pub fn requires_smm(&self) -> bool {
        self.has("requires-smm")
    }
}

#[derive(Deserialize)]
struct Descriptor {
    #[serde(default)]
    description: String,
    #[serde(rename = "interface-types")]
    interface_types: Vec<String>,
    mapping: Mapping,
    targets: Vec<Target>,
    #[serde(default)]
    features: Vec<String>,
}

#[derive(Deserialize)]
struct Mapping {
    device: String,
    #[serde(default)]
    mode: Option<String>,
    executable: Option<FlashFile>,
    #[serde(rename = "nvram-template")]
    nvram_template: Option<FlashFile>,
}

#[derive(Deserialize)]
struct FlashFile {
    filename: PathBuf,
    format: String,
}

#[derive(Deserialize)]
struct Target {
    architecture: String,
    machines: Vec<String>,
}

fn machine_matches(pattern: &str, machine: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => machine.starts_with(prefix),
        None => pattern == machine,
    }
}

/// Parses one descriptor; returns `None` if it is not a split-flash x86-64
/// UEFI build usable with `machine` (e.g. `pc-q35-10.0`).
pub fn parse_descriptor(path: &Path, json: &str, machine: &str) -> Option<UefiFirmware> {
    let d: Descriptor = serde_json::from_str(json).ok()?;
    if !d.interface_types.iter().any(|t| t == "uefi") || d.mapping.device != "flash" {
        return None;
    }
    if d.mapping.mode.as_deref().unwrap_or("split") != "split" {
        return None;
    }
    let target_ok = d.targets.iter().any(|t| {
        t.architecture == "x86_64" && t.machines.iter().any(|m| machine_matches(m, machine))
    });
    if !target_ok {
        return None;
    }
    let code = d.mapping.executable?;
    let vars = d.mapping.nvram_template?;
    let ok_format = |f: &str| f == "raw" || f == "qcow2";
    if !ok_format(&code.format) || !ok_format(&vars.format) {
        return None;
    }
    Some(UefiFirmware {
        descriptor: path.to_path_buf(),
        description: d.description,
        code: code.filename,
        code_format: code.format,
        vars_template: vars.filename,
        vars_format: vars.format,
        features: d.features,
    })
}

/// Candidate descriptor directories for a runtime whose binaries live in
/// `bin_dir` (e.g. `/usr/bin` → `/usr/share/qemu/firmware`).
pub fn descriptor_dirs(bin_dir: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(prefix) = bin_dir.parent() {
        dirs.push(prefix.join("share").join("qemu").join("firmware"));
    }
    // Windows builds of QEMU keep `share` next to the binaries.
    dirs.push(bin_dir.join("share").join("firmware"));
    dirs
}

/// Descriptors in QEMU for Windows name build-time paths such as
/// `/usr/local/share//edk2-x86_64-code.fd`. The files actually sit in the
/// `share` directory that contains the descriptor's `firmware` directory, so
/// a missing file is looked up there by its file name.
fn relocate(file: &Path, descriptor: &Path) -> PathBuf {
    if file.is_file() {
        return file.to_path_buf();
    }
    let share = descriptor.parent().and_then(Path::parent);
    match (share, file.file_name()) {
        (Some(share), Some(name)) if share.join(name).is_file() => share.join(name),
        _ => file.to_path_buf(),
    }
}

/// Selects the first firmware (descriptor files sorted by name, as QEMU
/// specifies) that has every feature in `required`, none in `excluded`, and
/// whose files exist.
pub fn find_uefi_firmware(
    dirs: &[PathBuf],
    machine: &str,
    required: &[&str],
    excluded: &[&str],
) -> Result<UefiFirmware, String> {
    let mut files: Vec<PathBuf> = dirs
        .iter()
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flat_map(|it| it.filter_map(|e| e.ok()).map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    files.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    for path in files {
        let Ok(json) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Some(mut fw) = parse_descriptor(&path, &json, machine) else {
            continue;
        };
        fw.code = relocate(&fw.code, &path);
        fw.vars_template = relocate(&fw.vars_template, &path);
        if required.iter().all(|f| fw.has(f))
            && !excluded.iter().any(|f| fw.has(f))
            && fw.code.is_file()
            && fw.vars_template.is_file()
        {
            return Ok(fw);
        }
    }
    Err(format!(
        "no UEFI firmware with features {required:?} and without {excluded:?} found in {}",
        dirs.iter()
            .map(|d| d.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    ))
}

/// The UEFI firmware a q35 VM of `runtime` uses. Secure Boot needs a build
/// with enrolled keys; without Secure Boot a build that needs SMM is
/// excluded, because WHPX has no SMM.
pub fn firmware_for(
    runtime: &crate::runtime::QemuRuntime,
    secure_boot: bool,
) -> Result<UefiFirmware, String> {
    let (required, excluded): (&[&str], &[&str]) = if secure_boot {
        (&["secure-boot", "enrolled-keys"], &[])
    } else {
        (&[], &["requires-smm"])
    };
    let machine = format!("pc-q35-{}.{}", runtime.version.major, runtime.version.minor);
    find_uefi_firmware(&descriptor_dirs(&runtime.dir), &machine, required, excluded)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FEDORA_SB: &str = r#"{
        "description": "OVMF with SB+SMM, SB enabled, MS certs enrolled",
        "interface-types": ["uefi"],
        "mapping": {
            "device": "flash", "mode": "split",
            "executable": {"filename": "/usr/share/edk2/ovmf/OVMF_CODE_4M.secboot.qcow2", "format": "qcow2"},
            "nvram-template": {"filename": "/usr/share/edk2/ovmf/OVMF_VARS_4M.secboot.qcow2", "format": "qcow2"}
        },
        "targets": [{"architecture": "x86_64", "machines": ["pc-q35-*"]}],
        "features": ["acpi-s3", "enrolled-keys", "requires-smm", "secure-boot", "verbose-dynamic"],
        "tags": []
    }"#;

    #[test]
    fn parses_secure_boot_descriptor() {
        let fw = parse_descriptor(Path::new("30.json"), FEDORA_SB, "pc-q35-10.0").unwrap();
        assert!(fw.has("secure-boot") && fw.has("enrolled-keys"));
        assert!(fw.requires_smm());
        assert_eq!(fw.code_format, "qcow2");
        assert!(fw.vars_template.ends_with("OVMF_VARS_4M.secboot.qcow2"));
    }

    #[test]
    fn rejects_other_machines_and_architectures() {
        assert!(parse_descriptor(Path::new("x"), FEDORA_SB, "pc-i440fx-10.0").is_none());
        let arm = FEDORA_SB.replace("x86_64", "aarch64");
        assert!(parse_descriptor(Path::new("x"), &arm, "pc-q35-10.0").is_none());
        let stateless = FEDORA_SB.replace(r#""mode": "split""#, r#""mode": "stateless""#);
        assert!(parse_descriptor(Path::new("x"), &stateless, "pc-q35-10.0").is_none());
        assert!(parse_descriptor(Path::new("x"), "not json", "pc-q35-10.0").is_none());
    }

    #[test]
    fn machine_patterns() {
        assert!(machine_matches("pc-q35-*", "pc-q35-11.1"));
        assert!(!machine_matches("pc-q35-*", "pc-i440fx-11.1"));
        assert!(machine_matches("q35", "q35"));
    }

    /// Layout of QEMU for Windows: `share/firmware/*.json` naming
    /// `/usr/local/share//<file>`, files in `share/`.
    #[test]
    fn selects_by_features_and_relocates_windows_paths() {
        let root = std::env::temp_dir().join(format!("avm-fw-{}", std::process::id()));
        let share = root.join("share");
        let fwdir = share.join("firmware");
        std::fs::create_dir_all(&fwdir).unwrap();
        for f in ["secure-code.fd", "code.fd", "vars.fd"] {
            std::fs::write(share.join(f), b"x").unwrap();
        }
        let descriptor = |code: &str, features: &str| {
            format!(
                r#"{{"interface-types": ["uefi"],
                    "mapping": {{"device": "flash",
                        "executable": {{"filename": "/usr/local/share//{code}", "format": "raw"}},
                        "nvram-template": {{"filename": "/usr/local/share//vars.fd", "format": "raw"}}}},
                    "targets": [{{"architecture": "x86_64", "machines": ["pc-q35-*"]}}],
                    "features": [{features}]}}"#
            )
        };
        std::fs::write(
            fwdir.join("50-secure.json"),
            descriptor("secure-code.fd", r#""requires-smm", "secure-boot""#),
        )
        .unwrap();
        std::fs::write(
            fwdir.join("60-plain.json"),
            descriptor("code.fd", r#""acpi-s3""#),
        )
        .unwrap();

        let dirs = descriptor_dirs(&root);
        let secure = find_uefi_firmware(&dirs, "pc-q35-11.1", &["secure-boot"], &[]).unwrap();
        assert_eq!(secure.code, share.join("secure-code.fd"));
        assert_eq!(secure.vars_template, share.join("vars.fd"));
        let plain = find_uefi_firmware(&dirs, "pc-q35-11.1", &[], &["requires-smm"]).unwrap();
        assert_eq!(plain.code, share.join("code.fd"));
        assert!(
            find_uefi_firmware(&dirs, "pc-q35-11.1", &["enrolled-keys"], &[])
                .unwrap_err()
                .contains("enrolled-keys")
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn descriptor_dirs_follow_prefix() {
        let dirs = descriptor_dirs(Path::new("/usr/bin"));
        assert_eq!(dirs[0], PathBuf::from("/usr/share/qemu/firmware"));
    }
}
