// SPDX-License-Identifier: Apache-2.0

//! VM tools: list, show, logs, create from a template, start, stop, wait for
//! the guest, delete. Disks, media, import, console and pause/resume stay
//! CLI-only in Phase 4 (ADR-0026).

use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use super::snapshots::{snapshot_view, snapshots_schema};
use super::{
    Ctx, Effect, Output, QUICK, Tool, ToolError, bool_arg, input, pick, reference, required, short,
    u64_arg,
};

pub(super) const LIST: Tool = Tool {
    name: "vm_list",
    title: "List VMs",
    description: "List A-VM's virtual machines with their state, guest OS, vCPUs and \
        memory. The disposable VMs of test runs are left out unless `all` is true. \
        Read-only.",
    input_schema: list_input,
    output_schema: list_schema,
    effect: Effect::ReadOnly,
    run: vm_list,
};

pub(super) const SHOW: Tool = Tool {
    name: "vm_show",
    title: "Show a VM",
    description: "Show one VM: state, guest OS, vCPUs, memory, disks, the template it \
        came from, the SSH port of a running guest, the last readiness check of the \
        guest, the last error, and configuration warnings. Read-only.",
    input_schema: vm_input,
    output_schema: vm_schema,
    effect: Effect::ReadOnly,
    run: vm_show,
};

pub(super) const LOGS: Tool = Tool {
    name: "vm_logs",
    title: "Read a VM's logs",
    description: "Read the end of a VM's logs from its last run: `qemu` (QEMU's own \
        output), `serial` (the guest's serial console, e.g. boot messages) and `events` \
        (QMP events), or one of them with `log`. Use it when a VM does not start or its \
        guest does not become ready. Read-only.",
    input_schema: logs_input,
    output_schema: logs_schema,
    effect: Effect::ReadOnly,
    run: vm_logs,
};

pub(super) const CREATE: Tool = Tool {
    name: "vm_create",
    title: "Create a VM from a template",
    description: "Create a persistent VM from a ready template: a copy-on-write disk on \
        the template's image, its own SSH key and guest account. The VM is stopped; \
        start it with vm_start, then vm_wait_ready before running commands in it.",
    input_schema: create_input,
    output_schema: vm_schema,
    effect: Effect::Additive { idempotent: false },
    run: vm_create,
};

pub(super) const START: Tool = Tool {
    name: "vm_start",
    title: "Start a VM",
    description: "Start a stopped VM. Returns once QEMU runs; the guest is still \
        booting, so call vm_wait_ready before using it.",
    input_schema: vm_input,
    output_schema: vm_schema,
    effect: Effect::Additive { idempotent: false },
    run: vm_start,
};

pub(super) const STOP: Tool = Tool {
    name: "vm_stop",
    title: "Stop a VM",
    description: "Stop a running VM: press the power button (ACPI) and wait until the \
        guest has powered off. With `force_after_timeout`, a guest that has not powered \
        off in `timeout_secs` is turned off; with `force`, it is turned off at once, \
        like pulling the plug (unsaved guest data is lost).",
    input_schema: stop_input,
    output_schema: vm_schema,
    effect: Effect::Destructive { idempotent: false },
    run: vm_stop,
};

pub(super) const WAIT_READY: Tool = Tool {
    name: "vm_wait_ready",
    title: "Wait for a VM's guest",
    description: "Wait until a running VM's guest answers on its channel (guest agent \
        and SSH), at most `timeout_secs`. Fails with the reason and a hint when the \
        guest does not become ready. Read-only.",
    input_schema: wait_input,
    output_schema: ready_schema,
    effect: Effect::ReadOnly,
    run: vm_wait_ready,
};

pub(super) const SET_PASSWORD: Tool = Tool {
    name: "vm_set_password",
    title: "Set a guest account's password",
    description: "Set the password of the guest account of a running VM from a template, \
        so that a person can log in at its console. Templates leave the account without \
        a usable password; A-VM itself uses its SSH key, and SSH logins with a password \
        stay off. Give `wait_secs` right after vm_start to wait for the guest first. The \
        password is not returned, stored or logged. Only set one the user asked for; \
        guest_login opens the desktop of a VM that you created without one.",
    input_schema: password_input,
    output_schema: password_schema,
    effect: Effect::Destructive { idempotent: true },
    run: vm_set_password,
};

pub(super) const DELETE: Tool = Tool {
    name: "vm_delete",
    title: "Delete a VM",
    description: "Delete a stopped VM with its disks, snapshots, keys and logs. Refused while it \
        runs (stop it first) and for the disposable VMs of running test runs. Cannot \
        be undone.",
    input_schema: vm_input,
    output_schema: deleted_schema,
    effect: Effect::Destructive { idempotent: false },
    run: vm_delete,
};

/// The fields of a VM an agent acts on, from `avmd`'s `VmDetail`.
pub(super) fn view(d: &Value) -> Value {
    let config = &d["config"];
    let mut v = pick(
        d,
        &[
            "id",
            "state",
            "run_id",
            "ssh_port",
            "last_error",
            "restoring",
        ],
    );
    v.extend(pick(
        config,
        &[
            "name",
            "guest_os",
            "vcpus",
            "memory_mib",
            "firmware",
            "display",
        ],
    ));
    let disks: Vec<Value> = d["disks"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|disk| Value::Object(pick(disk, &["id", "size_bytes"])))
        .collect();
    v.insert("disks".into(), json!(disks));
    let snapshots: Vec<Value> = d["snapshots"]
        .as_array()
        .into_iter()
        .flatten()
        .map(snapshot_view)
        .collect();
    if !snapshots.is_empty() {
        v.insert("snapshots".into(), json!(snapshots));
    }
    let guest = &d["guest"];
    if guest.is_object() {
        v.extend(pick(guest, &["template", "readiness"]));
        if let Some(user) = guest["user"].as_str() {
            v.insert("guest_user".into(), json!(user));
        }
    }
    for key in ["warnings", "not_ready"] {
        let messages: Vec<Value> = d[key]
            .as_array()
            .into_iter()
            .flatten()
            .map(|i| {
                json!(format!(
                    "{}: {}",
                    i["field"].as_str().unwrap_or("?"),
                    i["message"].as_str().unwrap_or("?")
                ))
            })
            .collect();
        if !messages.is_empty() {
            v.insert(key.into(), json!(messages));
        }
    }
    Value::Object(v)
}

pub(super) fn vm_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" },
            "name": { "type": "string" },
            "state": {
                "type": "string",
                "enum": ["stopped", "starting", "running", "paused", "shutting_down", "crashed"]
            },
            "guest_os": { "type": "string" },
            "vcpus": { "type": "integer" },
            "memory_mib": { "type": "integer" },
            "firmware": { "type": "string" },
            "display": {
                "type": "string",
                "description": "`vga`: vm_screen and vm_input work. `none`: no screen."
            },
            "disks": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": { "id": { "type": "string" }, "size_bytes": { "type": "integer" } }
                }
            },
            "template": { "type": "string", "description": "The template it was created from." },
            "guest_user": { "type": "string" },
            "ssh_port": { "type": "integer", "description": "Loopback port of the guest's SSH while it runs." },
            "readiness": {
                "type": "object",
                "description": "The last readiness check of the guest in this run.",
                "properties": {
                    "ready": { "type": "boolean" },
                    "at_ms": { "type": "integer" },
                    "took_ms": { "type": "integer" },
                    "error": { "type": "string" },
                    "hint": { "type": "string" }
                }
            },
            "last_error": {
                "type": "object",
                "properties": { "at_ms": { "type": "integer" }, "message": { "type": "string" } }
            },
            "run_id": { "type": "string", "description": "The test run a disposable VM belongs to." },
            "snapshots": snapshots_schema(),
            "restoring": {
                "type": "string",
                "description": "Going back to this snapshot was interrupted: go back again \
                    (vm_snapshot_restore) before anything else."
            },
            "warnings": { "type": "array", "items": { "type": "string" } },
            "not_ready": {
                "type": "array", "items": { "type": "string" },
                "description": "Why the VM cannot start yet."
            }
        },
        "required": ["id", "name", "state", "disks"]
    })
}

fn line(v: &Value) -> String {
    let mut s = format!(
        "{} ({}): {}, {}, {} vCPU, {} MiB",
        v["name"].as_str().unwrap_or("?"),
        short(&v["id"]),
        v["state"].as_str().unwrap_or("?"),
        v["guest_os"].as_str().unwrap_or("?"),
        v["vcpus"],
        v["memory_mib"]
    );
    match (&v["readiness"]["ready"], v["readiness"]["error"].as_str()) {
        (Value::Bool(true), _) => s.push_str(", guest ready"),
        (_, Some(e)) => s.push_str(&format!(", guest not ready: {e}")),
        _ => {}
    }
    if let Some(e) = v["last_error"]["message"].as_str() {
        s.push_str(&format!(", last error: {e}"));
    }
    s
}

fn vm_input() -> Value {
    input(json!({ "vm": reference("VM") }), &["vm"])
}

pub(super) fn vm_output(v: Value, prefix: &str) -> Output {
    Output {
        summary: format!("{prefix}{}", line(&v)),
        structured: v,
        image: None,
    }
}

fn list_input() -> Value {
    input(
        json!({
            "all": {
                "type": "boolean",
                "description": "Include the disposable VMs of test runs."
            }
        }),
        &[],
    )
}

fn list_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "vms": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" },
                        "name": { "type": "string" },
                        "state": { "type": "string" },
                        "guest_os": { "type": "string" },
                        "vcpus": { "type": "integer" },
                        "memory_mib": { "type": "integer" },
                        "run_id": { "type": "string" }
                    },
                    "required": ["id", "name", "state"]
                }
            }
        },
        "required": ["vms"]
    })
}

fn vm_list(ctx: &mut Ctx<'_>, args: &Map<String, Value>) -> Result<Output, ToolError> {
    let list = ctx.call("vm.list", json!({ "all": bool_arg(args, "all") }), QUICK)?;
    let vms: Vec<Value> = list
        .as_array()
        .into_iter()
        .flatten()
        .map(|v| {
            Value::Object(pick(
                v,
                &[
                    "id",
                    "name",
                    "state",
                    "guest_os",
                    "vcpus",
                    "memory_mib",
                    "run_id",
                ],
            ))
        })
        .collect();
    let mut summary = format!("{} VMs", vms.len());
    for v in &vms {
        summary.push_str(&format!(
            "\n- {} ({}): {}",
            v["name"].as_str().unwrap_or("?"),
            short(&v["id"]),
            v["state"].as_str().unwrap_or("?")
        ));
    }
    Ok(Output {
        summary,
        structured: json!({ "vms": vms }),
        image: None,
    })
}

fn show(ctx: &mut Ctx<'_>, vm: &str) -> Result<Value, ToolError> {
    Ok(view(&ctx.call("vm.show", json!({ "vm": vm }), QUICK)?))
}

fn vm_show(ctx: &mut Ctx<'_>, args: &Map<String, Value>) -> Result<Output, ToolError> {
    Ok(vm_output(show(ctx, required(args, "vm"))?, "VM "))
}

/// Lines per log at most: logs are read on request, not inlined (D7).
const MAX_LOG_LINES: u64 = 500;

fn logs_input() -> Value {
    input(
        json!({
            "vm": reference("VM"),
            "log": {
                "type": "string", "enum": ["qemu", "serial", "events"],
                "description": "One log; all if left out."
            },
            "lines": {
                "type": "integer", "minimum": 1, "maximum": MAX_LOG_LINES,
                "description": "Lines from the end of each log; default 50."
            }
        }),
        &["vm"],
    )
}

fn logs_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" },
            "name": { "type": "string" },
            "logs": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "name": { "type": "string" },
                        "description": { "type": "string" },
                        "exists": { "type": "boolean" },
                        "lines": { "type": "array", "items": { "type": "string" } },
                        "truncated": { "type": "boolean", "description": "Earlier lines exist." }
                    },
                    "required": ["name", "exists", "lines"]
                }
            }
        },
        "required": ["id", "name", "logs"]
    })
}

fn vm_logs(ctx: &mut Ctx<'_>, args: &Map<String, Value>) -> Result<Output, ToolError> {
    let mut params = json!({
        "vm": required(args, "vm"),
        "lines": u64_arg(args, "lines").unwrap_or(50),
    });
    if let Some(log) = args.get("log") {
        params["log"] = log.clone();
    }
    let logs = ctx.call("vm.logs", params, QUICK)?;
    let list: Vec<Value> = logs["logs"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|l| {
            Value::Object(pick(
                l,
                &["name", "description", "exists", "lines", "truncated"],
            ))
        })
        .collect();
    let mut summary = format!("logs of VM {}:", logs["name"].as_str().unwrap_or("?"));
    for l in &list {
        let n = l["lines"].as_array().map_or(0, Vec::len);
        summary.push_str(&format!(
            "\n- {}: {}",
            l["name"].as_str().unwrap_or("?"),
            if l["exists"] == true {
                format!("{n} lines")
            } else {
                "not written yet".to_owned()
            }
        ));
    }
    Ok(Output {
        summary,
        structured: json!({ "id": logs["id"], "name": logs["name"], "logs": list }),
        image: None,
    })
}

fn create_input() -> Value {
    input(
        json!({
            "name": {
                "type": "string", "minLength": 1, "maxLength": 64,
                "description": "The new VM's name."
            },
            "template": reference("template"),
            "vcpus": {
                "type": "integer", "minimum": 1, "maximum": 255,
                "description": "Default: the template's."
            },
            "memory_mib": {
                "type": "integer", "minimum": 128,
                "description": "Default: the template's."
            },
            "disk_size_gib": {
                "type": "integer", "minimum": 1, "maximum": 65536,
                "description": "Grow the system disk to this size; default: the template's."
            },
            "display": {
                "type": "string", "enum": ["vga", "none"],
                "description": "`vga` gives the VM a screen, for vm_screen and vm_input. \
                    Default: a screen for Windows guests, none for Linux guests."
            }
        }),
        &["name", "template"],
    )
}

/// Creating a VM makes an overlay disk, a key and a seed volume.
const CREATE_TIMEOUT: Duration = Duration::from_secs(120);

fn vm_create(ctx: &mut Ctx<'_>, args: &Map<String, Value>) -> Result<Output, ToolError> {
    let mut params = json!({
        "name": required(args, "name"),
        "template": required(args, "template"),
    });
    for key in ["vcpus", "memory_mib"] {
        if let Some(n) = u64_arg(args, key) {
            params[key] = json!(n);
        }
    }
    if let Some(gib) = u64_arg(args, "disk_size_gib") {
        params["disk_size_bytes"] = json!(gib << 30);
    }
    if let Some(display) = args.get("display") {
        params["display"] = display.clone();
    }
    let v = view(&ctx.call("vm.create_from_template", params, CREATE_TIMEOUT)?);
    Ok(vm_output(v, "created VM "))
}

/// Starting includes resolving the runtime and launching QEMU (and swtpm).
const START_TIMEOUT: Duration = Duration::from_secs(120);

fn vm_start(ctx: &mut Ctx<'_>, args: &Map<String, Value>) -> Result<Output, ToolError> {
    let v = view(&ctx.call(
        "vm.start",
        json!({ "vm": required(args, "vm") }),
        START_TIMEOUT,
    )?);
    Ok(vm_output(
        v,
        "started VM (call vm_wait_ready before using the guest) ",
    ))
}

/// The longest wait of one tool call (ADR-0026, D6).
const MAX_WAIT_SECS: u64 = 600;

fn stop_input() -> Value {
    input(
        json!({
            "vm": reference("VM"),
            "timeout_secs": {
                "type": "integer", "minimum": 1, "maximum": MAX_WAIT_SECS,
                "description": "How long the guest gets to power off; default 120."
            },
            "force_after_timeout": {
                "type": "boolean",
                "description": "Turn the VM off if the guest has not powered off in time."
            },
            "force": {
                "type": "boolean",
                "description": "Turn the VM off at once, without asking the guest."
            }
        }),
        &["vm"],
    )
}

/// How often a stopping VM is looked at.
const POLL: Duration = Duration::from_millis(500);

fn vm_stop(ctx: &mut Ctx<'_>, args: &Map<String, Value>) -> Result<Output, ToolError> {
    let vm = required(args, "vm");
    if bool_arg(args, "force") {
        let v = view(&ctx.call("vm.force_stop", json!({ "vm": vm }), QUICK)?);
        return Ok(vm_output(v, "turned off VM "));
    }
    let timeout = u64_arg(args, "timeout_secs").unwrap_or(120);
    let detail = ctx.call(
        "vm.shutdown",
        json!({
            "vm": vm,
            "timeout_secs": timeout,
            "force_after_timeout": bool_arg(args, "force_after_timeout"),
        }),
        QUICK,
    )?;
    let id = detail["id"].as_str().unwrap_or(vm).to_owned();
    // `avmd` enforces the timeout; the margin covers a forced stop after it.
    let deadline = Instant::now() + Duration::from_secs(timeout + 30);
    let started = Instant::now();
    loop {
        std::thread::sleep(POLL);
        let v = show(ctx, &id)?;
        match v["state"].as_str() {
            Some("stopped") => {
                let prefix = format!("stopped VM after {:.1} s ", started.elapsed().as_secs_f64());
                return Ok(vm_output(v, &prefix));
            }
            Some("crashed") => {
                return Err(ToolError::new(format!(
                    "VM {} crashed while shutting down; see vm_logs",
                    v["name"].as_str().unwrap_or(vm)
                )));
            }
            Some("running") => {
                return Err(ToolError::new(format!(
                    "the guest of VM {} did not power off within {timeout} s; call vm_stop \
                     again with force_after_timeout, or with force to turn it off at once",
                    v["name"].as_str().unwrap_or(vm)
                )));
            }
            _ if Instant::now() >= deadline => {
                return Err(ToolError::new(format!(
                    "VM {} is still {} after {timeout} s",
                    v["name"].as_str().unwrap_or(vm),
                    v["state"].as_str().unwrap_or("?")
                )));
            }
            _ => {}
        }
    }
}

fn wait_input() -> Value {
    input(
        json!({
            "vm": reference("VM"),
            "timeout_secs": {
                "type": "integer", "minimum": 1, "maximum": MAX_WAIT_SECS,
                "description": "How long to wait; default 300."
            }
        }),
        &["vm"],
    )
}

fn ready_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" },
            "name": { "type": "string" },
            "seconds": { "type": "number", "description": "How long the wait took." },
            "agent_seconds": { "type": "number", "description": "When the guest agent answered." },
            "ssh_port": { "type": "integer", "description": "Absent for a VM from an ISO template, which has no SSH access." }
        },
        "required": ["id", "name", "seconds"]
    })
}

fn vm_wait_ready(ctx: &mut Ctx<'_>, args: &Map<String, Value>) -> Result<Output, ToolError> {
    let timeout = u64_arg(args, "timeout_secs").unwrap_or(300);
    let r = ctx.call(
        "vm.wait_ready",
        json!({ "vm": required(args, "vm"), "timeout_secs": timeout }),
        Duration::from_secs(timeout + 30),
    )?;
    Ok(Output {
        summary: format!(
            "the guest of VM {} is ready ({:.1} s)",
            r["name"].as_str().unwrap_or("?"),
            r["seconds"].as_f64().unwrap_or(0.0)
        ),
        structured: Value::Object(pick(
            &r,
            &["id", "name", "seconds", "agent_seconds", "ssh_port"],
        )),
        image: None,
    })
}

fn password_input() -> Value {
    input(
        json!({
            "vm": reference("VM"),
            "password": {
                "type": "string", "minLength": 1, "maxLength": 127,
                "description": "The new password; no line breaks or control characters. \
                    The console types with the guest's keyboard layout (US in A-VM's \
                    templates)."
            },
            "wait_secs": {
                "type": "integer", "minimum": 1, "maximum": 1800,
                "description": "Wait up to this long for the guest to become ready first."
            }
        }),
        &["vm", "password"],
    )
}

fn password_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "vm_id": { "type": "string" },
            "vm_name": { "type": "string" },
            "user": { "type": "string", "description": "The account to log in with." }
        },
        "required": ["vm_id", "vm_name", "user"]
    })
}

fn vm_set_password(ctx: &mut Ctx<'_>, args: &Map<String, Value>) -> Result<Output, ToolError> {
    let wait = u64_arg(args, "wait_secs");
    let mut params = json!({ "vm": required(args, "vm"), "password": required(args, "password") });
    if let Some(w) = wait {
        params["wait_secs"] = json!(w);
    }
    let r = ctx.call(
        "guest.set_password",
        params,
        Duration::from_secs(wait.unwrap_or(0) + 120),
    )?;
    Ok(Output {
        summary: format!(
            "set the password of {} in VM {}; log in at its console as {}",
            r["user"].as_str().unwrap_or("?"),
            r["vm_name"].as_str().unwrap_or("?"),
            r["user"].as_str().unwrap_or("?")
        ),
        structured: Value::Object(pick(&r, &["vm_id", "vm_name", "user"])),
        image: None,
    })
}

fn deleted_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" },
            "name": { "type": "string" },
            "deleted_disks": { "type": "array", "items": { "type": "string" } },
            "leftover_files": {
                "type": "array", "items": { "type": "string" },
                "description": "Files that could not be removed."
            }
        },
        "required": ["id", "name", "deleted_disks", "leftover_files"]
    })
}

const DELETE_TIMEOUT: Duration = Duration::from_secs(120);

fn vm_delete(ctx: &mut Ctx<'_>, args: &Map<String, Value>) -> Result<Output, ToolError> {
    let d = ctx.call(
        "vm.delete",
        json!({ "vm": required(args, "vm") }),
        DELETE_TIMEOUT,
    )?;
    let mut summary = format!(
        "deleted VM {} ({}) with {} disk(s)",
        d["name"].as_str().unwrap_or("?"),
        short(&d["id"]),
        d["deleted_disks"].as_array().map_or(0, Vec::len)
    );
    if d["leftover_files"]
        .as_array()
        .is_some_and(|l| !l.is_empty())
    {
        summary.push_str(&format!("; left behind: {}", d["leftover_files"]));
    }
    Ok(Output {
        summary,
        structured: Value::Object(pick(&d, &["id", "name", "deleted_disks", "leftover_files"])),
        image: None,
    })
}
