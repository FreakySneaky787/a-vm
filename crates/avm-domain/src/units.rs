// SPDX-License-Identifier: Apache-2.0

//! Byte sizes as users write them (`20G`, `512MiB`, `1073741824`).
//!
//! Suffixes are binary: `K`/`KiB` = 1024, `M`/`MiB` = 1024², `G`/`GiB` =
//! 1024³, `T`/`TiB` = 1024⁴. A plain number is bytes. Decimal fractions are
//! not accepted, so every value is exact.

use std::fmt;

pub const KIB: u64 = 1 << 10;
pub const MIB: u64 = 1 << 20;
pub const GIB: u64 = 1 << 30;
pub const TIB: u64 = 1 << 40;

/// Why a size string was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SizeParseError(String);

impl fmt::Display for SizeParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SizeParseError {}

/// Parses a size such as `20G`, `512MiB` or `4096`.
pub fn parse_size(input: &str) -> Result<u64, SizeParseError> {
    let s = input.trim();
    let digits = s.bytes().take_while(u8::is_ascii_digit).count();
    let (number, suffix) = s.split_at(digits);
    if number.is_empty() {
        return Err(SizeParseError(format!(
            "{input:?} is not a size: expected digits followed by an optional K, M, G or T"
        )));
    }
    let unit = match suffix.to_ascii_lowercase().as_str() {
        "" | "b" => 1,
        "k" | "kib" => KIB,
        "m" | "mib" => MIB,
        "g" | "gib" => GIB,
        "t" | "tib" => TIB,
        _ => {
            return Err(SizeParseError(format!(
                "{input:?} has an unknown unit {suffix:?}: use K, M, G or T (binary units)"
            )));
        }
    };
    number
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(unit))
        .ok_or_else(|| SizeParseError(format!("{input:?} is too large")))
}

/// Formats `bytes` with the largest binary unit that divides it exactly,
/// e.g. `20 GiB` or `1536 MiB`.
pub fn format_size(bytes: u64) -> String {
    for (unit, name) in [(TIB, "TiB"), (GIB, "GiB"), (MIB, "MiB"), (KIB, "KiB")] {
        if bytes >= unit && bytes.is_multiple_of(unit) {
            return format!("{} {name}", bytes / unit);
        }
    }
    format!("{bytes} B")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_units() {
        assert_eq!(parse_size("4096"), Ok(4096));
        assert_eq!(parse_size("4096B"), Ok(4096));
        assert_eq!(parse_size("1k"), Ok(1024));
        assert_eq!(parse_size("512M"), Ok(512 * MIB));
        assert_eq!(parse_size("512MiB"), Ok(512 * MIB));
        assert_eq!(parse_size(" 20G "), Ok(20 * GIB));
        assert_eq!(parse_size("20gib"), Ok(20 * GIB));
        assert_eq!(parse_size("2T"), Ok(2 * TIB));
    }

    #[test]
    fn refuses_garbage() {
        for bad in [
            "",
            "G",
            "-1G",
            "1.5G",
            "20GB",
            "20 G",
            "1X",
            "99999999999999999999",
        ] {
            assert!(parse_size(bad).is_err(), "{bad:?}");
        }
        assert!(parse_size("17000000T").is_err(), "overflow");
    }

    #[test]
    fn formats_exact_units() {
        assert_eq!(format_size(20 * GIB), "20 GiB");
        assert_eq!(format_size(1536 * MIB), "1536 MiB");
        assert_eq!(format_size(TIB), "1 TiB");
        assert_eq!(format_size(1000), "1000 B");
        assert_eq!(format_size(0), "0 B");
    }
}
