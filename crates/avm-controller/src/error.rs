// SPDX-License-Identifier: Apache-2.0

use std::fmt;

use avm_domain::ConfigIssue;
use avm_storage::StorageError;

/// Why an operation was refused or failed. Messages go to clients and the
/// audit log, so they must never contain secrets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControllerError {
    /// The VM or disk does not exist.
    NotFound(String),
    /// The request conflicts with existing data (duplicate name, a disk
    /// that is already attached, …).
    Conflict(String),
    /// The resource is in the wrong state (e.g. a running VM).
    InvalidState(String),
    /// The request is malformed or the resulting configuration is invalid.
    Invalid {
        message: String,
        issues: Vec<ConfigIssue>,
    },
    /// An external step failed, e.g. `qemu-img`.
    Failed(String),
    /// A storage or other internal error.
    Internal(String),
    /// The caller may not do this: a user-only operation, or MCP access
    /// while it is disabled (ADR-0027).
    NotAllowed(String),
}

impl ControllerError {
    pub fn invalid(message: impl Into<String>) -> Self {
        ControllerError::Invalid {
            message: message.into(),
            issues: Vec::new(),
        }
    }
}

impl fmt::Display for ControllerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ControllerError::NotFound(m)
            | ControllerError::Conflict(m)
            | ControllerError::InvalidState(m)
            | ControllerError::Failed(m)
            | ControllerError::Internal(m)
            | ControllerError::NotAllowed(m) => f.write_str(m),
            ControllerError::Invalid { message, issues } => {
                f.write_str(message)?;
                for issue in issues {
                    write!(f, "; {issue}")?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for ControllerError {}

impl From<StorageError> for ControllerError {
    fn from(e: StorageError) -> Self {
        match e {
            StorageError::NotFound(m) => ControllerError::NotFound(format!("not found: {m}")),
            StorageError::Conflict(m) => ControllerError::Conflict(m),
            StorageError::Invalid(m) => ControllerError::invalid(m),
            other => ControllerError::Internal(other.to_string()),
        }
    }
}

pub type Result<T> = std::result::Result<T, ControllerError>;
