// SPDX-License-Identifier: Apache-2.0

//! Host tools: the host check, the scheduler's ceilings, the audit log and
//! the disk space A-VM uses.
//! All read-only; changing ceilings is the user's (ADR-0027).

use std::time::Duration;

use serde_json::{Map, Value, json};

use super::{Ctx, Effect, Output, QUICK, Tool, ToolError, input, no_arguments, u64_arg};

pub(super) const DOCTOR: Tool = Tool {
    name: "host_doctor",
    title: "Check the A-VM host",
    description: "Check what A-VM needs on this host: the QEMU runtime, hardware \
        acceleration (KVM or WHPX), UEFI firmware, Secure Boot and TPM support, the \
        OpenSSH client, and the pinned guest tools. Each check has a status (ok, warn, \
        error, skipped), a summary and, for problems, a hint for the user. Read-only.",
    input_schema: no_arguments,
    output_schema: doctor_schema,
    effect: Effect::ReadOnly,
    run: host_doctor,
};

pub(super) const SETTINGS: Tool = Tool {
    name: "host_settings",
    title: "Show A-VM's resource ceilings",
    description: "Show the ceilings A-VM's scheduler keeps to: concurrent test targets, \
        vCPUs and memory of all running VMs, the free disk space it keeps, the \
        artifact size per run, and how many ended runs it keeps. Only the user can change them (`avm settings set`). \
        Read-only.",
    input_schema: no_arguments,
    output_schema: settings_schema,
    effect: Effect::ReadOnly,
    run: host_settings,
};

pub(super) const STORAGE: Tool = Tool {
    name: "host_storage",
    title: "Show the disk space A-VM uses",
    description: "Show how much host disk space each A-VM template, VM, disk, test run \
        and medium takes, largest first, and how much is free. Use it before building \
        templates or starting runs, or to find what to delete (with `vm_delete`, \
        `template_delete` or `test_delete_run`). Read-only.",
    input_schema: no_arguments,
    output_schema: storage_schema,
    effect: Effect::ReadOnly,
    run: host_storage,
};

pub(super) const AUDIT: Tool = Tool {
    name: "audit_list",
    title: "Read A-VM's audit log",
    description: "Read the newest entries of A-VM's audit log: who (cli, desktop, mcp \
        with the agent's name) did what to which VM, template or run, and whether it \
        worked. Read-only.",
    input_schema: audit_input,
    output_schema: audit_schema,
    effect: Effect::ReadOnly,
    run: audit_list,
};

fn doctor_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "ok": { "type": "boolean", "description": "No check is an error." },
            "checks": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "name": { "type": "string" },
                        "status": { "type": "string", "enum": ["ok", "warn", "error", "skipped"] },
                        "summary": { "type": "string" },
                        "hint": { "type": ["string", "null"] }
                    },
                    "required": ["name", "status", "summary"]
                }
            }
        },
        "required": ["ok", "checks"]
    })
}

/// Probing the runtime can take a while on a cold host.
const DOCTOR_TIMEOUT: Duration = Duration::from_secs(120);

fn host_doctor(ctx: &mut Ctx<'_>, _args: &Map<String, Value>) -> Result<Output, ToolError> {
    let report = ctx.call("doctor", Value::Null, DOCTOR_TIMEOUT)?;
    let checks = report["checks"].as_array().cloned().unwrap_or_default();
    let count = |status: &str| checks.iter().filter(|c| c["status"] == status).count();
    let mut summary = format!(
        "A-VM host check: {} ok, {} warnings, {} errors, {} skipped.",
        count("ok"),
        count("warn"),
        count("error"),
        count("skipped")
    );
    for c in checks
        .iter()
        .filter(|c| c["status"] == "warn" || c["status"] == "error")
    {
        summary.push_str(&format!(
            "\n- {} {}: {}",
            c["status"].as_str().unwrap_or("?"),
            c["name"].as_str().unwrap_or("?"),
            c["summary"].as_str().unwrap_or("")
        ));
        if let Some(hint) = c["hint"].as_str() {
            summary.push_str(&format!(" (hint for the user: {hint})"));
        }
    }
    Ok(Output {
        summary,
        structured: report,
        image: None,
    })
}

fn settings_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "settings": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "key": { "type": "string" },
                        "value": { "type": "integer" },
                        "default": { "type": "integer" },
                        "set": { "type": "boolean", "description": "Set by the user; else the default." },
                        "bytes": { "type": "boolean", "description": "The value is a size in bytes." },
                        "description": { "type": "string" }
                    },
                    "required": ["key", "value"]
                }
            }
        },
        "required": ["settings"]
    })
}

fn host_settings(ctx: &mut Ctx<'_>, _args: &Map<String, Value>) -> Result<Output, ToolError> {
    let settings = ctx.call("settings.list", Value::Null, QUICK)?;
    let list = settings.as_array().cloned().unwrap_or_default();
    let mut summary = String::from("A-VM's ceilings:");
    for s in &list {
        summary.push_str(&format!(
            "\n- {} = {}",
            s["key"].as_str().unwrap_or("?"),
            s["value"]
        ));
    }
    Ok(Output {
        summary,
        structured: json!({ "settings": list }),
        image: None,
    })
}

fn storage_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "free_bytes": { "type": ["integer", "null"], "description": "Free space where A-VM keeps its data." },
            "items_bytes": { "type": "integer" },
            "other_bytes": { "type": "integer", "description": "A-VM's other files: the database, temporary files." },
            "items": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "kind": { "type": "string", "enum": ["template", "vm", "disk", "run", "media"] },
                        "id": { "type": "string" },
                        "name": { "type": "string" },
                        "bytes": { "type": "integer" },
                        "vm_id": { "type": ["string", "null"], "description": "The VM a disk is attached to." },
                        "run_id": { "type": ["string", "null"], "description": "The test run a VM or disk belongs to." },
                        "in_data_dir": { "type": "boolean", "description": "False for a medium that is the user's own file." },
                        "state": { "type": ["string", "null"] }
                    },
                    "required": ["kind", "id", "name", "bytes"]
                }
            }
        },
        "required": ["items_bytes", "other_bytes", "items"]
    })
}

/// How many items the summary names.
const STORAGE_SUMMARY_ITEMS: usize = 10;

fn host_storage(ctx: &mut Ctx<'_>, _args: &Map<String, Value>) -> Result<Output, ToolError> {
    let usage = ctx.call("storage.usage", Value::Null, QUICK)?;
    let items = usage["items"].as_array().cloned().unwrap_or_default();
    let gib = |v: &Value| match v.as_u64() {
        Some(b) => format!("{:.1} GiB", b as f64 / f64::from(1u32 << 30)),
        None => "unknown".to_owned(),
    };
    let mut summary = format!(
        "A-VM uses {} (plus {} other files); {} free.",
        gib(&usage["items_bytes"]),
        gib(&usage["other_bytes"]),
        gib(&usage["free_bytes"])
    );
    for it in items.iter().take(STORAGE_SUMMARY_ITEMS) {
        summary.push_str(&format!(
            "\n- {} {} ({}): {}",
            it["kind"].as_str().unwrap_or("?"),
            it["name"].as_str().unwrap_or("?"),
            it["id"].as_str().unwrap_or("?"),
            gib(&it["bytes"])
        ));
    }
    if items.len() > STORAGE_SUMMARY_ITEMS {
        summary.push_str(&format!(
            "\n… and {} more",
            items.len() - STORAGE_SUMMARY_ITEMS
        ));
    }
    Ok(Output {
        summary,
        structured: json!({
            "free_bytes": usage["free_bytes"],
            "items_bytes": usage["items_bytes"],
            "other_bytes": usage["other_bytes"],
            "items": items,
        }),
        image: None,
    })
}

/// How many audit entries one call returns at most.
const MAX_AUDIT: u64 = 200;

fn audit_input() -> Value {
    input(
        json!({
            "limit": {
                "type": "integer", "minimum": 1, "maximum": MAX_AUDIT,
                "description": "How many of the newest entries; default 20."
            },
            "before": {
                "type": "integer",
                "description": "Only entries older than this seq: pass the last seq of a page for the next one."
            },
            "client": {
                "type": "string", "enum": ["cli", "desktop", "mcp", "avmd"],
                "description": "Only entries of this client."
            },
            "agent": {
                "type": "string", "minLength": 1,
                "description": "Only entries of this agent, by the name it gave (claude-code)."
            },
            "action": {
                "type": "string", "minLength": 1,
                "description": "Only this action (vm.start) or family of actions (vm)."
            },
            "target": {
                "type": "string", "minLength": 1,
                "description": "Only entries about this resource, as the entries name it (vm:<id>, run:<id>)."
            }
        }),
        &[],
    )
}

fn audit_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "events": {
                "type": "array",
                "description": "Newest first.",
                "items": {
                    "type": "object",
                    "properties": {
                        "seq": { "type": "integer" },
                        "at_ms": { "type": "integer", "description": "Unix time in milliseconds." },
                        "client": { "type": "string" },
                        "client_detail": { "type": "string", "description": "The agent, for mcp." },
                        "action": { "type": "string" },
                        "target": { "type": ["string", "null"] },
                        "ok": { "type": "boolean" },
                        "detail": { "type": ["string", "null"] }
                    },
                    "required": ["seq", "at_ms", "client", "action", "ok"]
                }
            }
        },
        "required": ["events"]
    })
}

fn audit_list(ctx: &mut Ctx<'_>, args: &Map<String, Value>) -> Result<Output, ToolError> {
    let mut params = Map::new();
    params.insert("limit".into(), u64_arg(args, "limit").unwrap_or(20).into());
    for key in ["before", "client", "agent", "action", "target"] {
        if let Some(value) = args.get(key) {
            params.insert(key.into(), value.clone());
        }
    }
    let events = ctx.call("audit.list", Value::Object(params), QUICK)?;
    let list = events.as_array().cloned().unwrap_or_default();
    let mut summary = format!("{} audit entries, newest first:", list.len());
    for e in &list {
        let who = match e["client_detail"].as_str() {
            Some(agent) => format!("{} ({agent})", e["client"].as_str().unwrap_or("?")),
            None => e["client"].as_str().unwrap_or("?").to_owned(),
        };
        summary.push_str(&format!(
            "\n- {who} {} {} {}",
            e["action"].as_str().unwrap_or("?"),
            e["target"].as_str().unwrap_or("-"),
            if e["ok"] == true { "ok" } else { "failed" }
        ));
    }
    Ok(Output {
        summary,
        structured: json!({ "events": list }),
        image: None,
    })
}
