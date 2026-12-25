// SPDX-License-Identifier: Apache-2.0

//! Controller settings: the scheduler's ceilings (ADR-0025, Phase 3 slice
//! 5). They live in the `settings` table; an absent key takes its default,
//! which for vCPUs and memory comes from the host.

use avm_domain::host_resources::host_memory_bytes;
use avm_domain::run::{Ceilings, SETTINGS};
use avm_storage::Store;
use serde::Serialize;
use serde_json::Value;

use crate::Caller;
use crate::{Controller, ControllerError, Result};

/// Assumed host memory when the host cannot be asked.
const FALLBACK_RAM: u64 = 8 << 30;

/// One setting (`settings.list`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SettingView {
    pub key: &'static str,
    pub value: Value,
    pub default: Value,
    /// Set by the user rather than the default.
    pub set: bool,
    /// The value is a size in bytes.
    pub bytes: bool,
    pub description: &'static str,
}

/// The ceilings' defaults on this host.
pub(crate) fn host_defaults() -> Ceilings {
    let cpus = std::thread::available_parallelism()
        .ok()
        .and_then(|n| u32::try_from(n.get()).ok())
        .unwrap_or(1);
    let ram = host_memory_bytes().unwrap_or_else(|e| {
        eprintln!("avm-controller: cannot read the host's memory ({e}); assuming 8 GiB");
        FALLBACK_RAM
    });
    Ceilings::defaults(cpus, ram)
}

impl Controller {
    /// The ceilings in force: the defaults with the stored settings applied.
    /// A stored value that is no longer valid is ignored.
    pub fn ceilings(&self) -> Result<Ceilings> {
        Self::ceilings_in(&self.store())
    }

    /// The same for a caller that holds the store.
    pub(crate) fn ceilings_in(store: &Store) -> Result<Ceilings> {
        let mut c = host_defaults();
        // Other settings (e.g. `mcp.enabled`) share the table.
        let ceilings = store
            .list_settings()?
            .into_iter()
            .filter(|(key, _)| SETTINGS.iter().any(|s| s.key == key));
        for (key, json) in ceilings {
            let applied = serde_json::from_str::<Value>(&json)
                .map_err(|e| e.to_string())
                .and_then(|v| c.set(&key, &v));
            if let Err(e) = applied {
                eprintln!("avm-controller: ignoring setting {key}: {e}");
            }
        }
        Ok(c)
    }

    fn setting_views(&self) -> Result<Vec<SettingView>> {
        let defaults = host_defaults();
        let current = self.ceilings()?;
        let stored: Vec<String> = self
            .store()
            .list_settings()?
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        Ok(SETTINGS
            .iter()
            .map(|s| SettingView {
                key: s.key,
                value: current.get(s.key).unwrap_or(Value::Null),
                default: defaults.get(s.key).unwrap_or(Value::Null),
                set: stored.iter().any(|k| k == s.key),
                bytes: s.bytes,
                description: s.description,
            })
            .collect())
    }

    /// Every setting with its value and default.
    pub fn list_settings(&self) -> Result<Vec<SettingView>> {
        self.setting_views()
    }

    fn one_setting(&self, key: &str) -> Result<SettingView> {
        self.setting_views()?
            .into_iter()
            .find(|s| s.key == key)
            .ok_or_else(|| ControllerError::Internal(format!("setting {key} vanished")))
    }

    /// Sets a setting after checking its range. Applies to target jobs that
    /// start from now on.
    pub fn set_setting(&self, client: &Caller, key: &str, value: &Value) -> Result<SettingView> {
        let mut store = self.store();
        let target = Some(format!("setting:{key}"));
        self.audited(&mut store, client, "settings.set", target, |store| {
            crate::access::user_only(client, "settings.set")?;
            let mut check = host_defaults();
            check.set(key, value).map_err(ControllerError::invalid)?;
            store.set_setting(key, &value.to_string())?;
            Ok(((), None, Some(format!("{key} = {value}"))))
        })?;
        drop(store);
        self.one_setting(key)
    }

    /// Returns a setting to its default.
    pub fn reset_setting(&self, client: &Caller, key: &str) -> Result<SettingView> {
        let mut store = self.store();
        let target = Some(format!("setting:{key}"));
        self.audited(&mut store, client, "settings.reset", target, |store| {
            crate::access::user_only(client, "settings.reset")?;
            if !SETTINGS.iter().any(|s| s.key == key) {
                return Err(ControllerError::invalid(format!("unknown setting {key:?}")));
            }
            let was_set = store.reset_setting(key)?;
            let detail = if was_set {
                "to its default"
            } else {
                "was not set"
            };
            Ok(((), None, Some(detail.to_owned())))
        })?;
        drop(store);
        self.one_setting(key)
    }
}
