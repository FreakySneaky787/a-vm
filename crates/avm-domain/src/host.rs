// SPDX-License-Identifier: Apache-2.0

//! Host operating system and CPU architecture detection.

use std::fmt;

/// Host operating systems A-VM targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostOs {
    Linux,
    Windows,
}

impl HostOs {
    pub fn as_str(self) -> &'static str {
        match self {
            HostOs::Linux => "linux",
            HostOs::Windows => "windows",
        }
    }
}

impl fmt::Display for HostOs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Host CPU architectures A-VM supports.
///
/// Only x86-64 is supported until that path is proven (see `docs/DEVELOPMENT.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostArch {
    X86_64,
}

impl HostArch {
    pub fn as_str(self) -> &'static str {
        match self {
            HostArch::X86_64 => "x86_64",
        }
    }
}

impl fmt::Display for HostArch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Detected host platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostInfo {
    pub os: HostOs,
    pub arch: HostArch,
}

/// The host platform is not (yet) supported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostError {
    UnsupportedOs(String),
    UnsupportedArch(String),
}

impl fmt::Display for HostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HostError::UnsupportedOs(os) => {
                write!(f, "unsupported host OS '{os}' (supported: linux, windows)")
            }
            HostError::UnsupportedArch(arch) => {
                write!(
                    f,
                    "unsupported host architecture '{arch}' (supported: x86_64)"
                )
            }
        }
    }
}

impl std::error::Error for HostError {}

impl HostInfo {
    /// Detects the platform this binary was compiled for and runs on.
    pub fn detect() -> Result<Self, HostError> {
        Self::from_identifiers(std::env::consts::OS, std::env::consts::ARCH)
    }

    /// Maps Rust platform identifiers (`std::env::consts`) to A-VM types.
    pub fn from_identifiers(os: &str, arch: &str) -> Result<Self, HostError> {
        let os = match os {
            "linux" => HostOs::Linux,
            "windows" => HostOs::Windows,
            other => return Err(HostError::UnsupportedOs(other.to_owned())),
        };
        let arch = match arch {
            "x86_64" => HostArch::X86_64,
            other => return Err(HostError::UnsupportedArch(other.to_owned())),
        };
        Ok(HostInfo { os, arch })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_supported_platforms() {
        assert_eq!(
            HostInfo::from_identifiers("linux", "x86_64"),
            Ok(HostInfo {
                os: HostOs::Linux,
                arch: HostArch::X86_64
            })
        );
        assert_eq!(
            HostInfo::from_identifiers("windows", "x86_64"),
            Ok(HostInfo {
                os: HostOs::Windows,
                arch: HostArch::X86_64
            })
        );
    }

    #[test]
    fn rejects_unsupported_os() {
        assert_eq!(
            HostInfo::from_identifiers("macos", "x86_64"),
            Err(HostError::UnsupportedOs("macos".into()))
        );
    }

    #[test]
    fn rejects_arm64_until_x86_64_is_proven() {
        assert_eq!(
            HostInfo::from_identifiers("linux", "aarch64"),
            Err(HostError::UnsupportedArch("aarch64".into()))
        );
    }

    #[test]
    fn detect_matches_current_build_target() {
        let result = HostInfo::detect();
        if cfg!(all(
            any(target_os = "linux", target_os = "windows"),
            target_arch = "x86_64"
        )) {
            assert!(result.is_ok());
        } else {
            assert!(result.is_err());
        }
    }
}
