// SPDX-License-Identifier: Apache-2.0

//! SSH key generation for guest access (ADR-0019), behind a trait so that
//! the use cases can be tested without `ssh-keygen`.

use std::path::Path;

/// An OpenSSH ed25519 key pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyPair {
    /// OpenSSH private key text. Never logged, audited or returned.
    pub private_key: String,
    /// `ssh-ed25519 <base64> <comment>`
    pub public_key: String,
}

/// Generates key pairs.
pub trait KeyGen: Send + Sync {
    /// Writes an unencrypted ed25519 key pair to `path` (user-only) and
    /// `path.pub`, which must not exist.
    fn generate(&self, path: &Path, comment: &str) -> Result<KeyPair, String>;
}

/// The host's `ssh-keygen` (`avm_guest::find_openssh_tool`), looked up on
/// every call so that installing OpenSSH needs no `avmd` restart.
pub struct SshKeygen;

impl KeyGen for SshKeygen {
    fn generate(&self, path: &Path, comment: &str) -> Result<KeyPair, String> {
        let tool = avm_guest::find_openssh_tool("ssh-keygen", &|k| std::env::var_os(k))
            .ok_or("ssh-keygen was not found; guest integration needs the OpenSSH client")?;
        if path.exists() {
            return Err(format!("{} already exists", path.display()));
        }
        let pair = avm_guest::generate_ed25519(&tool, path, comment)?;
        Ok(KeyPair {
            private_key: pair.private_key,
            public_key: pair.public_key,
        })
    }
}
