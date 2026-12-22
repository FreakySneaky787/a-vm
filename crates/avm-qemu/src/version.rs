// SPDX-License-Identifier: Apache-2.0

//! Parsing of QEMU `--version` output.

use std::fmt;

/// A QEMU release version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct QemuVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

/// Oldest QEMU accepted by the POC.
///
/// 8.2 is what Ubuntu 24.04 LTS ships; older releases are untested. This is a
/// POC assumption, to be replaced by the managed runtime manifest.
pub const MIN_QEMU_VERSION: QemuVersion = QemuVersion {
    major: 8,
    minor: 2,
    patch: 0,
};

impl fmt::Display for QemuVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

impl QemuVersion {
    /// Parses `MAJOR.MINOR[.PATCH]`, ignoring anything after the numbers.
    pub fn parse(text: &str) -> Option<Self> {
        let numeric: &str = text
            .split(|c: char| !(c.is_ascii_digit() || c == '.'))
            .next()
            .unwrap_or("");
        let mut parts = numeric.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next()?.parse().ok()?;
        let patch = match parts.next() {
            Some(p) if !p.is_empty() => p.parse().ok()?,
            _ => 0,
        };
        Some(QemuVersion {
            major,
            minor,
            patch,
        })
    }

    /// Extracts the version from the first line of `qemu-system-* --version`
    /// or `qemu-img --version`, e.g. `QEMU emulator version 11.1.3 (...)` or
    /// `qemu-img version 11.1.3 (...)`.
    pub fn from_version_output(output: &str) -> Option<Self> {
        let first_line = output.lines().next()?;
        let mut words = first_line.split_whitespace();
        words.find(|w| *w == "version")?;
        Self::parse(words.next()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_emulator_output() {
        let out = "QEMU emulator version 11.1.3 (qemu-11.1.3-1.fc45)\nCopyright (c) 2003-2026 ...";
        assert_eq!(
            QemuVersion::from_version_output(out),
            Some(QemuVersion {
                major: 11,
                minor: 1,
                patch: 3
            })
        );
    }

    #[test]
    fn parses_qemu_img_output() {
        let out = "qemu-img version 8.2.2 (Debian 1:8.2.2+ds-0ubuntu1)\n";
        assert_eq!(
            QemuVersion::from_version_output(out),
            Some(QemuVersion {
                major: 8,
                minor: 2,
                patch: 2
            })
        );
    }

    #[test]
    fn parses_windows_build_with_suffix() {
        let out = "QEMU emulator version 9.2.0 (v9.2.0-12345-gabcdef)\r\n";
        assert_eq!(
            QemuVersion::from_version_output(out),
            Some(QemuVersion {
                major: 9,
                minor: 2,
                patch: 0
            })
        );
    }

    #[test]
    fn missing_patch_defaults_to_zero() {
        assert_eq!(
            QemuVersion::parse("10.0"),
            Some(QemuVersion {
                major: 10,
                minor: 0,
                patch: 0
            })
        );
    }

    #[test]
    fn rejects_garbage() {
        assert_eq!(QemuVersion::from_version_output(""), None);
        assert_eq!(QemuVersion::from_version_output("hello world"), None);
        assert_eq!(QemuVersion::from_version_output("QEMU version x.y"), None);
    }

    #[test]
    fn orders_versions() {
        assert!(QemuVersion::parse("8.1.5").unwrap() < MIN_QEMU_VERSION);
        assert!(QemuVersion::parse("8.2.0").unwrap() >= MIN_QEMU_VERSION);
        assert!(QemuVersion::parse("11.1.3").unwrap() > MIN_QEMU_VERSION);
    }
}
