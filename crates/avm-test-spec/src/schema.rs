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
    MAX_ARTIFACTS, MAX_HELPERS, MAX_HOST_NAME_BYTES, MAX_NAME_CHARS, MAX_PATH_BYTES, MAX_PATTERNS,
    MAX_STEPS, MAX_TARGETS,
};
use crate::model::{
    DEFAULT_RUN_TIMEOUT_SECS, DEFAULT_STEP_TIMEOUT_SECS, MAX_TIMEOUT_SECS, MIN_SCHEMA_VERSION,
    Project, SCHEMA_VERSION,
};

/// The `$id` of the schema.
pub const SCHEMA_ID: &str = "https://a-vm.invalid/schemas/test-suite-v1.json";

/// `schema` with what it is for, for whoever writes a suite with it.
fn said(text: impl Into<String>, mut schema: Value) -> Value {
    schema["description"] = Value::String(text.into());
    schema
}

/// The JSON Schema (draft 2020-12) of a suite.
pub fn json_schema() -> Value {
    let size = |(min, max): (u32, u32)| json!({"type": "integer", "minimum": min, "maximum": max});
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
    let helper = json!({
        "type": "string", "pattern": "^[a-z]([a-z0-9-]*[a-z0-9])?$",
        "maxLength": MAX_HOST_NAME_BYTES
    });
    let env = json!({
        "type": "object",
        "propertyNames": {"pattern": "^[A-Za-z_][A-Za-z0-9_]*$"},
        "additionalProperties": {"$ref": "#/$defs/env_value"}
    });
    let yes_no = json!({"type": "boolean"});
    let template = said(
        "The name of a ready template, or the beginning of its id (`template_list`, `avm \
         template list`).",
        json!({"type": "string", "minLength": 1}),
    );
    let vcpus = said(
        "How many processors the VM gets. Default: the template's. Needs schema 4.",
        size(crate::check::VCPUS),
    );
    let memory = said(
        "The VM's memory in MiB. Default: the template's. Needs schema 4.",
        size(crate::check::MEMORY_MIB),
    );
    let dest = Project::DEFAULT_DEST;
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": SCHEMA_ID,
        "title": "A-VM test suite, schemas 1 to 4",
        "description": format!("The shape of an A-VM test suite, a YAML file. For every target, \
            A-VM starts a VM from its template, copies the project's folder into it, runs \
            `setup` and `steps` in order, brings the `artifacts` back and deletes the VM. \
            Paths in the guest: `run`, `script` and `open` work in the project's folder there \
            (`{dest}` in the home folder of the guest's account, or the project's `dest`), and \
            `expect.files` starts there, too; a relative `dest`, `cwd` or path in `artifacts` \
            starts in the home folder itself, and `~` is an ordinary name in them. `avm test validate` \
            also checks what a schema cannot: that each target names a ready template \
            whose guest family fits the steps' `when` and `shell`, that `matches` \
            patterns compile, the size of each command, and that the project directory \
            exists."),
        "examples": [example()],
        "type": "object",
        "additionalProperties": false,
        "required": ["schema", "name", "targets", "steps"],
        "properties": {
            "schema": said(
                format!("The version of this format. Write {SCHEMA_VERSION}, the newest: it has \
                    every field. Older suites keep their number and lack fields: `serial`, \
                    `serial_matches`, `screenshot` and `keys` came with 2, `boot` with 3, and \
                    `helpers`, `on`, `vcpus`, `memory_mib`, `login`, `open`, `input`, `network` \
                    and `power` with 4."),
                json!({"enum": (MIN_SCHEMA_VERSION..=SCHEMA_VERSION).collect::<Vec<_>>()}),
            ),
            "name": said("The suite's name, in lists and reports.", label.clone()),
            "description": said("What the suite is for; for people.", json!({"type": "string"})),
            "project": said(
                "The folder on this computer that is copied into every VM before `setup`. \
                 Without it, steps work in the home folder of the guest's account.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["path"],
                    "properties": {
                        "path": said(
                            "The folder on this computer. A relative path starts in the folder \
                             of the suite's file; `.` is that folder itself.",
                            json!({"type": "string", "minLength": 1, "pattern": "^[^\\u0000]*$"}),
                        ),
                        "dest": said(
                            format!("The folder in the guest that the copy gets, and in which \
                                the steps run. A relative path starts in the home folder of \
                                the guest's account. Default: `{dest}`."),
                            guest_path.clone(),
                        ),
                        "exclude": said(
                            "What is not copied, such as build output. A pattern without `/` \
                             matches a name at every depth (`target`, `*.log`); one with `/` \
                             starts at the project's folder, and `**` in it stands for any \
                             folders (`out/**`).",
                            json!({
                                "type": "array",
                                "items": {
                                    "type": "string", "minLength": 1, "pattern": "^[^\\u0000]*$"
                                }
                            }),
                        )
                    }
                }),
            ),
            "targets": said(
                "Where the suite runs: once for each target, in a fresh VM from its template.",
                json!({
                    "type": "array", "minItems": 1, "maxItems": MAX_TARGETS,
                    "items": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["template"],
                        "properties": {
                            "template": template.clone(),
                            "name": said(
                                "What reports call the target. Default: its template as written \
                                 here.",
                                label.clone(),
                            ),
                            "vcpus": vcpus.clone(),
                            "memory_mib": memory.clone()
                        }
                    }
                }),
            ),
            "helpers": said(
                "Further VMs that every target gets, such as a server that the tests talk to. \
                 The VMs of a target share a private network and find each other by name; the \
                 target's own VM is called `target`. The project's folder is copied into each. \
                 Needs schema 4.",
                json!({
                    "type": "array", "maxItems": MAX_HELPERS,
                    "items": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["name", "template"],
                        "properties": {
                            "name": said(
                                "What `on` calls it, and its host name in every VM of the \
                                 target.",
                                helper.clone(),
                            ),
                            "template": template,
                            "vcpus": vcpus,
                            "memory_mib": memory
                        }
                    }
                }),
            ),
            "env": said(
                "Environment variables of every step. A step's own `env` wins.",
                env.clone(),
            ),
            "setup": said(
                "Preparation before `steps`, such as installing tools. If one of these fails, \
                 the target ends as `error`, not `failed`: nothing was tested.",
                json!({
                    "type": "array", "maxItems": MAX_STEPS, "items": {"$ref": "#/$defs/step"}
                }),
            ),
            "steps": said(
                "The tests, in order. After one that fails, the rest is skipped, unless it has \
                 `continue_on_failure`.",
                json!({
                    "type": "array", "minItems": 1, "maxItems": MAX_STEPS,
                    "items": {"$ref": "#/$defs/step"}
                }),
            ),
            "artifacts": said(
                "Files and folders that are copied from the guest to the run's folder on this \
                 computer after the steps, whatever their result. Pictures of `screenshot` \
                 steps are kept there anyway.",
                json!({
                    "type": "array", "maxItems": MAX_ARTIFACTS,
                    "items": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["path"],
                        "properties": {
                            "path": said(
                                format!("A file or folder in the guest. A relative path starts \
                                    in the home folder of the guest's account, NOT in the \
                                    project's folder where the steps run: a file `out.txt` that \
                                    a step wrote there is `{dest}/out.txt`, or `dest` in place \
                                    of `{dest}`. If it does not exist, the target ends as \
                                    `error`."),
                                guest_path.clone(),
                            ),
                            "when": said(
                                "Only from targets with this system. Default: from all.",
                                family.clone(),
                            ),
                            "on": said(
                                "The helper it is on. Default: the target's own VM. Needs \
                                 schema 4.",
                                helper.clone(),
                            )
                        }
                    }
                }),
            ),
            "timeout_secs": said(
                format!("How many seconds the whole run of one target may take. Default: \
                    {DEFAULT_RUN_TIMEOUT_SECS}."),
                timeout.clone(),
            ),
            "preserve_on_failure": said(
                "Keep the VMs of a target that did not pass, to look into them. Default: \
                 `false`, they are deleted.",
                yes_no.clone(),
            )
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
                            "value": said("The variable's value.", json!({"type": "string"})),
                            "secret": said(
                                "`true`: A-VM writes the value into no report and no log (a \
                                 command that prints it still does), and \
                                 `type: {secret: NAME}` can type it. Default: `false`.",
                                yes_no.clone(),
                            )
                        }
                    }
                ]
            },
            "output": output_schema(),
            "action": action_schema(),
            "step": step_schema(&label, &guest_path, &timeout, &family, &helper, &env)
        }
    })
}

/// A suite that shows how the parts fit together; a test runs it through
/// the parser and the checks.
fn example() -> Value {
    json!({
        "schema": SCHEMA_VERSION,
        "name": "editor",
        "project": {"path": ".", "dest": "editor", "exclude": ["out"]},
        "targets": [{"template": "win11"}],
        "steps": [
            {
                "name": "build",
                "script": "./build.ps1",
                "expect": {"stdout": {"contains": ["done"]}, "files": ["out/editor.exe"]}
            },
            {"name": "log in", "login": "desktop"},
            {"name": "start it", "open": ["out/editor.exe", "notes.txt"]},
            {
                "name": "write and save",
                "when_still": true,
                "input": [{"click": [300, 200]}, {"type": "Hello"}, {"keys": ["ctrl-s"]}]
            },
            {"name": "how it looks", "when_still": true, "screenshot": "saved"},
            {
                "name": "the text is in the file",
                "script": "if ((Get-Content notes.txt -Raw) -cne 'Hello') { exit 1 }"
            }
        ],
        "artifacts": [{"path": "editor/notes.txt"}]
    })
}

/// What a command's output must have.
fn output_schema() -> Value {
    let patterns = json!({
        "type": "array", "maxItems": MAX_PATTERNS,
        "items": {"type": "string", "minLength": 1}
    });
    json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "contains": said("Every one of these texts is in the output.", patterns.clone()),
            "not_contains": said("None of these texts is in the output.", patterns.clone()),
            "matches": said(
                "Every one of these regular expressions matches somewhere in the output.",
                patterns,
            )
        }
    })
}

/// One action of the mouse or the keyboard.
fn action_schema() -> Value {
    let point = |what: &str| {
        said(
            format!("{what}: [x, y] in pixels of the picture, from its top left."),
            json!({
                "type": "array", "minItems": 2, "maxItems": 2,
                "items": {"type": "integer", "minimum": 0, "maximum": u32::MAX}
            }),
        )
    };
    let chords = json!({
        "type": "array", "minItems": 1,
        "items": {"type": "string", "pattern": "^[a-z0-9_]+(-[a-z0-9_]+)*$"}
    });
    let notches = |way: &str| {
        said(
            format!("How many notches the wheel turns {way}."),
            json!({"type": "integer", "minimum": 1, "maximum": 50}),
        )
    };
    json!({
        "type": "object", "minProperties": 1, "maxProperties": 1,
        "additionalProperties": false,
        "properties": {
            "click": said("A click: [x, y] for one with the left button, or an object with \
                more.", json!({"oneOf": [
                point("Where"),
                {
                    "type": "object", "additionalProperties": false,
                    "oneOf": [{"required": ["at"]}, {"required": ["picture"]}],
                    "properties": {
                        "at": point("Where"),
                        "picture": said(
                            format!("Instead of `at`: click the middle of the place where the \
                                screen shows this excerpt. {PICTURE} The click waits for it as \
                                a step with `shows` does, and fails if it is in more than one \
                                place."),
                            picture_file(),
                        ),
                        "button": said(
                            "The mouse button. Default: `left`.",
                            json!({"enum": ["left", "right", "middle"]}),
                        ),
                        "count": said(
                            "2 is a double click. Default: 1.",
                            json!({"type": "integer", "minimum": 1, "maximum": 3}),
                        ),
                        "hold": said(
                            "Keys that are down meanwhile, such as `ctrl`.",
                            json!({"type": "array", "items": chords["items"].clone()}),
                        )
                    }
                }
            ]})),
            "move": point("Where the pointer goes"),
            "drag": said("Drag with the left button.", json!({
                "type": "object", "additionalProperties": false,
                "required": ["from", "to"],
                "properties": {"from": point("The start"), "to": point("The end")}
            })),
            "scroll": said("Turn the wheel: `at`, and either `up` or `down`.", json!({
                "type": "object", "additionalProperties": false, "required": ["at"],
                "minProperties": 2, "maxProperties": 2,
                "properties": {
                    "at": point("Where the pointer is"),
                    "up": notches("up"),
                    "down": notches("down")
                }
            })),
            "type": said("Text to type as on a US keyboard, ASCII only; a line break is the \
                Enter key. `{secret: NAME}` types the value of a secret entry of `env`.",
                json!({"oneOf": [
                {"type": "string", "pattern": "^[\\t\\n -~]+$"},
                {
                    "type": "object", "additionalProperties": false,
                    "required": ["secret"],
                    "properties": {
                        "secret": said(
                            "The name of an entry of `env` with `secret: true`.",
                            json!({"type": "string", "pattern": "^[A-Za-z_][A-Za-z0-9_]*$"}),
                        )
                    }
                }
            ]})),
            "keys": said(KEYS, chords),
            "wait": said("Milliseconds to wait before the next action.", json!({
                "type": "integer", "minimum": 1, "maximum": crate::input::MAX_WAIT_MS
            }))
        }
    })
}

/// What both fields for an excerpt say.
const PICTURE: &str = "A PNG file on this computer, not in the guest; a relative path starts in \
    the folder of the suite's file.";

fn picture_file() -> Value {
    json!({"type": "string", "pattern": "^[^\\u0000]+$"})
}

const KEYS: &str = "Keys to press one after the other, by QEMU's names: ret, esc, tab, spc, \
    backspace, delete, up, down, left, right, home, end, pgup, pgdn, f1 to f12, meta_l (Windows \
    key), a to z, 0 to 9. Join keys that are pressed together with -: ctrl-s, ctrl-alt-f2.";

/// One step of `setup` or `steps`.
fn step_schema(
    label: &Value,
    guest_path: &Value,
    timeout: &Value,
    family: &Value,
    helper: &Value,
    env: &Value,
) -> Value {
    let words = json!({
        "type": "array", "minItems": 1,
        "prefixItems": [{"type": "string", "minLength": 1}],
        "items": {"type": "string", "pattern": "^[^\\u0000]*$"}
    });
    let code = json!({"type": "integer", "minimum": i32::MIN, "maximum": i32::MAX});
    json!({
        "description": "One thing to do: exactly one of `run`, `script`, `open`, `login`, \
            `input`, `shows`, `screenshot`, `keys`, `serial`, `serial_matches`, `boot`, \
            `network` and `power`. `run` and `script` are commands, and `expect` says what they must do; the \
            others pass or fail by themselves.",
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
            {"required": ["shows"]},
            {"required": ["boot"]},
            {"required": ["network"]},
            {"required": ["power"]},
            {"required": ["login"]},
            {"required": ["open"]},
            {"required": ["input"]}
        ],
        "properties": {
            "name": said("What reports call the step. Default: `step 1` and so on.", label.clone()),
            "when": said(
                "Only on targets with this system. Default: on all.",
                family.clone(),
            ),
            "on": said(
                "The helper whose VM the step works in. Default: the target's own VM. Needs \
                 schema 4.",
                helper.clone(),
            ),
            "run": said(
                "A program and its arguments, passed on as they are, without a shell. What it \
                 leaves running ends with the step.",
                words.clone(),
            ),
            "script": said(
                "Command lines for `shell`.",
                json!({"type": "string", "pattern": "\\S"}),
            ),
            "shell": said(
                "What runs `script`. Default: `sh` in Linux guests, `powershell` in Windows \
                 guests, where `bash` needs Git for Windows.",
                json!({"enum": ["sh", "powershell", "bash"]}),
            ),
            "serial": said(
                "Wait until this text has appeared on the guest's first serial port.",
                json!({"type": "string", "minLength": 1}),
            ),
            "serial_matches": said(
                "Wait until this regular expression matches what appeared on the guest's first \
                 serial port.",
                json!({"type": "string", "minLength": 1}),
            ),
            "screenshot": said(
                "Keep a picture of the screen as `screenshot-<this name>.png` with the run's \
                 artifacts. It is for people; `shows` checks what is on the screen.",
                json!({"type": "string", "pattern": "^[A-Za-z0-9_-]{1,64}$"}),
            ),
            "keys": said(KEYS, json!({
                "type": "array", "minItems": 1, "maxItems": crate::check::MAX_KEYS,
                "items": {
                    "type": "string", "pattern": "^[a-z0-9_]+(-[a-z0-9_]+)*$", "maxLength": 40
                }
            })),
            "shows": said(
                format!("Wait until the screen shows this excerpt, a small part of a picture of \
                    it, somewhere. {PICTURE} The step fails if the excerpt has not come within \
                    `timeout_secs`, and says where the screen came closest. Cut it from the \
                    inside of a window, without the pointer and the text cursor, at least 8 by \
                    8 pixels: it fits the same program at the same size, language and theme. \
                    Fully transparent pixels are not compared. If the pointer may stand on it, \
                    A-VM moves it away. Needs schema 4."),
                picture_file(),
            ),
            "login": said(
                "Open the desktop of a Windows guest, on which `open` starts programs. If it is \
                 open already, nothing happens. `input` needs only a screen, which a run's VMs \
                 get: it also works without this, for example in a Linux guest. Needs schema 4.",
                json!({"enum": ["desktop"]}),
            ),
            "open": said(
                "Start a program with its arguments on the open desktop of a Windows guest, or \
                 open a document, and leave it running. Like a command, it starts in the \
                 project's folder, or in `cwd`. Needs schema 4.",
                words,
            ),
            "input": said(
                "Use the mouse and the keyboard, one action after the other. The step says only \
                 that this was done; let `shows` or a command check what the program made of \
                 it. Needs schema 4.",
                json!({
                    "type": "array", "minItems": 1, "maxItems": crate::input::MAX_ACTIONS,
                    "items": {"$ref": "#/$defs/action"}
                }),
            ),
            "when_still": said(
                "With `input`, `keys` or `screenshot`: first wait until the screen has stood \
                 still for two seconds, for example because a window has opened. A blinking \
                 cursor counts as still. The step fails if that does not happen within \
                 `timeout_secs`. Default: `false`, at once. With `screenshot` it needs schema 4.",
                json!({"type": "boolean"}),
            ),
            "boot": said(
                "With an ISO template: turn the VM off, take the ISO out, and start what was \
                 installed on the disk. Needs schema 3.",
                json!({"enum": ["disk"]}),
            ),
            "network": said(
                "Break the connection between this VM and the target's others (`cut`), slow it \
                 down, or repair it (`restore`). Needs `helpers` and schema 4.",
                json!({"oneOf": [
                    {"enum": ["cut", "restore"]},
                    {
                        "type": "object", "minProperties": 1, "additionalProperties": false,
                        "properties": {
                            "delay_ms": said(
                                "Milliseconds by which everything from and to the VM is late.",
                                json!({
                                    "type": "integer", "minimum": 0,
                                    "maximum": crate::check::MAX_DELAY_MS
                                }),
                            ),
                            "loss_percent": said(
                                "How much of a hundred gets lost.",
                                json!({"type": "integer", "minimum": 0, "maximum": 99}),
                            )
                        }
                    }
                ]}),
            ),
            "power": said(
                "`cut` turns the VM off at once, as if its plug was pulled; `restore` starts it \
                 again and waits until it is ready. Needs schema 4.",
                json!({"enum": ["cut", "restore"]}),
            ),
            "cwd": said(
                "The folder in the guest in which `run`, `script` or `open` works. A relative \
                 path starts in the home folder of the guest's account, not in the project's \
                 folder. Default: the project's folder, or the home folder without `project`.",
                guest_path.clone(),
            ),
            "env": said(
                "Environment variables of `run`, `script` or `open`; for `input`, the secrets \
                 that it types.",
                env.clone(),
            ),
            "timeout_secs": said(
                format!("How many seconds the step may take. Default: \
                    {DEFAULT_STEP_TIMEOUT_SECS}."),
                timeout.clone(),
            ),
            "expect": said(
                "What `run` or `script` must do to pass. Default: end with exit code 0.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "exit_code": said(
                            "The exit code, or a list of those that are fine. Default: 0.",
                            json!({"oneOf": [
                                code.clone(),
                                {"type": "array", "minItems": 1, "items": code}
                            ]}),
                        ),
                        "stdout": said(
                            "What the output must have.",
                            json!({"$ref": "#/$defs/output"}),
                        ),
                        "stderr": said(
                            "What the error output must have.",
                            json!({"$ref": "#/$defs/output"}),
                        ),
                        "files": said(
                            "Files and folders that must exist in the guest afterwards. A \
                             relative path starts where the command ran.",
                            json!({"type": "array", "items": guest_path.clone()}),
                        )
                    }
                }),
            ),
            "continue_on_failure": said(
                "Go on with the next step even if this one fails; the target fails anyway. In \
                 `setup` it changes nothing: after a failed preparation nothing is tested. \
                 Default: `false`.",
                json!({"type": "boolean"}),
            )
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

    /// An agent writes a suite with nothing but this schema.
    #[test]
    fn every_field_says_what_it_is_for() {
        fn walk(at: &str, v: &Value, silent: &mut Vec<String>) {
            if let Some(fields) = v["properties"].as_object() {
                for (name, field) in fields {
                    if field["description"].as_str().is_none_or(|d| d.len() < 10) {
                        silent.push(format!("{at}.{name}"));
                    }
                }
            }
            match v {
                Value::Object(all) => {
                    for (key, v) in all {
                        walk(&format!("{at}/{key}"), v, silent);
                    }
                }
                Value::Array(all) => all.iter().for_each(|v| walk(at, v, silent)),
                _ => {}
            }
        }
        let mut silent = Vec::new();
        walk("", &json_schema(), &mut silent);
        assert_eq!(silent, Vec::<String>::new());
        // Whoever reads it does not know A-VM's internal documents.
        let text = json_schema().to_string();
        for internal in ["ADR", "docs/", "Phase", "slice"] {
            assert!(!text.contains(internal), "{internal}");
        }
    }

    #[test]
    fn the_examples_in_the_schema_are_valid() {
        let schema = json_schema();
        let examples = schema["examples"].as_array().unwrap();
        assert!(!examples.is_empty());
        for example in examples {
            assert!(validator().is_valid(example));
            let suite = crate::parse(&example.to_string()).unwrap();
            assert_eq!(crate::check(&suite), []);
            assert_eq!(crate::notes(&suite), []);
            assert_eq!(suite.schema, SCHEMA_VERSION);
        }
    }

    #[test]
    fn malformed_suites_do_not() {
        let v = validator();
        let base = "schema: 1\nname: t\ntargets: [{template: deb}]\n";
        for yaml in [
            format!("{base}steps: [{{run: [x]}}]\ncolour: red\n"),
            format!("{base}steps: [{{run: [x], retries: 3}}]\n"),
            "schema: 5\nname: t\ntargets: [{template: deb}]\nsteps: [{run: [x]}]\n".into(),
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
    fn the_exported_schema_accepts_helpers() {
        let suite = |helper: &str, step: &str| {
            as_json(&format!(
                "schema: 4\nname: i\ntargets: [{{template: d}}]\nhelpers: [{helper}]\n\
                 steps: [{step}]\nartifacts: [{{path: a, on: db}}]\n"
            ))
        };
        let (helper, step) = ("{name: db, template: d}", "{on: db, run: [x]}");
        assert!(validator().is_valid(&suite(helper, step)));
        for (helper, step) in [
            ("{name: DB, template: d}", step),
            ("{name: db}", step),
            ("{name: db, template: d, on: db}", step),
            (helper, "{on: 'a b', run: [x]}"),
        ] {
            assert!(
                !validator().is_valid(&suite(helper, step)),
                "{helper} {step}"
            );
        }
    }

    #[test]
    fn the_schema_names_its_version_and_limits() {
        let s = json_schema();
        assert_eq!(s["$id"], SCHEMA_ID);
        assert_eq!(
            s["properties"]["schema"]["enum"],
            serde_json::json!([1, 2, 3, 4])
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
