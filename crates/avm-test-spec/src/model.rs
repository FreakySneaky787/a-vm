// SPDX-License-Identifier: Apache-2.0

//! The suite model, schema version 1 (ADR-0023). YAML files, the canonical
//! JSON form and a future GUI editor all use these types.

use std::collections::BTreeMap;
use std::fmt;

use serde::de::{self, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize, Serializer};

/// The newest schema version this crate reads and writes. Version 2 adds
/// the `serial`, `serial_matches`, `screenshot` and `keys` steps (ISO
/// templates, spec 2026-12-21), version 3 the `boot` step (spec
/// 2026-12-22); a suite keeps the number it was written with.
pub const SCHEMA_VERSION: u32 = 3;
/// The oldest schema version this crate reads.
pub const MIN_SCHEMA_VERSION: u32 = 1;

/// Default and maximum time of one step, as for `guest.exec`.
pub const DEFAULT_STEP_TIMEOUT_SECS: u32 = 600;
/// Default time of the whole run of one target.
pub const DEFAULT_RUN_TIMEOUT_SECS: u32 = 2 * 3600;
/// Upper bound of every timeout.
pub const MAX_TIMEOUT_SECS: u32 = 24 * 3600;

/// A test suite: what to upload, which templates to run on, and the steps.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Suite {
    /// Between [`MIN_SCHEMA_VERSION`] and [`SCHEMA_VERSION`].
    pub schema: u32,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The host directory uploaded into every guest before the steps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<Project>,
    /// One run job per target.
    pub targets: Vec<Target>,
    /// Environment of every step; a step's own `env` wins.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, EnvValue>,
    /// Preparation; a failure here makes the target ERROR, not FAIL.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub setup: Vec<Step>,
    /// The tests.
    pub steps: Vec<Step>,
    /// Guest paths downloaded after the steps, whatever their result.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<Artifact>,
    /// Time for the whole run of one target; default
    /// [`DEFAULT_RUN_TIMEOUT_SECS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u32>,
    /// Keep a disposable VM whose run failed or errored.
    #[serde(default, skip_serializing_if = "is_false")]
    pub preserve_on_failure: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// The project upload.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    /// Host directory; a relative path is taken from the suite file's
    /// directory.
    pub path: String,
    /// Guest directory, relative to the account's home; default
    /// [`Project::DEFAULT_DEST`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dest: Option<String>,
    /// Globs of paths not to upload, as `avm vm cp --exclude`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude: Vec<String>,
}

impl Project {
    pub const DEFAULT_DEST: &'static str = "project";

    pub fn dest(&self) -> &str {
        self.dest.as_deref().unwrap_or(Self::DEFAULT_DEST)
    }
}

/// A template to run the suite on.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    /// Template name or unique id prefix.
    pub template: String,
    /// Name in reports; default the template reference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl Target {
    pub fn name(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.template)
    }
}

/// A guest family; steps and artifacts can be limited to one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Family {
    Linux,
    Windows,
}

impl Family {
    pub fn as_str(self) -> &'static str {
        match self {
            Family::Linux => "linux",
            Family::Windows => "windows",
        }
    }

    /// The shell a script of this family uses unless the step names one.
    pub fn default_shell(self) -> Shell {
        match self {
            Family::Linux => Shell::Sh,
            Family::Windows => Shell::Powershell,
        }
    }
}

impl fmt::Display for Family {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The interpreter of a `script` step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Shell {
    /// `/bin/sh` in Linux guests.
    Sh,
    /// Windows PowerShell 5.1 in Windows guests. Errors stop the script and
    /// a native program's exit code ends it (GitHub Actions' rule, ADR-0023).
    Powershell,
    /// `bash` in Linux guests; Git for Windows' bash
    /// (`%ProgramFiles%\Git\bin\bash.exe`) in Windows guests.
    Bash,
}

impl Shell {
    pub fn as_str(self) -> &'static str {
        match self {
            Shell::Sh => "sh",
            Shell::Powershell => "powershell",
            Shell::Bash => "bash",
        }
    }

    /// Whether this shell runs in guests of `family`.
    pub fn fits(self, family: Family) -> bool {
        self.only_family().is_none_or(|f| f == family)
    }

    /// The one family this shell is limited to; `None` for `bash`.
    pub fn only_family(self) -> Option<Family> {
        match self {
            Shell::Sh => Some(Family::Linux),
            Shell::Powershell => Some(Family::Windows),
            Shell::Bash => None,
        }
    }
}

/// One command in the guest: either `run` (program and arguments, no
/// shell) or `script` (text for `shell`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    /// Name in reports; default `setup N` / `step N`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Run only on targets of this family.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<Family>,
    /// Program and arguments, passed unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<Vec<String>>,
    /// A script, run by `shell`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,
    /// Wait until this text appears on the target's first serial port
    /// (schema 2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serial: Option<String>,
    /// Wait until this regular expression matches the serial output
    /// (schema 2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serial_matches: Option<String>,
    /// Save the screen as `screenshot-<name>.png` with the run's artifacts (schema 2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshot: Option<String>,
    /// Press these keys, QEMU `QKeyCode` names such as `ret`, `esc`, `f2`
    /// or `a` (schema 2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keys: Option<Vec<String>>,
    /// With `keys`: first wait until the screen stands still.
    #[serde(default, skip_serializing_if = "is_false")]
    pub when_still: bool,
    /// Turn the VM off, take its ISO out and start it from here (schema 3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot: Option<BootFrom>,
    /// Interpreter of `script`; default per family ([`Family::default_shell`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<Shell>,
    /// Working directory in the guest; a relative path is taken from the
    /// account's home. Default: the project directory if there is a
    /// project, else the home.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, EnvValue>,
    /// Default [`DEFAULT_STEP_TIMEOUT_SECS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u32>,
    /// Default: exit code 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect: Option<Expect>,
    /// Run the following steps even if this one fails.
    #[serde(default, skip_serializing_if = "is_false")]
    pub continue_on_failure: bool,
}

impl Step {
    /// Whether this step runs on a target of `family`.
    pub fn applies_to(&self, family: Family) -> bool {
        self.when.is_none_or(|w| w == family)
    }
}

/// What a `boot` step starts the VM from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BootFrom {
    /// The VM's disk, where the live system installed itself.
    Disk,
}

/// What a step must produce.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Expect {
    /// Accepted exit codes; default 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<ExitCodes>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout: Option<OutputExpect>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr: Option<OutputExpect>,
    /// Guest paths that must exist after the step; a relative path is
    /// taken from the step's working directory.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
}

/// Checks on one output stream.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OutputExpect {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contains: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_contains: Vec<String>,
    /// Regular expressions (`regex` crate syntax) that must match somewhere.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matches: Vec<String>,
}

/// Accepted exit codes: `exit_code: 0` or `exit_code: [0, 1]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExitCodes {
    One(i32),
    Any(Vec<i32>),
}

impl ExitCodes {
    pub fn accepts(&self, code: i32) -> bool {
        match self {
            ExitCodes::One(c) => *c == code,
            ExitCodes::Any(cs) => cs.contains(&code),
        }
    }
}

impl Serialize for ExitCodes {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            ExitCodes::One(c) => s.serialize_i32(*c),
            ExitCodes::Any(cs) => cs.serialize(s),
        }
    }
}

impl<'de> Deserialize<'de> for ExitCodes {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = ExitCodes;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an exit code or a list of exit codes")
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<ExitCodes, E> {
                i32::try_from(v)
                    .map(ExitCodes::One)
                    .map_err(|_| E::custom(format!("exit code {v} is out of range")))
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<ExitCodes, E> {
                i32::try_from(v)
                    .map(ExitCodes::One)
                    .map_err(|_| E::custom(format!("exit code {v} is out of range")))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<ExitCodes, A::Error> {
                let mut codes = Vec::new();
                while let Some(c) = seq.next_element::<i32>()? {
                    codes.push(c);
                }
                Ok(ExitCodes::Any(codes))
            }
        }
        d.deserialize_any(V)
    }
}

/// An environment value: `NAME: value`, or `NAME: {value: …, secret: true}`
/// for a value that never appears in reports, logs or the audit log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvValue {
    pub value: String,
    pub secret: bool,
}

impl EnvValue {
    pub fn plain(value: impl Into<String>) -> Self {
        EnvValue {
            value: value.into(),
            secret: false,
        }
    }
}

impl Serialize for EnvValue {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        if self.secret {
            #[derive(Serialize)]
            struct Secret<'a> {
                value: &'a str,
                secret: bool,
            }
            Secret {
                value: &self.value,
                secret: true,
            }
            .serialize(s)
        } else {
            s.serialize_str(&self.value)
        }
    }
}

impl<'de> Deserialize<'de> for EnvValue {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = EnvValue;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a string or {value, secret}")
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<EnvValue, E> {
                Ok(EnvValue::plain(v))
            }
            fn visit_bool<E: de::Error>(self, v: bool) -> Result<EnvValue, E> {
                Ok(EnvValue::plain(v.to_string()))
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<EnvValue, E> {
                Ok(EnvValue::plain(v.to_string()))
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<EnvValue, E> {
                Ok(EnvValue::plain(v.to_string()))
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<EnvValue, E> {
                Ok(EnvValue::plain(v.to_string()))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<EnvValue, A::Error> {
                let mut value = None;
                let mut secret = false;
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "value" => value = Some(map.next_value::<String>()?),
                        "secret" => secret = map.next_value::<bool>()?,
                        other => {
                            return Err(de::Error::unknown_field(other, &["value", "secret"]));
                        }
                    }
                }
                let value = value.ok_or_else(|| de::Error::missing_field("value"))?;
                Ok(EnvValue { value, secret })
            }
        }
        d.deserialize_any(V)
    }
}

/// A guest path to download after the steps.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Artifact {
    /// A file or directory; a relative path is taken from the account's
    /// home.
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<Family>,
}
