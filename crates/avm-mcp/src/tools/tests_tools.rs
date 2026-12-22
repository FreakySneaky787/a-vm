// SPDX-License-Identifier: Apache-2.0

//! Test tools: validate a suite, its JSON Schema, start a run and wait for
//! it, show, list, cancel and delete runs (ADR-0026, Phase 4 slice 4).
//! A run goes on in `avmd` whatever happens to the tool call; `test_run`
//! and `test_wait` wait at most 600 s per call (D6).

use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use super::{
    Ctx, Effect, Output, QUICK, Tool, ToolError, bool_arg, input, no_arguments, pick, reference,
    required, short, u64_arg,
};

pub(super) const VALIDATE: Tool = Tool {
    name: "test_validate",
    title: "Validate a test suite",
    description: "Check an A-VM test suite file (YAML, schema v1) without running it: \
        the schema, the targets' templates and the project directory. Returns each \
        finding with its field path. `file` is relative to the project directory or an \
        absolute path in a directory the user allowed. Read-only.",
    input_schema: file_input,
    output_schema: validate_schema,
    effect: Effect::ReadOnly,
    run: test_validate,
};

pub(super) const PROJECT_DETECT: Tool = Tool {
    name: "project_detect",
    title: "Propose a test suite for a project",
    description: "Look at a project folder's top level (Cargo.toml, package.json, \
        pyproject.toml or requirements.txt, go.mod, *.sln or *.csproj, Makefile) and \
        propose an A-VM test suite without targets: setup and test steps for Linux and \
        Windows guests, plus notes on what the guests still need. Nothing runs. `dir` is \
        relative to the project directory (default: the project directory itself) or an \
        absolute path in a directory the user allowed. Write the suite file yourself and \
        add targets (template_list). A `project.path` of `.` means the suite file's own \
        folder: write the suite into `dir`, or set `project.path` to `dir`. Read-only.",
    input_schema: detect_input,
    output_schema: detect_schema,
    effect: Effect::ReadOnly,
    run: project_detect,
};

pub(super) const STARTER: Tool = Tool {
    name: "test_starter",
    title: "Propose a test suite for an ISO template",
    description: "A suite with the first checks of a ready ISO template (kind `live_iso` in \
        template_list), as YAML that runs as it is: a screenshot of the live system and, \
        with a serial console login, its kernel and its failed services. Write it to a \
        file, add steps, then test_run. For a project folder use project_detect. \
        Read-only.",
    input_schema: starter_input,
    output_schema: starter_schema,
    effect: Effect::ReadOnly,
    run: test_starter,
};

pub(super) const SCHEMA: Tool = Tool {
    name: "test_schema",
    title: "Test suite JSON Schema",
    description: "The JSON Schema (draft 2020-12) of A-VM test suites, schema v1, to \
        write a suite file. Read-only.",
    input_schema: no_arguments,
    output_schema: any_object,
    effect: Effect::ReadOnly,
    run: test_schema,
};

pub(super) const RUN: Tool = Tool {
    name: "test_run",
    title: "Run a test suite",
    description: "Start a run of a test suite file: each target gets a disposable VM \
        from its template (deleted afterwards unless `preserve`), or with `vm` the \
        suite's one target runs in that existing, running VM. Returns at once with the \
        run's id, or after at most `wait_secs` (up to 600) with its state; call \
        test_wait to wait again. The run goes on in A-VM when the call returns.",
    input_schema: run_input,
    output_schema: run_schema,
    effect: Effect::Additive { idempotent: false },
    run: test_run,
};

pub(super) const WAIT: Tool = Tool {
    name: "test_wait",
    title: "Wait for a test run",
    description: "Wait until a test run has ended, at most `wait_secs` (default 300, up \
        to 600), and return its state, steps and check results; call again while it is \
        still `queued` or `running`. Cancelling this call cancels the run.",
    input_schema: wait_input,
    output_schema: run_schema,
    effect: Effect::ReadOnly,
    run: test_wait,
};

pub(super) const SHOW: Tool = Tool {
    name: "test_show",
    title: "Show a test run",
    description: "Show a test run: state, targets, steps with exit codes and check \
        results, and the paths of report.json and junit.xml. With `log_lines`, the end \
        of the output of steps that did not pass. Read-only.",
    input_schema: show_input,
    output_schema: run_schema,
    effect: Effect::ReadOnly,
    run: test_show,
};

pub(super) const RUNS: Tool = Tool {
    name: "test_runs",
    title: "List test runs",
    description: "List test runs, newest first, with suite and state. Read-only.",
    input_schema: runs_input,
    output_schema: runs_schema,
    effect: Effect::ReadOnly,
    run: test_runs,
};

pub(super) const CANCEL: Tool = Tool {
    name: "test_cancel",
    title: "Cancel a test run",
    description: "Cancel a queued or running test run: its command ends at once, its \
        remaining steps become `cancelled` and its disposable VMs are deleted. Returns \
        once the run has ended, after at most 120 s.",
    input_schema: run_ref_input,
    output_schema: run_schema,
    effect: Effect::Destructive { idempotent: true },
    run: test_cancel,
};

pub(super) const DELETE_RUN: Tool = Tool {
    name: "test_delete_run",
    title: "Delete a test run",
    description: "Delete an ended test run with its logs, artifacts and reports. Refused \
        while it runs or while a VM it kept exists. Cannot be undone.",
    input_schema: run_ref_input,
    output_schema: deleted_schema,
    effect: Effect::Destructive { idempotent: false },
    run: test_delete_run,
};

/// The longest wait of one call, and the default of `test_wait` (D6).
const MAX_WAIT_SECS: u64 = 600;
const DEFAULT_WAIT_SECS: u64 = 300;
/// How often a waiting call looks at the run.
const POLL: Duration = Duration::from_millis(500);
/// How long `test_cancel` waits for the cancelled run to end.
const CANCEL_WAIT: Duration = Duration::from_secs(120);
/// Log lines per step at most.
const MAX_LOG_LINES: u64 = 200;
/// Bytes read from the end of a step log at most.
const MAX_LOG_TAIL: u64 = 64 << 10;

fn any_object() -> Value {
    json!({ "type": "object" })
}

fn file_input() -> Value {
    input(
        json!({ "file": { "type": "string", "minLength": 1, "description": "The suite file." } }),
        &["file"],
    )
}

fn run_ref_input() -> Value {
    input(json!({ "run": reference("test run") }), &["run"])
}

fn validate_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "valid": { "type": "boolean" },
            "name": { "type": "string" },
            "spec_hash": { "type": "string" },
            "project_dir": { "type": "string" },
            "targets": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "name": { "type": "string" },
                        "template": { "type": "string" },
                        "family": { "type": "string" }
                    }
                }
            },
            "issues": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": { "path": { "type": "string" }, "message": { "type": "string" } },
                    "required": ["path", "message"]
                }
            }
        },
        "required": ["valid", "issues"]
    })
}

fn test_validate(ctx: &mut Ctx<'_>, args: &Map<String, Value>) -> Result<Output, ToolError> {
    let file = ctx.host_path(required(args, "file"), "file")?;
    let r = ctx.call("test.validate", json!({ "file": file }), QUICK)?;
    let mut v = pick(&r, &["valid", "name", "spec_hash", "project_dir", "issues"]);
    let targets: Vec<Value> = r["targets"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| Value::Object(pick(t, &["name", "template", "family"])))
        .collect();
    v.insert("targets".into(), json!(targets));
    let issues = r["issues"].as_array().map_or(&[][..], Vec::as_slice);
    let mut summary = if r["valid"] == true {
        format!(
            "suite {} is valid, {} target(s)",
            r["name"].as_str().unwrap_or("?"),
            targets.len()
        )
    } else {
        format!("suite is not valid, {} finding(s):", issues.len())
    };
    for i in issues {
        summary.push_str(&format!(
            "\n- {}: {}",
            i["path"].as_str().unwrap_or("?"),
            i["message"].as_str().unwrap_or("?")
        ));
    }
    Ok(Output {
        summary,
        structured: Value::Object(v),
    })
}

fn detect_input() -> Value {
    input(
        json!({ "dir": { "type": "string", "description": "The project folder; default the project directory." } }),
        &[],
    )
}

fn detect_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "dir": { "type": "string" },
            "kinds": { "type": "array", "items": { "type": "string" } },
            "suggestion": { "type": "object" },
            "notes": { "type": "array", "items": { "type": "string" } }
        },
        "required": ["dir", "kinds", "suggestion", "notes"]
    })
}

fn starter_input() -> Value {
    input(
        json!({ "template": { "type": "string", "minLength": 1, "description": "The ISO template's name or id." } }),
        &["template"],
    )
}

fn starter_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "template": { "type": "string" },
            "yaml": { "type": "string" }
        },
        "required": ["template", "yaml"]
    })
}

fn test_starter(ctx: &mut Ctx<'_>, args: &Map<String, Value>) -> Result<Output, ToolError> {
    let r = ctx.call(
        "test.starter",
        json!({ "template": args["template"] }),
        QUICK,
    )?;
    Ok(Output {
        summary: format!(
            "a suite for ISO template {} in `yaml`:\n{}",
            r["template"].as_str().unwrap_or("?"),
            r["yaml"].as_str().unwrap_or("")
        ),
        structured: Value::Object(pick(&r, &["template", "yaml"])),
    })
}

fn project_detect(ctx: &mut Ctx<'_>, args: &Map<String, Value>) -> Result<Output, ToolError> {
    let raw = args.get("dir").and_then(Value::as_str).unwrap_or("");
    let dir = ctx.host_path(raw, "dir")?;
    let r = ctx.call("project.detect", json!({ "dir": dir }), QUICK)?;
    let v = pick(&r, &["dir", "kinds", "suggestion", "notes"]);
    let kinds: Vec<&str> = r["kinds"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut summary = if kinds.is_empty() {
        format!("nothing recognised in {}", r["dir"].as_str().unwrap_or("?"))
    } else {
        format!(
            "{}: {}; proposed suite in `suggestion` (add targets)",
            r["dir"].as_str().unwrap_or("?"),
            kinds.join(", ")
        )
    };
    for note in r["notes"].as_array().into_iter().flatten() {
        summary.push_str(&format!("\n- {}", note.as_str().unwrap_or("?")));
    }
    Ok(Output {
        summary,
        structured: Value::Object(v),
    })
}

fn test_schema(ctx: &mut Ctx<'_>, _args: &Map<String, Value>) -> Result<Output, ToolError> {
    let schema = ctx.call("test.schema", json!({}), QUICK)?;
    Ok(Output {
        summary: format!(
            "JSON Schema of A-VM test suites:\n{}",
            serde_json::to_string_pretty(&schema).unwrap_or_default()
        ),
        structured: schema,
    })
}

fn run_input() -> Value {
    input(
        json!({
            "file": { "type": "string", "minLength": 1, "description": "The suite file." },
            "preserve": {
                "type": "boolean",
                "description": "Keep the disposable VMs of failed targets for inspection."
            },
            "vm": {
                "type": "string", "minLength": 1,
                "description": "Run the suite's one target in this existing, running VM instead."
            },
            "wait_secs": {
                "type": "integer", "minimum": 0, "maximum": MAX_WAIT_SECS,
                "description": "Wait this long for the run to end; default 0."
            }
        }),
        &["file"],
    )
}

fn wait_input() -> Value {
    input(
        json!({
            "run": reference("test run"),
            "wait_secs": {
                "type": "integer", "minimum": 1, "maximum": MAX_WAIT_SECS,
                "description": "Wait at most this long; default 300."
            }
        }),
        &["run"],
    )
}

fn show_input() -> Value {
    input(
        json!({
            "run": reference("test run"),
            "log_lines": {
                "type": "integer", "minimum": 1, "maximum": MAX_LOG_LINES,
                "description": "Lines from the end of each output log of steps that did not pass."
            }
        }),
        &["run"],
    )
}

fn runs_input() -> Value {
    input(
        json!({
            "limit": {
                "type": "integer", "minimum": 1, "maximum": 100,
                "description": "Runs at most; default 20."
            }
        }),
        &[],
    )
}

fn run_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" },
            "suite_name": { "type": "string" },
            "state": {
                "type": "string",
                "enum": ["queued", "running", "passed", "failed", "error", "cancelled"]
            },
            "ended": { "type": "boolean" },
            "mode": { "type": "string" },
            "error": { "type": "string" },
            "dir": { "type": "string", "description": "The run's directory: logs and artifacts." },
            "report": { "type": "string", "description": "report.json, once the run has ended." },
            "junit": { "type": "string", "description": "junit.xml, once the run has ended." },
            "targets": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "name": { "type": "string" },
                        "template": { "type": "string" },
                        "state": { "type": "string" },
                        "error": { "type": "string" },
                        "vm_name": { "type": "string" },
                        "vm_preserved": { "type": "boolean" },
                        "steps": { "type": "array", "items": step_schema() }
                    },
                    "required": ["name", "state", "steps"]
                }
            }
        },
        "required": ["id", "suite_name", "state", "ended", "targets"]
    })
}

fn step_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "phase": { "type": "string" },
            "name": { "type": "string" },
            "result": { "type": "string", "enum": ["pass", "fail", "error", "skipped", "cancelled"] },
            "exit_code": { "type": "integer" },
            "seconds": { "type": "number" },
            "message": { "type": "string" },
            "assertions": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "check": { "type": "string" },
                        "passed": { "type": "boolean" },
                        "detail": { "type": "string" }
                    }
                }
            },
            "logs": {
                "type": "object",
                "description": "With log_lines: the end of stdout and stderr.",
                "additionalProperties": { "type": "string" }
            }
        },
        "required": ["phase", "name", "result"]
    })
}

fn path_text(v: &Value) -> Option<Value> {
    v.as_str().map(|s| json!(s))
}

/// The fields of a run an agent acts on, from `avmd`'s `RunView`.
fn view(r: &Value) -> Value {
    let mut v = pick(r, &["id", "suite_name", "state", "mode", "error"]);
    let ended = !matches!(r["state"].as_str(), Some("queued" | "running"));
    v.insert("ended".into(), json!(ended));
    for key in ["dir", "report", "junit"] {
        if let Some(p) = path_text(&r[key]) {
            v.insert(key.into(), p);
        }
    }
    let targets: Vec<Value> = r["targets"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| {
            let mut tv = pick(
                t,
                &[
                    "name",
                    "template",
                    "state",
                    "error",
                    "vm_name",
                    "vm_preserved",
                ],
            );
            let steps: Vec<Value> = t["steps"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|s| {
                    Value::Object(pick(
                        s,
                        &[
                            "phase",
                            "name",
                            "result",
                            "exit_code",
                            "seconds",
                            "message",
                            "assertions",
                        ],
                    ))
                })
                .collect();
            tv.insert("steps".into(), json!(steps));
            Value::Object(tv)
        })
        .collect();
    v.insert("targets".into(), json!(targets));
    Value::Object(v)
}

fn summary(v: &Value) -> String {
    let mut s = format!(
        "run {} ({}): {}",
        v["suite_name"].as_str().unwrap_or("?"),
        short(&v["id"]),
        v["state"].as_str().unwrap_or("?")
    );
    if let Some(e) = v["error"].as_str() {
        s.push_str(&format!(", {e}"));
    }
    for t in v["targets"].as_array().into_iter().flatten() {
        s.push_str(&format!(
            "\n- {}: {}",
            t["name"].as_str().unwrap_or("?"),
            t["state"].as_str().unwrap_or("?")
        ));
        if let Some(e) = t["error"].as_str() {
            s.push_str(&format!(" ({e})"));
        }
        for st in t["steps"].as_array().into_iter().flatten() {
            let result = st["result"].as_str().unwrap_or("?");
            if result == "pass" {
                continue;
            }
            s.push_str(&format!(
                "\n  - {} {}: {result}",
                st["phase"].as_str().unwrap_or("?"),
                st["name"].as_str().unwrap_or("?")
            ));
            if let Some(m) = st["message"].as_str() {
                s.push_str(&format!(", {m}"));
            }
        }
    }
    if v["ended"] == false {
        s.push_str("\nstill going: call test_wait to wait again");
    } else if let Some(r) = v["report"].as_str() {
        s.push_str(&format!("\nreport: {r}"));
    }
    s
}

fn output(v: Value) -> Output {
    Output {
        summary: summary(&v),
        structured: v,
    }
}

/// What a progress message says changed between two looks at a run.
fn changes(before: &Value, now: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if before["state"] != now["state"] {
        out.push(format!("run {}", now["state"].as_str().unwrap_or("?")));
    }
    for t in now["targets"].as_array().into_iter().flatten() {
        let name = t["name"].as_str().unwrap_or("?");
        let old = before["targets"]
            .as_array()
            .and_then(|ts| ts.iter().find(|o| o["name"] == t["name"]));
        if old.is_none_or(|o| o["state"] != t["state"]) {
            out.push(format!("{name}: {}", t["state"].as_str().unwrap_or("?")));
        }
        for s in t["steps"].as_array().into_iter().flatten() {
            let was = old
                .and_then(|o| o["steps"].as_array())
                .and_then(|ss| {
                    ss.iter()
                        .find(|x| x["phase"] == s["phase"] && x["name"] == s["name"])
                })
                .map(|x| x["result"].clone());
            if was.as_ref() != Some(&s["result"]) {
                out.push(format!(
                    "{name}: {} {} {}",
                    s["phase"].as_str().unwrap_or("?"),
                    s["name"].as_str().unwrap_or("?"),
                    s["result"].as_str().unwrap_or("?")
                ));
            }
        }
    }
    out
}

/// Waits until run `id` has ended or `wait` is over, sending progress on
/// each change. A cancelled call cancels the run (D6).
fn wait_for(ctx: &mut Ctx<'_>, first: Value, wait: Duration) -> Result<Value, ToolError> {
    let deadline = Instant::now() + wait;
    let id = first["id"].as_str().unwrap_or_default().to_owned();
    let mut last = first;
    while last["ended"] == false && Instant::now() < deadline {
        if ctx.cancelled() {
            // The agent no longer reads the answer: do not wait for the end.
            let r = ctx.call("test.cancel", json!({ "run": id }), QUICK)?;
            return Ok(view(&r));
        }
        std::thread::sleep(POLL.min(deadline.saturating_duration_since(Instant::now())));
        let now = view(&ctx.call("test.show", json!({ "run": id }), QUICK)?);
        for change in changes(&last, &now) {
            ctx.progress(&change);
        }
        last = now;
    }
    Ok(last)
}

fn test_run(ctx: &mut Ctx<'_>, args: &Map<String, Value>) -> Result<Output, ToolError> {
    let file = ctx.host_path(required(args, "file"), "file")?;
    let mut params = json!({ "file": file, "preserve": bool_arg(args, "preserve") });
    if let Some(vm) = args.get("vm") {
        params["vm"] = vm.clone();
    }
    let started = view(&ctx.call("test.run", params, QUICK)?);
    ctx.progress(&format!("run {} queued", short(&started["id"])));
    let wait = u64_arg(args, "wait_secs").unwrap_or(0);
    let v = wait_for(ctx, started, Duration::from_secs(wait))?;
    Ok(output(v))
}

fn test_wait(ctx: &mut Ctx<'_>, args: &Map<String, Value>) -> Result<Output, ToolError> {
    let run = required(args, "run");
    let first = view(&ctx.call("test.show", json!({ "run": run }), QUICK)?);
    let wait = u64_arg(args, "wait_secs").unwrap_or(DEFAULT_WAIT_SECS);
    Ok(output(wait_for(ctx, first, Duration::from_secs(wait))?))
}

/// The last `lines` lines of `path`, from at most [`MAX_LOG_TAIL`] bytes.
fn tail(path: &Path, lines: usize) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(MAX_LOG_TAIL)))
        .ok()?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    let all: Vec<&str> = text.lines().collect();
    Some(all[all.len().saturating_sub(lines)..].join("\n"))
}

/// Adds the ends of the output logs of steps that did not pass, from the
/// run's report (it names each step's logs).
fn add_logs(v: &mut Value, lines: usize) {
    let (Some(dir), Some(report)) = (v["dir"].as_str(), v["report"].as_str()) else {
        return;
    };
    let dir = Path::new(dir).to_owned();
    let Ok(text) = std::fs::read_to_string(report) else {
        return;
    };
    let Ok(report) = serde_json::from_str::<Value>(&text) else {
        return;
    };
    let Some(targets) = v["targets"].as_array_mut() else {
        return;
    };
    for (t, rt) in targets
        .iter_mut()
        .zip(report["targets"].as_array().into_iter().flatten())
    {
        let Some(steps) = t["steps"].as_array_mut() else {
            continue;
        };
        for (s, rs) in steps
            .iter_mut()
            .zip(rt["steps"].as_array().into_iter().flatten())
        {
            if matches!(s["result"].as_str(), Some("pass" | "skipped")) {
                continue;
            }
            let mut logs = Map::new();
            for (key, field) in [("stdout", "stdout_log"), ("stderr", "stderr_log")] {
                if let Some(text) = rs[field]
                    .as_str()
                    .and_then(|rel| tail(&dir.join(rel), lines))
                {
                    logs.insert(key.into(), json!(text));
                }
            }
            if !logs.is_empty() {
                s["logs"] = Value::Object(logs);
            }
        }
    }
}

fn test_show(ctx: &mut Ctx<'_>, args: &Map<String, Value>) -> Result<Output, ToolError> {
    let mut v = view(&ctx.call("test.show", json!({ "run": required(args, "run") }), QUICK)?);
    if let Some(lines) = u64_arg(args, "log_lines") {
        add_logs(&mut v, lines as usize);
    }
    Ok(output(v))
}

fn runs_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "runs": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" },
                        "suite_name": { "type": "string" },
                        "state": { "type": "string" },
                        "mode": { "type": "string" },
                        "created_ms": { "type": "integer" },
                        "targets": { "type": "array", "items": { "type": "string" } }
                    },
                    "required": ["id", "suite_name", "state"]
                }
            }
        },
        "required": ["runs"]
    })
}

fn test_runs(ctx: &mut Ctx<'_>, args: &Map<String, Value>) -> Result<Output, ToolError> {
    let limit = u64_arg(args, "limit").unwrap_or(20);
    let list = ctx.call("test.runs", json!({ "limit": limit }), QUICK)?;
    let runs: Vec<Value> = list
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| {
            let mut v = pick(r, &["id", "suite_name", "state", "mode", "created_ms"]);
            let targets: Vec<Value> = r["targets"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|t| {
                    json!(format!(
                        "{}: {}",
                        t["name"].as_str().unwrap_or("?"),
                        t["state"].as_str().unwrap_or("?")
                    ))
                })
                .collect();
            v.insert("targets".into(), json!(targets));
            Value::Object(v)
        })
        .collect();
    let mut summary = format!("{} run(s), newest first", runs.len());
    for r in &runs {
        summary.push_str(&format!(
            "\n- {} ({}): {}",
            r["suite_name"].as_str().unwrap_or("?"),
            short(&r["id"]),
            r["state"].as_str().unwrap_or("?")
        ));
    }
    Ok(Output {
        summary,
        structured: json!({ "runs": runs }),
    })
}

fn test_cancel(ctx: &mut Ctx<'_>, args: &Map<String, Value>) -> Result<Output, ToolError> {
    let r = ctx.call(
        "test.cancel",
        json!({ "run": required(args, "run") }),
        QUICK,
    )?;
    // Its command ends at once, but its VMs are stopped and deleted first.
    let deadline = Instant::now() + CANCEL_WAIT;
    let mut last = view(&r);
    while last["ended"] == false && Instant::now() < deadline {
        std::thread::sleep(POLL);
        last = view(&ctx.call("test.show", json!({ "run": last["id"] }), QUICK)?);
    }
    Ok(output(last))
}

fn deleted_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" },
            "suite_name": { "type": "string" },
            "leftover": { "type": "string", "description": "What could not be removed." }
        },
        "required": ["id"]
    })
}

fn test_delete_run(ctx: &mut Ctx<'_>, args: &Map<String, Value>) -> Result<Output, ToolError> {
    let r = ctx.call(
        "test.delete_run",
        json!({ "run": required(args, "run") }),
        QUICK,
    )?;
    let v = pick(&r, &["id", "suite_name", "leftover"]);
    let mut summary = format!(
        "deleted run {} ({})",
        r["suite_name"].as_str().unwrap_or("?"),
        short(&r["id"])
    );
    if let Some(l) = r["leftover"].as_str() {
        summary.push_str(&format!("; left behind: {l}"));
    }
    Ok(Output {
        summary,
        structured: Value::Object(v),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_names_what_changed() {
        let before = json!({
            "state": "running",
            "targets": [{ "name": "deb", "state": "running", "steps": [
                { "phase": "setup", "name": "build", "result": "pass" }
            ]}]
        });
        let now = json!({
            "state": "running",
            "targets": [{ "name": "deb", "state": "running", "steps": [
                { "phase": "setup", "name": "build", "result": "pass" },
                { "phase": "test", "name": "run", "result": "fail" }
            ]}]
        });
        assert_eq!(changes(&before, &now), ["deb: test run fail"]);
        assert!(changes(&now, &now).is_empty());
    }
}
