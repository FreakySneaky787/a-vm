// SPDX-License-Identifier: Apache-2.0

//! The per-instance token: 256 random bits from the OS CSPRNG, written by
//! `avmd` to a user-only file and presented by clients in the handshake.
//! The token never appears in logs, errors or `Debug` output.

use std::fmt;
use std::io::{self, Write};
use std::path::Path;

/// Length of the hex encoding (256 bits).
pub const TOKEN_HEX_LEN: usize = 64;

#[derive(Clone, PartialEq, Eq)]
pub struct Token(String);

impl Token {
    /// A fresh random token.
    pub fn generate() -> io::Result<Token> {
        let mut bytes = [0u8; TOKEN_HEX_LEN / 2];
        getrandom::fill(&mut bytes)
            .map_err(|e| io::Error::other(format!("OS random source failed: {e}")))?;
        Ok(Token(bytes.iter().map(|b| format!("{b:02x}")).collect()))
    }

    /// Accepts exactly 64 lowercase hex digits.
    pub fn parse(s: &str) -> Option<Token> {
        (s.len() == TOKEN_HEX_LEN && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
            .then(|| Token(s.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Compares in time independent of where the inputs differ.
    pub fn matches(&self, presented: &str) -> bool {
        let a = self.0.as_bytes();
        let b = presented.as_bytes();
        if a.len() != b.len() {
            return false;
        }
        a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
    }

    /// Writes the token to `path` atomically, readable by the user only.
    pub fn write_file(&self, path: &Path) -> io::Result<()> {
        let tmp = path.with_extension("token.tmp");
        let _ = std::fs::remove_file(&tmp);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        file.write_all(self.0.as_bytes())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, path)
    }

    /// Reads a token file written by [`Token::write_file`].
    pub fn read_file(path: &Path) -> io::Result<Token> {
        let text = std::fs::read_to_string(path)?;
        Token::parse(text.trim()).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("malformed token file {}", path.display()),
            )
        })
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(<redacted>)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_tokens_are_valid_and_distinct() {
        let a = Token::generate().unwrap();
        let b = Token::generate().unwrap();
        assert_eq!(Token::parse(a.as_str()), Some(a.clone()));
        assert_ne!(a, b);
    }

    #[test]
    fn parse_is_strict() {
        assert!(Token::parse(&"a".repeat(64)).is_some());
        assert!(Token::parse(&"a".repeat(63)).is_none());
        assert!(Token::parse(&"A".repeat(64)).is_none());
        assert!(Token::parse(&"g".repeat(64)).is_none());
    }

    #[test]
    fn matches_only_the_same_token() {
        let t = Token::generate().unwrap();
        assert!(t.matches(t.as_str()));
        assert!(!t.matches(""));
        assert!(!t.matches(&"0".repeat(64)));
        assert!(!t.matches(&format!("{}0", t.as_str())));
    }

    #[test]
    fn debug_hides_the_value() {
        let t = Token::generate().unwrap();
        assert!(!format!("{t:?}").contains(t.as_str()));
    }

    #[test]
    fn file_round_trip_is_user_only() {
        let dir = std::env::temp_dir().join(format!("avm-token-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("avmd.token");
        let t = Token::generate().unwrap();
        t.write_file(&path).unwrap();
        // Overwriting an existing token works (avmd restarts).
        let t2 = Token::generate().unwrap();
        t2.write_file(&path).unwrap();
        assert_eq!(Token::read_file(&path).unwrap(), t2);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
