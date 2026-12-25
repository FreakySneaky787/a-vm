// SPDX-License-Identifier: Apache-2.0

//! Small encoding helpers (base64, PowerShell `-EncodedCommand`).

pub use avm_domain::encoding::{base64_decode, base64_encode};

/// Encodes a PowerShell script for `powershell.exe -EncodedCommand`
/// (base64 of UTF-16LE). The result only contains `[A-Za-z0-9+/=]`, so it
/// passes unchanged through cmd.exe, OpenSSH and XML.
pub fn powershell_encoded_command(script: &str) -> String {
    let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    base64_encode(&utf16)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn powershell_encoding_is_utf16le() {
        // "ls" -> 6C 00 73 00
        assert_eq!(powershell_encoded_command("ls"), "bABzAA==");
        let enc = powershell_encoded_command("Write-Output \"a b\"; exit 3");
        assert!(
            enc.chars()
                .all(|c| c.is_ascii_alphanumeric() || "+/=".contains(c))
        );
    }
}
