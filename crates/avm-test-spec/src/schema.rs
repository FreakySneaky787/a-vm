// SPDX-License-Identifier: Apache-2.0

//! The JSON Schema of suite schema v1 (ADR-0023, D8; Phase 3 slice 8).
//!
//! Written by hand from the model in `model.rs` and kept in step with it by
//! tests that run every suite fixture through a real JSON Schema validator.
//! Editors (Phase 5's GUI, YAML editors with schema support) use it for
//! the shape of a suite. It cannot express every rule: `check` and
//! `check_targets` stay the authority (see the schema's description).

use serde_json::{Value, json};

use crate::check::{
    MAX_ARTIFACTS, MAX_NAME_CHARS, MAX_PATH_BYTES, MAX_PATTERNS, MAX_STEPS, MAX_TARGETS,
};
use crate::model::{MAX_TIMEOUT_SECS, MIN_SCHEMA_VERSION, SCHEMA_VERSION};

/// The `$id` of the schema.
pub const SCHEMA_ID: &str = "https://a-vm.invalid/schemas/test-suite-v1.json";

/// The JSON Schema (draft 2020-12) of a v1 suite.
pub fn json_schema() -> Value {
    let label = json!({
        "type": "string", "minLength": 1, "maxLength": MAX_NAME_CHARS,
        "pattern": "^[^\\u0000-\\u001f\\u007f]*$"
    });
    let guest_path = json!({
        "type": "string", "minLength": 1, "maxLength": MAX_PATH_BYTES,
        "pattern": "^[^\\u0000]*$"
    });
    let timeout = json!({"type": "integer", "minimum": 1, "maximum": MAX_TIMEOUT_SECS});
    let family = json!({"enum": ["linux", "windows"]});
    let env = json!({
        "type": "object",
        "propertyNames": {"pattern": "^[A-Za-z_][A-Za-z0-9_]*$"},
        "additionalProperties": {"$ref": "#/$defs/env_value"}
    });
    let patterns = json!({
        "type": "array", "maxItems": MAX_PATTERNS,
        "items": {"type": "string", "minLength": 1}
    });
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": SCHEMA_ID,
        "title": "A-VM test suite, schemas 1 to 3",
        "description": "The shape of an A-VM test suite. `avm test validate` \
            also checks what a schema cannot: that each target names a ready template \
            whose guest family fits the steps' `when` and `shell`, that `matches` \
            patterns compile, the size of each command, and that the project directory \
            exists.",
        "type": "object",
        "additionalProperties": false,
        "required": ["schema", "name", "targets", "steps"],
        "properties": {
            "schema": {"enum": (MIN_SCHEMA_VERSION..=SCHEMA_VERSION).collect::<Vec<_>>()},
            "name": label.clone(),
            "description": {"type": "string"},
            "project": {
                "type": "object",
                "additionalProperties": false,
                "required": ["path"],
                "properties": {
                    "path": {"type": "string", "minLength": 1, "pattern": "^[^\\u0000]*$"},
                    "dest": guest_path.clone(),
                    "exclude": {
                        "type": "array",
                        "items": {"type": "string", "minLength": 1, "pattern": "^[^\\u0000]*$"}
                    }
                }
            },
            "targets": {
                "type": "array", "minItems": 1, "maxItems": MAX_TARGETS,
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["template"],
                    "properties": {
                        "template": {"type": "string", "minLength": 1},
                        "name": label.clone()
                    }
                }
            },
            "env": env.clone(),
            "setup": {"type": "array", "maxItems": MAX_STEPS, "items": {"$ref": "#/$defs/step"}},
            "steps": {
                "type": "array", "minItems": 1, "maxItems": MAX_STEPS,
                "items": {"$ref": "#/$defs/step"}
            },
            "artifacts": {
                "type": "array", "maxItems": MAX_ARTIFACTS,
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["path"],
                    "properties": {"path": guest_path.clone(), "when": family.clone()}
                }
            },
            "timeout_secs": timeout.clone(),
            "preserve_on_failure": {"type": "boolean"}
        },
        "$defs": {
            "env_value": {
                "oneOf": [
                    {"type": ["string", "number", "boolean"]},
                    {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["value"],
                        "properties": {
                            "value": {"type": "string"},
                            "secret": {"type": "boolean"}
                        }
                    }
                ]
            },
            "output": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "contains": patterns.clone(),
                    "not_contains": patterns.clone(),
                    "matches": patterns
                }
            },
            "step": {
                "type": "object",
                "additionalProperties": false,
                "oneOf": [
                    {"required": ["run"], "not": {"anyOf": [
                        {"required": ["script"]}, {"required": ["shell"]}
                    ]}},
                    {"required": ["script"], "not": {"required": ["run"]}},
                    {"required": ["serial"]},
                    {"required": ["serial_matches"]},
                    {"required": ["screenshot"]},
                    {"required": ["keys"]},
                    {"required": ["boot"]}
                ],
                "properties": {
                    "name": label,
                    "when": family,
                    "run": {
                        "type": "array", "minItems": 1,
                        "prefixItems": [{"type": "string", "minLength": 1}],
                        "items": {"type": "string", "pattern": "^[^\\u0000]*$"}
                    },
                    "script": {"type": "string", "pattern": "\\S"},
                    "shell": {"enum": ["sh", "powershell", "bash"]},
                    "serial": {"type": "string", "minLength": 1},
                    "serial_matches": {"type": "string", "minLength": 1},
                    "screenshot": {"type": "string", "pattern": "^[A-Za-z0-9_-]{1,64}$"},
                    "keys": {
                        "type": "array", "minItems": 1, "maxItems": crate::check::MAX_KEYS,
                        "items": {"type": "string", "pattern": "^[a-z0-9_]+(-[a-z0-9_]+)*$", "maxLength": 40}
                    },
                    "when_still": {"type": "boolean"},
                    "boot": {"enum": ["disk"]},
                    "cwd": guest_path.clone(),
                    "env": env,
                    "timeout_secs": timeout,
                    "expect": {
                        "type": "object",
                        "additionalProperties": false,
                        "properties": {
                            "exit_code": {
                                "oneOf": [
                                    {"type": "integer", "minimum": -2147483648, "maximum": 2147483647},
                                    {
                                        "type": "array", "minItems": 1,
                                        "items": {"type": "integer", "minimum": -2147483648, "maximum": 2147483647}
                                    }
                                ]
                            },
                            "stdout": {"$ref": "#/$defs/output"},
                            "stderr": {"$ref": "#/$defs/output"},
                            "files": {"type": "array", "items": guest_path}
                        }
                    },
                    "continue_on_failure": {"type": "boolean"}
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORDCOUNT: &str = include_str!("../../../examples/wordcount/suite.yaml");
    const RICH: &str = "schema: 1
name: rich
description: every field once
project: {path: ., dest: src, exclude: [target, '*.log']}
targets: [{template: deb, name: debian}, {template: win11}]
env: {A: x, N: 3, B: true, TOKEN: {value: s, secret: true}}
setup:
  - {name: deps, when: linux, run: [sh, -c, 'true'], timeout_secs: 60}
steps:
  - name: build
    run: [make, all]
    cwd: src
    env: {CC: gcc}
    continue_on_failure: true
    expect:
      exit_code: [0, 2]
      stdout: {contains: [ok], not_contains: [error], matches: ['^ok$']}
      stderr: {contains: [w]}
      files: [out/a.txt]
  - {script: 'Write-Output hi', shell: powershell, when: windows, expect: {exit_code: 0}}
  - {script: 'echo hi'}
artifacts: [{path: out}, {path: 'C:/logs', when: windows}]
timeout_secs: 3600
preserve_on_failure: true
";

    fn validator() -> jsonschema::Validator {
        jsonschema::draft202012::new(&json_schema()).expect("the schema compiles")
    }

    fn as_json(yaml: &str) -> Value {
        serde_saphyr::from_str(yaml).unwrap_or_else(|e| panic!("{e}: {yaml}"))
    }

    #[test]
    fn valid_suites_match_the_schema() {
        let v = validator();
        for yaml in [
            WORDCOUNT,
            RICH,
            "schema: 1\nname: t\ntargets: [{template: deb}]\nsteps: [{run: [x]}]\n",
            "schema: 1\nname: t\ntargets: [{template: deb}]\nsteps: [{script: x, shell: bash}]\n",
        ] {
            crate::parse(yaml).unwrap();
            let doc = as_json(yaml);
            let errors: Vec<String> = v.iter_errors(&doc).map(|e| e.to_string()).collect();
            assert!(errors.is_empty(), "{errors:?} for\n{yaml}");
        }
    }

    #[test]
    fn malformed_suites_do_not() {
        let v = validator();
        let base = "schema: 1\nname: t\ntargets: [{template: deb}]\n";
        for yaml in [
            format!("{base}steps: [{{run: [x]}}]\ncolour: red\n"),
            format!("{base}steps: [{{run: [x], retries: 3}}]\n"),
            "schema: 4\nname: t\ntargets: [{template: deb}]\nsteps: [{run: [x]}]\n".into(),
            "schema: 1\nname: ''\ntargets: [{template: deb}]\nsteps: [{run: [x]}]\n".into(),
            "schema: 1\nname: t\ntargets: []\nsteps: [{run: [x]}]\n".into(),
            "schema: 1\nname: t\nsteps: [{run: [x]}]\n".into(),
            "schema: 1\nname: t\ntargets: [{template: ''}]\nsteps: [{run: [x]}]\n".into(),
            format!("{base}steps: []\n"),
            format!("{base}steps: [{{}}]\n"),
            format!("{base}steps: [{{run: [x], script: y}}]\n"),
            format!("{base}steps: [{{run: []}}]\n"),
            format!("{base}steps: [{{run: ['']}}]\n"),
            format!("{base}steps: [{{run: [x], shell: sh}}]\n"),
            format!("{base}steps: [{{script: '  '}}]\n"),
            format!("{base}steps: [{{script: x, shell: zsh}}]\n"),
            format!("{base}steps: [{{run: [x], when: macos}}]\n"),
            format!("{base}steps: [{{run: [x], timeout_secs: 0}}]\n"),
            format!("{base}timeout_secs: 86401\nsteps: [{{run: [x]}}]\n"),
            format!("{base}env: {{1A: x}}\nsteps: [{{run: [x]}}]\n"),
            format!("{base}env: {{A: {{value: x, hidden: true}}}}\nsteps: [{{run: [x]}}]\n"),
            format!("{base}steps: [{{run: [x], env: {{A-B: x}}}}]\n"),
            format!("{base}steps: [{{run: [x], expect: {{exit_code: []}}}}]\n"),
            format!("{base}steps: [{{run: [x], expect: {{exit_code: x}}}}]\n"),
            format!("{base}steps: [{{run: [x], expect: {{stderr: {{contains: ['']}}}}}}]\n"),
            format!("{base}steps: [{{run: [x], expect: {{files: ['']}}}}]\n"),
            format!("{base}steps: [{{run: [x]}}]\nartifacts: [{{path: ''}}]\n"),
            format!("{base}steps: [{{run: [x]}}]\nproject: {{dest: x}}\n"),
            format!("{base}steps: [{{run: [x]}}]\npreserve_on_failure: maybe\n"),
        ] {
            let doc = as_json(&yaml);
            assert!(!v.is_valid(&doc), "the schema accepts\n{yaml}");
            // The model refuses them too: parsing or the static checks.
            let refused = crate::parse(&yaml).map(|s| crate::check(&s));
            assert!(
                refused.as_ref().map_or(true, |issues| !issues.is_empty()),
                "the model accepts\n{yaml}"
            );
        }
    }

    #[test]
    fn the_exported_schema_accepts_a_schema_2_suite() {
        let doc = as_json(
            "schema: 2
name: iso
targets: [{template: simple-os}]
steps:
  - {serial: 'done failed=0', timeout_secs: 420}
  - {serial_matches: 'state (running|degraded)'}
  - {keys: [ret], when_still: true}
  - {screenshot: desktop}
",
        );
        assert!(validator().is_valid(&doc));
        let both = as_json(
            "schema: 2\nname: x\ntargets: [{template: d}]\nsteps: [{serial: a, run: [x]}]\n",
        );
        assert!(!validator().is_valid(&both));
    }

    #[test]
    fn the_exported_schema_accepts_a_boot_step() {
        let suite = |boot: &str| {
            as_json(&format!(
                "schema: 3\nname: i\ntargets: [{{template: iso}}]\nsteps: [{boot}, {{serial: up}}]\n"
            ))
        };
        assert!(validator().is_valid(&suite("{boot: disk, timeout_secs: 300}")));
        for bad in ["{boot: cdrom}", "{boot: disk, keys: [ret]}"] {
            assert!(!validator().is_valid(&suite(bad)), "{bad}");
        }
    }

    #[test]
    fn the_schema_names_its_version_and_limits() {
        let s = json_schema();
        assert_eq!(s["$id"], SCHEMA_ID);
        assert_eq!(
            s["properties"]["schema"]["enum"],
            serde_json::json!([1, 2, 3])
        );
        assert_eq!(s["properties"]["targets"]["maxItems"], MAX_TARGETS);
        assert!(
            s["description"]
                .as_str()
                .unwrap()
                .contains("avm test validate")
        );
    }
}
