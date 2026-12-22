// SPDX-License-Identifier: Apache-2.0

//! MCP enablement and the directories agents may use (ADR-0027, Phase 4
//! slices 1 and 2). `avmd` serves MCP clients only while the setting
//! `mcp.enabled` is true; `mcp.allowed_dirs` lists the directories agents
//! may name besides their project directory. Only the user changes either.

use std::path::Path;

use serde::Serialize;

use avm_storage::Store;

use crate::access::{Caller, plain, resolve, user_only};
use crate::{Controller, ControllerError, Result};

/// The settings keys. They are not scheduler ceilings, so `settings.set`
/// refuses them.
const ENABLED_KEY: &str = "mcp.enabled";
const ALLOWED_KEY: &str = "mcp.allowed_dirs";

/// What an agent is told while MCP is disabled.
pub const MCP_DISABLED_HINT: &str =
    "A-VM's MCP access is disabled; the user can enable it with `avm mcp enable`";

/// `mcp.status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct McpStatus {
    pub enabled: bool,
    /// Directories agents may use besides their project directory.
    pub allowed_dirs: Vec<String>,
    /// The calling agent's project directory, if it has an accepted one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_dir: Option<String>,
}

impl Controller {
    /// Whether MCP clients are served. An unreadable value counts as
    /// disabled.
    pub fn mcp_enabled(&self) -> Result<bool> {
        Ok(self.store().setting(ENABLED_KEY)?.as_deref() == Some("true"))
    }

    /// The directories allowed with `avm mcp allow`, as stored.
    pub(crate) fn mcp_allowed_dirs(&self) -> Result<Vec<String>> {
        allowed_in(&self.store())
    }

    pub fn mcp_status(&self, caller: &Caller) -> Result<McpStatus> {
        Ok(McpStatus {
            enabled: self.mcp_enabled()?,
            allowed_dirs: self.mcp_allowed_dirs()?,
            project_dir: caller
                .project_dir
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
        })
    }

    /// Refuses agents while MCP is disabled.
    pub fn admit(&self, caller: &Caller) -> Result<()> {
        if caller.is_agent() && !self.mcp_enabled()? {
            return Err(ControllerError::NotAllowed(MCP_DISABLED_HINT.into()));
        }
        Ok(())
    }

    /// Enables or disables MCP. User-only.
    pub fn set_mcp_enabled(&self, caller: &Caller, enabled: bool) -> Result<McpStatus> {
        let action = if enabled { "mcp.enable" } else { "mcp.disable" };
        let mut store = self.store();
        self.audited(&mut store, caller, action, None, |store| {
            user_only(caller, action)?;
            let was = store.setting(ENABLED_KEY)?.as_deref() == Some("true");
            store.set_setting(ENABLED_KEY, if enabled { "true" } else { "false" })?;
            let detail = (was == enabled).then(|| "unchanged".to_owned());
            Ok(((), None, detail))
        })?;
        drop(store);
        self.mcp_status(caller)
    }

    /// Lets agents use `dir` and everything below it. User-only. The
    /// directory must exist; it is stored resolved. A filesystem root is
    /// refused: it would allow every path.
    pub fn allow_mcp_dir(&self, caller: &Caller, dir: &Path) -> Result<McpStatus> {
        let mut store = self.store();
        let target = Some(format!("path:{}", dir.display()));
        self.audited(&mut store, caller, "mcp.allow", target, |store| {
            user_only(caller, "mcp.allow")?;
            let mut allowed = allowed_in(store)?;
            let real = resolve(dir).map_err(ControllerError::invalid)?;
            if !real.is_dir() {
                return Err(ControllerError::invalid(format!(
                    "{} is not a directory",
                    dir.display()
                )));
            }
            if real.parent().is_none() {
                return Err(ControllerError::invalid(format!(
                    "{} is a filesystem root; allowing it would allow every path",
                    dir.display()
                )));
            }
            // The plain form (`D:\…`, not `\?\D:\…`): it is shown to users and
            // agents; the check canonicalizes it again (`host_path`).
            let real = plain(real).to_string_lossy().into_owned();
            if allowed.contains(&real) {
                return Ok(((), Some(format!("path:{real}")), Some("unchanged".into())));
            }
            allowed.push(real.clone());
            allowed.sort();
            store.set_setting(
                ALLOWED_KEY,
                &serde_json::to_string(&allowed).unwrap_or_default(),
            )?;
            Ok(((), Some(format!("path:{real}")), None))
        })?;
        drop(store);
        self.mcp_status(caller)
    }

    /// Takes a directory off the allowed list, by the path as listed or as
    /// given. User-only.
    pub fn disallow_mcp_dir(&self, caller: &Caller, dir: &Path) -> Result<McpStatus> {
        let mut store = self.store();
        let target = Some(format!("path:{}", dir.display()));
        self.audited(&mut store, caller, "mcp.disallow", target, |store| {
            user_only(caller, "mcp.disallow")?;
            let mut allowed = allowed_in(store)?;
            let given = dir.to_string_lossy().into_owned();
            // An entry may be stored resolved, plain or (before 2026-12-16)
            // in the `\?\` form.
            let real = resolve(dir).ok();
            let forms: Vec<String> = real
                .iter()
                .flat_map(|r| [r.clone(), plain(r.clone())])
                .map(|p| p.to_string_lossy().into_owned())
                .chain([given.clone()])
                .collect();
            let before = allowed.len();
            allowed.retain(|d| !forms.contains(d));
            if allowed.len() == before {
                return Err(ControllerError::NotFound(format!(
                    "{given} is not an allowed directory"
                )));
            }
            store.set_setting(
                ALLOWED_KEY,
                &serde_json::to_string(&allowed).unwrap_or_default(),
            )?;
            Ok(((), None, None))
        })?;
        drop(store);
        self.mcp_status(caller)
    }
}

fn allowed_in(store: &Store) -> Result<Vec<String>> {
    Ok(match store.setting(ALLOWED_KEY)? {
        Some(json) => serde_json::from_str(&json).unwrap_or_else(|e| {
            eprintln!("avm-controller: ignoring {ALLOWED_KEY}: {e}");
            Vec::new()
        }),
        None => Vec::new(),
    })
}
