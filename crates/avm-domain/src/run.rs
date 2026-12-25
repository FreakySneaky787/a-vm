// SPDX-License-Identifier: Apache-2.0

//! States of test runs (ADR-0024; ARCHITECTURE §8, PRODUCT §6).

use std::fmt;

use serde::{Deserialize, Serialize};

/// How a run executes its targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunMode {
    /// A new VM per target from its template, deleted afterwards (the
    /// default).
    Ephemeral,
    /// An existing VM; nothing is reset or deleted.
    Persistent,
}

/// The state of a whole run. The details live in its targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Queued,
    Running,
    Passed,
    Failed,
    Error,
    Cancelled,
}

/// The state of one target of a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetState {
    Queued,
    /// Creating the VM.
    Preparing,
    /// Booting it and waiting for the guest.
    Starting,
    /// Uploading the project and running setup steps.
    Provisioning,
    /// Running test steps.
    Running,
    /// Downloading artifacts.
    Collecting,
    /// Removing (or keeping) the VM.
    CleaningUp,
    Passed,
    Failed,
    Error,
    Cancelled,
}

/// The result of one step (PRODUCT §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepResult {
    Pass,
    Fail,
    Error,
    Skipped,
    Cancelled,
}

macro_rules! names {
    ($ty:ident { $($variant:ident => $name:literal),+ $(,)? }) => {
        impl $ty {
            pub const ALL: &'static [$ty] = &[$($ty::$variant),+];

            pub fn as_str(self) -> &'static str {
                match self {
                    $($ty::$variant => $name),+
                }
            }

            pub fn parse(s: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|v| v.as_str() == s)
            }
        }

        impl fmt::Display for $ty {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

names!(RunMode { Ephemeral => "ephemeral", Persistent => "persistent" });
names!(RunState {
    Queued => "queued",
    Running => "running",
    Passed => "passed",
    Failed => "failed",
    Error => "error",
    Cancelled => "cancelled",
});
names!(TargetState {
    Queued => "queued",
    Preparing => "preparing",
    Starting => "starting",
    Provisioning => "provisioning",
    Running => "running",
    Collecting => "collecting",
    CleaningUp => "cleaning_up",
    Passed => "passed",
    Failed => "failed",
    Error => "error",
    Cancelled => "cancelled",
});
names!(StepResult {
    Pass => "pass",
    Fail => "fail",
    Error => "error",
    Skipped => "skipped",
    Cancelled => "cancelled",
});

impl RunState {
    /// Whether the run has ended; its VMs then belong to nobody.
    pub fn is_final(self) -> bool {
        !matches!(self, RunState::Queued | RunState::Running)
    }
}

impl TargetState {
    pub fn is_final(self) -> bool {
        matches!(
            self,
            TargetState::Passed | TargetState::Failed | TargetState::Error | TargetState::Cancelled
        )
    }
}

/// The scheduler's ceilings (ADR-0025). Each is a setting; an absent
/// setting takes its default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ceilings {
    /// Target jobs (one VM each) running at once.
    pub max_concurrent_runs: u32,
    /// vCPUs of all running VMs together.
    pub max_vcpus: u32,
    /// Memory of all running VMs together, in bytes.
    pub max_guest_ram: u64,
    /// Free space the data directory's volume keeps; no job starts below.
    pub min_free_disk: u64,
    /// Artifacts one run may download, in bytes.
    pub max_artifact_bytes: u64,
    /// Ended runs that are kept; 0 keeps all.
    pub keep_runs: u32,
}

/// One setting: its key, what it means and whether it is a size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingInfo {
    pub key: &'static str,
    pub description: &'static str,
    /// A size in bytes (`16G` in the CLI) rather than a count.
    pub bytes: bool,
}

/// The settings, in display order.
pub const SETTINGS: &[SettingInfo] = &[
    SettingInfo {
        key: "max_concurrent_runs",
        description: "test targets (one VM each) running at once",
        bytes: false,
    },
    SettingInfo {
        key: "max_vcpus",
        description: "vCPUs of all running VMs together",
        bytes: false,
    },
    SettingInfo {
        key: "max_guest_ram",
        description: "memory of all running VMs together",
        bytes: true,
    },
    SettingInfo {
        key: "min_free_disk",
        description: "free space the data directory keeps; no test target starts below it",
        bytes: true,
    },
    SettingInfo {
        key: "max_artifact_bytes",
        description: "artifacts one test run may download",
        bytes: true,
    },
    SettingInfo {
        key: "keep_runs",
        description: "ended test runs to keep; after each run, older ones are deleted with \
                      their logs and artifacts, except those whose VM was kept (0: keep all)",
        bytes: false,
    },
];

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

impl Ceilings {
    /// The defaults for a host with `cpus` logical CPUs and `ram` bytes of
    /// memory.
    pub fn defaults(cpus: u32, ram: u64) -> Self {
        Ceilings {
            max_concurrent_runs: 2,
            max_vcpus: cpus.max(1),
            max_guest_ram: (ram / 2).max(512 * MIB),
            min_free_disk: 10 * GIB,
            max_artifact_bytes: GIB,
            keep_runs: 0,
        }
    }

    /// The value of a setting, as JSON.
    pub fn get(&self, key: &str) -> Option<serde_json::Value> {
        Some(match key {
            "max_concurrent_runs" => self.max_concurrent_runs.into(),
            "max_vcpus" => self.max_vcpus.into(),
            "max_guest_ram" => self.max_guest_ram.into(),
            "min_free_disk" => self.min_free_disk.into(),
            "max_artifact_bytes" => self.max_artifact_bytes.into(),
            "keep_runs" => self.keep_runs.into(),
            _ => return None,
        })
    }

    /// Sets one setting from its JSON value, checking its range.
    pub fn set(&mut self, key: &str, value: &serde_json::Value) -> Result<(), String> {
        let n = value
            .as_u64()
            .ok_or_else(|| format!("{key} must be a whole number, not {value}"))?;
        let small = |min: u64, max: u64| -> Result<u32, String> {
            if (min..=max).contains(&n) {
                Ok(n as u32)
            } else {
                Err(format!("{key} must be between {min} and {max}"))
            }
        };
        let size = |min: u64| -> Result<u64, String> {
            if n >= min {
                Ok(n)
            } else {
                Err(format!(
                    "{key} must be at least {}",
                    crate::format_size(min)
                ))
            }
        };
        match key {
            "max_concurrent_runs" => self.max_concurrent_runs = small(1, 64)?,
            "max_vcpus" => self.max_vcpus = small(1, 4096)?,
            "max_guest_ram" => self.max_guest_ram = size(256 * MIB)?,
            "min_free_disk" => self.min_free_disk = size(0)?,
            "max_artifact_bytes" => self.max_artifact_bytes = size(MIB)?,
            "keep_runs" => self.keep_runs = small(0, 1_000_000)?,
            _ => {
                let keys: Vec<&str> = SETTINGS.iter().map(|s| s.key).collect();
                return Err(format!(
                    "unknown setting {key:?}; the settings are {}",
                    keys.join(", ")
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ceilings_default_from_the_host_and_check_values() {
        let mut c = Ceilings::defaults(8, 32 * GIB);
        assert_eq!(c.max_concurrent_runs, 2);
        assert_eq!((c.max_vcpus, c.max_guest_ram), (8, 16 * GIB));
        assert_eq!((c.min_free_disk, c.max_artifact_bytes), (10 * GIB, GIB));
        for s in SETTINGS {
            assert!(c.get(s.key).is_some(), "{}", s.key);
        }
        // Nothing is deleted unless the user asks for it.
        assert_eq!(c.keep_runs, 0);
        c.set("keep_runs", &50.into()).unwrap();
        assert_eq!(c.get("keep_runs"), Some(50.into()));
        c.set("max_concurrent_runs", &1.into()).unwrap();
        c.set("max_guest_ram", &(4 * GIB).into()).unwrap();
        assert_eq!((c.max_concurrent_runs, c.max_guest_ram), (1, 4 * GIB));
        for (key, v) in [
            ("max_concurrent_runs", serde_json::json!(0)),
            ("max_concurrent_runs", serde_json::json!(65)),
            ("max_vcpus", serde_json::json!("4")),
            ("max_guest_ram", serde_json::json!(1)),
            ("max_artifact_bytes", serde_json::json!(-1)),
            ("nope", serde_json::json!(1)),
        ] {
            assert!(c.set(key, &v).is_err(), "{key} {v}");
        }
        assert!(c.get("nope").is_none());
        assert_eq!(Ceilings::defaults(0, 0).max_vcpus, 1);
    }

    #[test]
    fn names_round_trip_and_match_serde() {
        fn check<T>(all: &[T], as_str: fn(T) -> &'static str, parse: fn(&str) -> Option<T>)
        where
            T: Copy + PartialEq + fmt::Debug + Serialize,
        {
            for &v in all {
                assert_eq!(parse(as_str(v)), Some(v));
                assert_eq!(
                    serde_json::to_value(v).unwrap(),
                    serde_json::Value::from(as_str(v))
                );
            }
            assert_eq!(parse(""), None);
        }
        check(RunMode::ALL, RunMode::as_str, RunMode::parse);
        check(RunState::ALL, RunState::as_str, RunState::parse);
        check(TargetState::ALL, TargetState::as_str, TargetState::parse);
        check(StepResult::ALL, StepResult::as_str, StepResult::parse);
    }

    #[test]
    fn only_queued_and_running_runs_are_active() {
        let active: Vec<_> = RunState::ALL.iter().filter(|s| !s.is_final()).collect();
        assert_eq!(active, [&RunState::Queued, &RunState::Running]);
        let open = TargetState::ALL.iter().filter(|s| !s.is_final()).count();
        assert_eq!(open, 7);
    }
}
