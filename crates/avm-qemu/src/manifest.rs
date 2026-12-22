// SPDX-License-Identifier: Apache-2.0

//! Managed QEMU runtime manifest (ADR-0002, R-003).
//!
//! A manifest pins, per platform, one QEMU build: where it came from
//! (URL, installer SHA-512, signature status), its license, and the SHA-512
//! of the code A-VM executes. A runtime installed into A-VM's managed
//! runtime directory is only used after [`verify_runtime`] has checked it
//! against its manifest entry.
//!
//! The *code set* covers every top-level `*.dll` plus the executables A-VM
//! runs. Its digest is the SHA-512 of the sorted lines
//! `"<lowercase file name> <sha512 hex>\n"`, so a modified, missing or
//! additional DLL is detected. Firmware and other data files are not part of
//! the code set (hashing the whole 1.2 GB install takes far too long per use).

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha512};

use crate::image::sha512_file;
use crate::runtime::{QemuRuntime, executable_name};

/// Manifest schema understood by this version of A-VM.
pub const SCHEMA: u32 = 1;

/// The only code-set rule defined so far.
pub const CODE_SET_RULE: &str = "dlls+executables";

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeManifest {
    pub schema: u32,
    pub runtimes: Vec<RuntimeEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeEntry {
    pub id: String,
    /// `<os>-<arch>` as in [`host_platform`], e.g. `windows-x86_64`.
    pub platform: String,
    pub version: String,
    /// Directory name below the managed runtime root.
    pub install_dir_name: String,
    pub source: RuntimeOrigin,
    pub license: String,
    /// SHA-512 of each executable A-VM runs, by file name.
    pub executables: BTreeMap<String, String>,
    pub code_set: CodeSet,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeOrigin {
    pub publisher: String,
    pub url: String,
    pub installer_sha512: String,
    /// The installer's exact size, when pinned: the download's progress
    /// total and its size limit (ADR-0032).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installer_bytes: Option<u64>,
    /// Human-readable signature status as checked when the entry was pinned.
    pub signature: String,
    /// Date the entry was checked (`YYYY-MM-DD`).
    pub checked: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CodeSet {
    pub rule: String,
    pub files: usize,
    pub sha512: String,
}

/// What [`verify_runtime`] confirmed, for reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RuntimeProvenance {
    pub manifest_id: String,
    pub version: String,
    pub source: RuntimeOrigin,
    pub license: String,
    pub verified_executables: Vec<String>,
    pub verified_code_files: usize,
}

/// The platform key of this build, e.g. `windows-x86_64`.
pub fn host_platform() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

fn is_sha512_hex(s: &str) -> bool {
    s.len() == 128 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_safe_name(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('.')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

impl RuntimeManifest {
    /// Parses and validates a manifest.
    pub fn parse(json: &str) -> Result<Self, String> {
        let manifest: RuntimeManifest =
            serde_json::from_str(json).map_err(|e| format!("invalid runtime manifest: {e}"))?;
        if manifest.schema != SCHEMA {
            return Err(format!(
                "unsupported runtime manifest schema {} (expected {SCHEMA})",
                manifest.schema
            ));
        }
        for entry in &manifest.runtimes {
            entry
                .validate()
                .map_err(|e| format!("runtime manifest entry {:?}: {e}", entry.id))?;
        }
        Ok(manifest)
    }

    /// The entry for `platform` installed as `install_dir_name`, if any.
    pub fn find(&self, platform: &str, install_dir_name: &str) -> Option<&RuntimeEntry> {
        self.runtimes
            .iter()
            .find(|e| e.platform == platform && e.install_dir_name == install_dir_name)
    }
}

impl RuntimeEntry {
    fn validate(&self) -> Result<(), String> {
        if !is_safe_name(&self.id) || !is_safe_name(&self.install_dir_name) {
            return Err("id and install_dir_name must be simple names".into());
        }
        let exe_suffix = match self.platform.as_str() {
            "windows-x86_64" => ".exe",
            "linux-x86_64" => "",
            other => return Err(format!("unsupported platform {other:?}")),
        };
        if !self.source.url.starts_with("https://") {
            return Err("source URL must use https".into());
        }
        if !is_sha512_hex(&self.source.installer_sha512) || !is_sha512_hex(&self.code_set.sha512) {
            return Err("SHA-512 values must be 128 lowercase hex digits".into());
        }
        if self.code_set.rule != CODE_SET_RULE {
            return Err(format!("unknown code set rule {:?}", self.code_set.rule));
        }
        for required in ["qemu-system-x86_64", "qemu-img"] {
            if !self
                .executables
                .contains_key(&format!("{required}{exe_suffix}"))
            {
                return Err(format!("executables must include {required}{exe_suffix}"));
            }
        }
        for (name, hash) in &self.executables {
            if !is_safe_name(name) || !is_sha512_hex(hash) {
                return Err(format!("invalid executable entry {name:?}"));
            }
        }
        Ok(())
    }
}

/// Computes the code-set digest of `dir`: all top-level `*.dll` files plus
/// `executables`. Returns the number of files and the hex digest.
pub fn code_set_digest<'a>(
    dir: &Path,
    executables: impl IntoIterator<Item = &'a str>,
) -> Result<(usize, String), String> {
    let mut names: Vec<String> = Vec::new();
    let entries =
        std::fs::read_dir(dir).map_err(|e| format!("cannot list {}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_file = entry.file_type().map(|t| t.is_file()).unwrap_or(false);
        if is_file && name.to_ascii_lowercase().ends_with(".dll") {
            names.push(name);
        }
    }
    for exe in executables {
        if !names.iter().any(|n| n.eq_ignore_ascii_case(exe)) {
            names.push(exe.to_owned());
        }
    }

    let mut lines: Vec<String> = Vec::with_capacity(names.len());
    for name in &names {
        let path = dir.join(name);
        let hash =
            sha512_file(&path).map_err(|e| format!("cannot hash {}: {e}", path.display()))?;
        lines.push(format!("{} {hash}\n", name.to_ascii_lowercase()));
    }
    lines.sort();
    let mut hasher = Sha512::new();
    for line in &lines {
        hasher.update(line.as_bytes());
    }
    let digest: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Ok((lines.len(), digest))
}

/// Checks `runtime` against `entry`: the installed files (see
/// [`verify_install`]) and the version reported by the binaries. Any
/// difference is an error; the runtime must not be used then.
pub fn verify_runtime(
    runtime: &QemuRuntime,
    entry: &RuntimeEntry,
) -> Result<RuntimeProvenance, String> {
    let provenance = verify_install(&runtime.dir, entry)?;
    check_version(runtime, entry)?;
    Ok(provenance)
}

/// Checks that the versions reported by the runtime's binaries match `entry`.
pub fn check_version(runtime: &QemuRuntime, entry: &RuntimeEntry) -> Result<(), String> {
    let found = runtime.version.to_string();
    let img = runtime.img_version.to_string();
    if found != entry.version || img != entry.version {
        return Err(format!(
            "runtime version {found} (qemu-img {img}) does not match manifest {} ({})",
            entry.id, entry.version
        ));
    }
    Ok(())
}

/// Checks the files in `dir` against `entry` **without executing anything**:
/// each listed executable's SHA-512 and the code-set digest. Call this before
/// running any binary from a managed runtime directory.
pub fn verify_install(dir: &Path, entry: &RuntimeEntry) -> Result<RuntimeProvenance, String> {
    for exe in ["qemu-system-x86_64", "qemu-img"] {
        if !entry.executables.contains_key(&executable_name(exe)) {
            return Err(format!(
                "manifest {} does not list {} for this platform",
                entry.id,
                executable_name(exe)
            ));
        }
    }
    for (name, expected) in &entry.executables {
        let path = dir.join(name);
        let actual =
            sha512_file(&path).map_err(|e| format!("cannot hash {}: {e}", path.display()))?;
        if &actual != expected {
            return Err(format!(
                "{} does not match manifest {}: SHA-512 {actual}",
                path.display(),
                entry.id
            ));
        }
    }
    let (files, digest) = code_set_digest(dir, entry.executables.keys().map(String::as_str))?;
    if files != entry.code_set.files || digest != entry.code_set.sha512 {
        return Err(format!(
            "code set of {} does not match manifest {} ({files} files, expected {}; \
             a DLL was added, removed or modified)",
            dir.display(),
            entry.id,
            entry.code_set.files
        ));
    }
    Ok(RuntimeProvenance {
        manifest_id: entry.id.clone(),
        version: entry.version.clone(),
        source: entry.source.clone(),
        license: entry.license.clone(),
        verified_executables: entry.executables.keys().cloned().collect(),
        verified_code_files: files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::RuntimeSource;
    use crate::version::QemuVersion;

    const PINNED: &str = include_str!("../../../poc/qemu-runtime.json");

    fn hex(data: &[u8]) -> String {
        Sha512::digest(data)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    struct TempDir(std::path::PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("avm-manifest-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
        fn write(&self, name: &str, data: &[u8]) {
            std::fs::write(self.0.join(name), data).unwrap();
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A fake runtime with two DLLs, the two executables and a data file.
    fn fake_install(tag: &str) -> (TempDir, RuntimeEntry, QemuRuntime) {
        let dir = TempDir::new(tag);
        let sys = executable_name("qemu-system-x86_64");
        let img = executable_name("qemu-img");
        dir.write("A.dll", b"a");
        dir.write("libz.DLL", b"z");
        dir.write(&sys, b"sys");
        dir.write(&img, b"img");
        dir.write("bios.bin", b"firmware is not code-set");
        dir.write("qemu-uninstall.exe", b"not run by A-VM");

        let mut lines = [
            format!("a.dll {}\n", hex(b"a")),
            format!("libz.dll {}\n", hex(b"z")),
            format!("{} {}\n", sys.to_ascii_lowercase(), hex(b"sys")),
            format!("{} {}\n", img.to_ascii_lowercase(), hex(b"img")),
        ];
        lines.sort();
        let code_digest = hex(lines.concat().as_bytes());

        let entry = RuntimeEntry {
            id: "test-runtime".into(),
            platform: host_platform(),
            version: "11.1.0".into(),
            install_dir_name: "qemu-test".into(),
            source: RuntimeOrigin {
                publisher: "test".into(),
                url: "https://example.invalid/qemu.exe".into(),
                installer_sha512: hex(b"installer"),
                installer_bytes: None,
                signature: "none".into(),
                checked: "2026-12-09".into(),
            },
            license: "GPL-2.0-only".into(),
            executables: [(sys.clone(), hex(b"sys")), (img.clone(), hex(b"img"))]
                .into_iter()
                .collect(),
            code_set: CodeSet {
                rule: CODE_SET_RULE.into(),
                files: 4,
                sha512: code_digest,
            },
        };
        let version = QemuVersion {
            major: 11,
            minor: 1,
            patch: 0,
        };
        let runtime = QemuRuntime {
            source: RuntimeSource::CommandLine,
            dir: dir.0.clone(),
            system_x86_64: dir.0.join(&sys),
            img: dir.0.join(&img),
            version,
            img_version: version,
            notes: Vec::new(),
        };
        (dir, entry, runtime)
    }

    #[test]
    fn pinned_manifest_is_valid() {
        let manifest = RuntimeManifest::parse(PINNED).unwrap();
        let entry = manifest.find("windows-x86_64", "qemu-11.1.0").unwrap();
        assert_eq!(entry.version, "11.1.0");
        assert!(entry.license.contains("GPL-2.0-only"));
        assert!(manifest.find("windows-x86_64", "qemu-9.0.0").is_none());
    }

    #[test]
    fn rejects_invalid_manifests() {
        let ok: serde_json::Value = serde_json::from_str(PINNED).unwrap();
        let cases: [(&str, serde_json::Value); 5] = [
            ("/schema", 2.into()),
            (
                "/runtimes/0/source/url",
                "http://qemu.weilnetz.de/x.exe".into(),
            ),
            ("/runtimes/0/code_set/sha512", "ABC".into()),
            ("/runtimes/0/install_dir_name", "../evil".into()),
            ("/runtimes/0/platform", "plan9-mips".into()),
        ];
        for (pointer, bad) in cases {
            let mut v = ok.clone();
            *v.pointer_mut(pointer).unwrap() = bad;
            assert!(
                RuntimeManifest::parse(&v.to_string()).is_err(),
                "{pointer} accepted"
            );
        }
        let mut v = ok.clone();
        v["runtimes"][0]["executables"]
            .as_object_mut()
            .unwrap()
            .remove("qemu-img.exe");
        assert!(RuntimeManifest::parse(&v.to_string()).is_err());
        let mut v = ok;
        v["runtimes"][0]["unexpected"] = true.into();
        assert!(RuntimeManifest::parse(&v.to_string()).is_err());
    }

    #[test]
    fn verifies_an_intact_install() {
        let (_dir, entry, runtime) = fake_install("ok");
        let provenance = verify_runtime(&runtime, &entry).unwrap();
        assert_eq!(provenance.verified_code_files, 4);
        assert_eq!(provenance.manifest_id, "test-runtime");
    }

    #[test]
    fn detects_modified_executable() {
        let (dir, entry, runtime) = fake_install("exe");
        dir.write(&executable_name("qemu-img"), b"tampered");
        let err = verify_runtime(&runtime, &entry).unwrap_err();
        assert!(err.contains("does not match manifest"), "{err}");
    }

    #[test]
    fn detects_added_or_modified_dll() {
        let (dir, entry, runtime) = fake_install("dll-add");
        dir.write("planted.dll", b"evil");
        let err = verify_runtime(&runtime, &entry).unwrap_err();
        assert!(err.contains("5 files, expected 4"), "{err}");

        let (dir, entry, runtime) = fake_install("dll-mod");
        dir.write("A.dll", b"changed");
        assert!(verify_runtime(&runtime, &entry).is_err());
    }

    #[test]
    fn data_files_and_other_executables_are_not_checked() {
        let (dir, entry, runtime) = fake_install("data");
        dir.write("bios.bin", b"different firmware");
        dir.write("qemu-uninstall.exe", b"regenerated by the installer");
        assert!(verify_runtime(&runtime, &entry).is_ok());
    }

    #[test]
    fn rejects_version_mismatch() {
        let (_dir, mut entry, runtime) = fake_install("ver");
        entry.version = "11.2.0".into();
        let err = verify_runtime(&runtime, &entry).unwrap_err();
        assert!(err.contains("does not match manifest"), "{err}");
    }
}
