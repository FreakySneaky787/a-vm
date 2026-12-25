// SPDX-License-Identifier: Apache-2.0

//! A-VM test specifications (ADR-0023): the versioned suite model, loading
//! from YAML, validation, the canonical form and its hash.
//!
//! The crate does no I/O: callers read the file and resolve templates.
//! Validation has two stages: [`check`] needs only the document,
//! [`check_targets`] also needs each target's guest family, which `avmd`
//! knows. The engine starts no VM unless both found nothing.

// The JSON Schema export is one large `json!` literal.
#![recursion_limit = "256"]

mod check;
mod detect;
pub mod input;
mod model;
mod schema;
mod starter;

pub use check::{
    MAX_ARTIFACTS, MAX_COMMAND_BYTES, MAX_DELAY_MS, MAX_HELPERS, MAX_NAME_CHARS, MAX_PICTURES,
    MAX_STEPS, MAX_TARGETS, MEMORY_MIB, MIN_BOOT_TIMEOUT_SECS, SpecIssue, TARGET_HOST, VCPUS,
    artifact_hint, check, check_targets, compile_pattern, is_env_name, notes,
};
pub use detect::{DETECT_READS, Detection, FolderView, detect};
pub use model::{
    Artifact, BootFrom, DEFAULT_RUN_TIMEOUT_SECS, DEFAULT_STEP_TIMEOUT_SECS, EnvValue, ExitCodes,
    Expect, Family, Helper, LoginTo, MAX_TIMEOUT_SECS, MIN_SCHEMA_VERSION, NetworkFault,
    OutputExpect, PowerFault, Project, SCHEMA_VERSION, Shell, Step, Suite, Target, VmSize,
};
pub use schema::{SCHEMA_ID, json_schema};
pub use starter::starter;

use sha2::{Digest, Sha256};

/// Largest suite document accepted, in bytes.
pub const MAX_DOCUMENT_BYTES: usize = 1 << 20;

/// Parses a YAML suite. Unknown fields, duplicate keys and wrong types are
/// refused with the line and column. This checks only the shape; call
/// [`check`] next.
pub fn parse(yaml: &str) -> Result<Suite, SpecIssue> {
    if yaml.len() > MAX_DOCUMENT_BYTES {
        return Err(SpecIssue::new(
            "",
            format!("the document is larger than {MAX_DOCUMENT_BYTES} bytes"),
        ));
    }
    let mut options = serde_saphyr::Options::default();
    // `yes`/`no`/`on`/`off` stay strings; only true/false are booleans.
    options.strict_booleans = true;
    options.with_snippet = false;
    serde_saphyr::from_str_with_options::<Suite>(yaml, options).map_err(|e| {
        let text = e.to_string();
        let mut message = first_line(&text).to_owned();
        if let Some(l) = e.location() {
            let at = format!("line {}, column {}", l.line(), l.column());
            // The parser ends some messages with the same location.
            if let Some(stripped) = message.strip_suffix(&format!(" at {at}")) {
                message = stripped.to_owned();
            }
            message = format!("{at}: {message}");
        }
        SpecIssue::new("", message)
    })
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or(s).trim()
}

/// Parses and checks a document in one go; the target check is left to
/// the caller.
pub fn load(yaml: &str) -> Result<Suite, Vec<SpecIssue>> {
    let suite = parse(yaml).map_err(|e| vec![e])?;
    let issues = check(&suite);
    if issues.is_empty() {
        Ok(suite)
    } else {
        Err(issues)
    }
}

/// Writes a suite as YAML. Loading the result gives the same suite (the
/// editor round trip of ADR-0023); comments and key order of the original
/// are not kept.
pub fn to_yaml(suite: &Suite) -> String {
    serde_saphyr::to_string(suite).expect("a suite always serializes")
}

/// The canonical form: compact JSON with fields in model order, maps
/// sorted, defaults omitted, and secret environment values replaced by
/// `"<secret>"` so that neither the form nor its hash reveals them.
pub fn canonical_json(suite: &Suite) -> String {
    let mut redacted = suite.clone();
    redact(&mut redacted.env);
    for step in redacted.setup.iter_mut().chain(redacted.steps.iter_mut()) {
        redact(&mut step.env);
    }
    serde_json::to_string(&redacted).expect("a suite always serializes")
}

fn redact(env: &mut std::collections::BTreeMap<String, EnvValue>) {
    for v in env.values_mut() {
        if v.secret {
            v.value = "<secret>".to_owned();
        }
    }
}

/// `sha256:<hex>` of [`canonical_json`]; recorded with every run (R-011).
/// Formatting, comments and key order of the YAML do not change it.
pub fn spec_hash(suite: &Suite) -> String {
    let digest = Sha256::digest(canonical_json(suite).as_bytes());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    format!("sha256:{hex}")
}

#[cfg(test)]
mod tests;
