// SPDX-License-Identifier: Apache-2.0

//! Snapshots and clones of VMs that are off (ADR-0035).

use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use super::vms::{view, vm_output, vm_schema};
use super::{Ctx, Effect, Notes, Output, QUICK, Tool, ToolError, bool_arg, input, pick};
use super::{reference, required};
use crate::avmd::Next;

/// Longest a tool works, within the time agents give a call.
const MAX_SECS: u64 = 600;
/// A snapshot takes seconds as a rule. `avmd` ends it even when nobody
/// waits any more.
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(MAX_SECS);

pub(super) const LIST: Tool = Tool {
    name: "vm_snapshots",
    title: "List a VM's snapshots",
    description: "List the snapshots of a VM, newest first. One whose state is not `ready` is \
        unfinished and can only be deleted. Read-only.",
    input_schema: vm_input,
    output_schema: list_schema,
    effect: Effect::ReadOnly,
    run: list,
};

pub(super) const CREATE: Tool = Tool {
    name: "vm_snapshot_create",
    title: "Take a snapshot of a VM",
    description: "Save the state of a stopped VM (its disk, firmware variables and TPM) under a \
        name, to go back to it later with vm_snapshot_restore. Settings and CD-ROMs are not \
        part of it. Stop the VM first (vm_stop). Good before a risky change in a VM the user \
        wants to keep.",
    input_schema: create_input,
    output_schema: vm_schema,
    effect: Effect::Additive { idempotent: false },
    run: create,
};

pub(super) const RESTORE: Tool = Tool {
    name: "vm_snapshot_restore",
    title: "Take a VM back to a snapshot",
    description: "Take a stopped VM back to a snapshot. EVERYTHING that changed in the VM since \
        then is lost, unless `snapshot_first` is true: then the current state is saved as a new \
        snapshot before. The snapshot itself stays. Passwords inside the guest are those of \
        that time again.",
    input_schema: restore_input,
    output_schema: vm_schema,
    // Not idempotent: the VM may have run since, and `snapshot_first` adds
    // a snapshot each time.
    effect: Effect::Destructive { idempotent: false },
    run: restore,
};

pub(super) const DELETE: Tool = Tool {
    name: "vm_snapshot_delete",
    title: "Delete a snapshot",
    description: "Delete a snapshot of a stopped VM. The VM's current state stays as it is, but \
        it cannot go back to that snapshot any more. Cannot be undone.",
    input_schema: snapshot_input,
    output_schema: vm_schema,
    effect: Effect::Destructive { idempotent: false },
    run: delete,
};

pub(super) const CLONE: Tool = Tool {
    name: "vm_clone",
    title: "Copy a VM",
    description: "Copy a stopped VM into a new, independent VM with its settings, disk and \
        firmware state, without its snapshots; to try something while the first VM stays as it \
        is. The copy is stopped. Inside, both are the same system with the same accounts. A \
        copy of a VM from a template takes only the space of the differences. A copy that \
        takes longer than 10 minutes is cancelled; `avm vm clone` has no such limit.",
    input_schema: clone_input,
    output_schema: vm_schema,
    effect: Effect::Additive { idempotent: false },
    run: clone,
};

fn vm_input() -> Value {
    input(json!({ "vm": reference("VM") }), &["vm"])
}

fn name_of(what: &str) -> Value {
    json!({
        "type": "string", "minLength": 1, "maxLength": 63,
        "description": format!("The {what}'s name: letters, digits, `-` and `_`.")
    })
}

fn create_input() -> Value {
    input(
        json!({ "vm": reference("VM"), "name": name_of("snapshot") }),
        &["vm", "name"],
    )
}

fn snapshot_input() -> Value {
    input(
        json!({ "vm": reference("VM"), "snapshot": reference("Snapshot") }),
        &["vm", "snapshot"],
    )
}

fn restore_input() -> Value {
    input(
        json!({
            "vm": reference("VM"),
            "snapshot": reference("Snapshot"),
            "snapshot_first": {
                "type": "boolean",
                "description": "Save the current state as a new snapshot first; default false: \
                    it is lost."
            }
        }),
        &["vm", "snapshot"],
    )
}

fn clone_input() -> Value {
    input(
        json!({ "vm": reference("VM"), "name": name_of("copy") }),
        &["vm", "name"],
    )
}

/// A snapshot as agents see it.
pub(super) fn snapshot_view(s: &Value) -> Value {
    Value::Object(pick(s, &["id", "name", "state", "created_ms"]))
}

pub(super) fn snapshots_schema() -> Value {
    json!({
        "type": "array",
        "items": {
            "type": "object",
            "properties": {
                "id": { "type": "string" },
                "name": { "type": "string" },
                "state": { "type": "string", "enum": ["creating", "ready", "deleting"] },
                "created_ms": { "type": "integer" }
            },
            "required": ["id", "name", "state"]
        }
    })
}

fn list_schema() -> Value {
    json!({
        "type": "object",
        "properties": { "snapshots": snapshots_schema() },
        "required": ["snapshots"]
    })
}

fn list(ctx: &mut Ctx<'_>, args: &Map<String, Value>) -> Result<Output, ToolError> {
    let all = ctx.call(
        "snapshot.list",
        json!({ "vm": required(args, "vm") }),
        QUICK,
    )?;
    let snapshots: Vec<Value> = all
        .as_array()
        .into_iter()
        .flatten()
        .map(snapshot_view)
        .collect();
    let mut summary = format!("{} snapshots", snapshots.len());
    for s in &snapshots {
        summary.push_str(&format!(
            "\n- {}: {}",
            s["name"].as_str().unwrap_or("?"),
            s["state"].as_str().unwrap_or("?")
        ));
    }
    Ok(Output {
        summary,
        structured: json!({ "snapshots": snapshots }),
    })
}

fn create(ctx: &mut Ctx<'_>, args: &Map<String, Value>) -> Result<Output, ToolError> {
    let name = required(args, "name");
    let vm = ctx.call(
        "snapshot.create",
        json!({ "vm": required(args, "vm"), "name": name }),
        SNAPSHOT_TIMEOUT,
    )?;
    Ok(vm_output(
        view(&vm),
        &format!("took snapshot {name:?} of VM "),
    ))
}

fn restore(ctx: &mut Ctx<'_>, args: &Map<String, Value>) -> Result<Output, ToolError> {
    let snapshot = required(args, "snapshot");
    let first = bool_arg(args, "snapshot_first");
    let vm = view(&ctx.call(
        "snapshot.restore",
        json!({ "vm": required(args, "vm"), "snapshot": snapshot, "snapshot_first": first }),
        SNAPSHOT_TIMEOUT,
    )?);
    let mut out = vm_output(vm, &format!("went back to snapshot {snapshot:?}: VM "));
    if first && let Some(saved) = out.structured["snapshots"][0]["name"].as_str() {
        out.summary
            .push_str(&format!("; the state before is saved as {saved:?}"));
    }
    Ok(out)
}

fn delete(ctx: &mut Ctx<'_>, args: &Map<String, Value>) -> Result<Output, ToolError> {
    let snapshot = required(args, "snapshot");
    let vm = ctx.call(
        "snapshot.delete",
        json!({ "vm": required(args, "vm"), "snapshot": snapshot }),
        SNAPSHOT_TIMEOUT,
    )?;
    Ok(vm_output(
        view(&vm),
        &format!("deleted snapshot {snapshot:?} of VM "),
    ))
}

fn clone(ctx: &mut Ctx<'_>, args: &Map<String, Value>) -> Result<Output, ToolError> {
    let source = required(args, "vm");
    let started = Instant::now();
    let mut stopped = None;
    let mut last = 0;
    let mut on_note = |notes: &mut Notes<'_>, method: &str, p: &Value| -> Next {
        if method != "vm.clone_progress" {
            return Next::Wait;
        }
        let percent = p["percent"].as_f64().unwrap_or(0.0) as u64;
        if percent >= last + 5 {
            notes.progress(&format!("copied {percent} %"));
            last = percent;
        }
        if notes.cancelled() {
            stopped = Some("the copy was cancelled; if it had just finished, vm_list shows it");
        } else if started.elapsed().as_secs() >= MAX_SECS {
            stopped = Some(
                "the copy took longer than 10 minutes and was cancelled. The user can run \
                 `avm vm clone`, which has no such limit",
            );
        }
        if stopped.is_some() {
            Next::Stop
        } else {
            Next::Wait
        }
    };
    let result = ctx.call_streaming(
        "vm.clone",
        json!({ "vm": source, "name": required(args, "name") }),
        SNAPSHOT_TIMEOUT,
        &mut on_note,
    );
    if let Some(why) = stopped {
        return Err(ToolError::new(why));
    }
    Ok(vm_output(
        view(&result?),
        &format!("copied VM {source:?}: "),
    ))
}
