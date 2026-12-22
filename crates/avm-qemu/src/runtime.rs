// SPDX-License-Identifier: Apache-2.0

//! Resolution and validation of the QEMU runtime.
//!
//! [`resolve_runtime`] checks one directory. Which directory to use, and the
//! manifest check of managed runtimes (ADR-0002), is in [`crate::select`].
//! [`RuntimeSource`] records where the directory came from.

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::process::run_probe;
use crate::version::{MIN_QEMU_VERSION, QemuVersion};

const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Where the runtime directory setting came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeSource {
    /// Given on the command line.
    CommandLine,
    /// Read from the `AVM_QEMU_DIR` environment variable.
    Environment,
    /// The only runtime installed in the managed runtime root.
    ManagedRoot,
    /// The directory of `qemu-system-x86_64` found on `PATH`.
    SearchPath,
    /// Chosen with the runtime manager (`avm runtime select`).
    Selected,
}

impl RuntimeSource {
    pub fn as_str(self) -> &'static str {
        match self {
            RuntimeSource::CommandLine => "command-line",
            RuntimeSource::Environment => "environment",
            RuntimeSource::ManagedRoot => "managed-root",
            RuntimeSource::SearchPath => "search-path",
            RuntimeSource::Selected => "selected",
        }
    }
}

/// A validated QEMU runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QemuRuntime {
    pub source: RuntimeSource,
    pub dir: PathBuf,
    pub system_x86_64: PathBuf,
    pub img: PathBuf,
    pub version: QemuVersion,
    pub img_version: QemuVersion,
    /// Non-fatal observations (e.g. version mismatch between tools).
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimeError {
    DirectoryNotFound(PathBuf),
    BinaryNotFound(PathBuf),
    ProbeFailed {
        binary: PathBuf,
        message: String,
    },
    UnparsableVersion {
        binary: PathBuf,
        output: String,
    },
    VersionTooOld {
        binary: PathBuf,
        found: QemuVersion,
        minimum: QemuVersion,
    },
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RuntimeError::DirectoryNotFound(dir) => {
                write!(f, "QEMU runtime directory not found: {}", dir.display())
            }
            RuntimeError::BinaryNotFound(path) => {
                write!(f, "required QEMU binary not found: {}", path.display())
            }
            RuntimeError::ProbeFailed { binary, message } => {
                write!(f, "probing {} failed: {message}", binary.display())
            }
            RuntimeError::UnparsableVersion { binary, output } => write!(
                f,
                "could not parse version of {} from output: {:?}",
                binary.display(),
                output.lines().next().unwrap_or("")
            ),
            RuntimeError::VersionTooOld {
                binary,
                found,
                minimum,
            } => write!(
                f,
                "{} is version {found}, minimum supported is {minimum}",
                binary.display()
            ),
        }
    }
}

impl std::error::Error for RuntimeError {}

/// Platform-specific executable file name (adds `.exe` on Windows).
pub fn executable_name(stem: &str) -> String {
    format!("{stem}{}", std::env::consts::EXE_SUFFIX)
}

/// Resolves `qemu-system-x86_64` and `qemu-img` in `dir` and validates their
/// versions. Does not search `PATH`.
pub fn resolve_runtime(dir: &Path, source: RuntimeSource) -> Result<QemuRuntime, RuntimeError> {
    if !dir.is_dir() {
        return Err(RuntimeError::DirectoryNotFound(dir.to_path_buf()));
    }
    let dir = dir
        .canonicalize()
        .map_err(|_| RuntimeError::DirectoryNotFound(dir.to_path_buf()))?;

    let system_x86_64 = require_file(&dir, "qemu-system-x86_64")?;
    let img = require_file(&dir, "qemu-img")?;

    let version = probe_version(&system_x86_64)?;
    let img_version = probe_version(&img)?;

    let mut notes = Vec::new();
    if version != img_version {
        notes.push(format!(
            "qemu-system-x86_64 ({version}) and qemu-img ({img_version}) versions differ"
        ));
    }

    Ok(QemuRuntime {
        source,
        dir,
        system_x86_64,
        img,
        version,
        img_version,
        notes,
    })
}

fn require_file(dir: &Path, stem: &str) -> Result<PathBuf, RuntimeError> {
    let path = dir.join(executable_name(stem));
    if path.is_file() {
        Ok(path)
    } else {
        Err(RuntimeError::BinaryNotFound(path))
    }
}

fn probe_version(binary: &Path) -> Result<QemuVersion, RuntimeError> {
    let out = run_probe(binary, &["--version"], PROBE_TIMEOUT).map_err(|message| {
        RuntimeError::ProbeFailed {
            binary: binary.to_path_buf(),
            message,
        }
    })?;
    if !out.success {
        return Err(RuntimeError::ProbeFailed {
            binary: binary.to_path_buf(),
            message: format!("--version exited unsuccessfully: {}", out.stderr.trim()),
        });
    }
    let version = QemuVersion::from_version_output(&out.stdout).ok_or_else(|| {
        RuntimeError::UnparsableVersion {
            binary: binary.to_path_buf(),
            output: out.stdout.clone(),
        }
    })?;
    if version < MIN_QEMU_VERSION {
        return Err(RuntimeError::VersionTooOld {
            binary: binary.to_path_buf(),
            found: version,
            minimum: MIN_QEMU_VERSION,
        });
    }
    Ok(version)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("avm-qemu-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn missing_directory_is_reported() {
        let dir = std::env::temp_dir().join("avm-qemu-test-definitely-missing");
        assert_eq!(
            resolve_runtime(&dir, RuntimeSource::CommandLine),
            Err(RuntimeError::DirectoryNotFound(dir))
        );
    }

    #[test]
    fn missing_binary_is_reported() {
        let dir = scratch_dir("empty");
        let err = resolve_runtime(&dir, RuntimeSource::CommandLine).unwrap_err();
        match err {
            RuntimeError::BinaryNotFound(path) => {
                assert!(path.ends_with(executable_name("qemu-system-x86_64")));
            }
            other => panic!("unexpected error: {other}"),
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn executable_name_matches_platform() {
        if cfg!(windows) {
            assert_eq!(executable_name("qemu-img"), "qemu-img.exe");
        } else {
            assert_eq!(executable_name("qemu-img"), "qemu-img");
        }
    }
}
