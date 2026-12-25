// SPDX-License-Identifier: Apache-2.0

//! Template tools: list, show, build and delete the base images VMs and test
//! targets are created from (ADR-0020).

use std::time::Duration;

use serde_json::{Map, Value, json};

use super::{
    Ctx, Effect, Output, QUICK, Tool, ToolError, bool_arg, input, no_arguments, pick, reference,
    required, short, string_arg, u64_arg,
};

pub(super) const LIST: Tool = Tool {
    name: "template_list",
    title: "List templates",
    description: "List A-VM's templates: the prepared Linux and Windows base images that \
        VMs and test targets are created from, with their state (building, ready, \
        failed) and the VMs that use them. Read-only.",
    input_schema: no_arguments,
    output_schema: list_schema,
    effect: Effect::ReadOnly,
    run: template_list,
};

pub(super) const SHOW: Tool = Tool {
    name: "template_show",
    title: "Show a template",
    description: "Show one template: its state, the build's progress while it builds \
        and the error if it failed, the guest OS, firmware, guest user, how the guest \
        agent was installed, and the VMs created from it. Read-only; poll it after \
        template_create until the state is ready or failed.",
    input_schema: show_input,
    output_schema: show_schema,
    effect: Effect::ReadOnly,
    run: template_show,
};

pub(super) const CREATE: Tool = Tool {
    name: "template_create",
    title: "Build a template",
    description: "Start building a template: a Linux template from a cloud image \
        (`image`, e.g. a Debian genericcloud qcow2), a Windows 11 template from the \
        user's installation ISO (`iso`), or a Linux live ISO template (`iso` with \
        `guest_os: linux`), whose VMs boot the ISO as it is, without a login: suites \
        check them with serial, screenshot and keys steps. Or make one from a template \
        that exists (`from`) by running a script (`setup`) in it, for example to install a \
        toolchain once instead of in every run; what the script leaves behind, secrets \
        too, is in every VM of the new template. Or make one from a VM that is off and came \
        from a template (`from_vm`), as it was set up by hand. Paths are on the host, absolute or relative to \
        the project directory, and must lie in the project directory or a directory the \
        user allowed (`avm mcp allow`). Returns at once in state building; a Linux build \
        takes about a minute, a Windows build up to two hours. Poll template_show.",
    input_schema: create_input,
    output_schema: show_schema,
    effect: Effect::Additive { idempotent: false },
    run: template_create,
};

pub(super) const DELETE: Tool = Tool {
    name: "template_delete",
    title: "Delete a template",
    description: "Delete a template and its base image. Refused while VMs created from \
        it or templates made from it exist (delete them first) or while it builds. Cannot be undone.",
    input_schema: show_input,
    output_schema: deleted_schema,
    effect: Effect::Destructive { idempotent: false },
    run: template_delete,
};

/// The fields of a template an agent acts on; the disk path and digest stay
/// out (`avm template show` has them).
fn view(t: &Value) -> Value {
    Value::Object(pick(
        t,
        &[
            "id",
            "name",
            "guest_os",
            "state",
            "progress",
            "error",
            "size_bytes",
            "firmware",
            "guest_user",
            "source",
            "guest_agent",
            "created_ms",
            "ready_ms",
            "vms",
            "parent",
            "parent_id",
            "setup_sha256",
            "children",
            "kind",
            "boot_menu_enter",
            "ready_text",
            "iso_sha256",
            "login_user",
        ],
    ))
}

fn view_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" },
            "name": { "type": "string" },
            "guest_os": { "type": "string", "enum": ["linux", "windows10", "windows11", "other"] },
            "state": { "type": "string", "enum": ["building", "ready", "failed"] },
            "progress": { "type": "string", "description": "The build's last step, while it builds." },
            "error": { "type": "string", "description": "Why the build failed." },
            "size_bytes": { "type": "integer" },
            "firmware": { "type": "string" },
            "guest_user": { "type": "string", "description": "The account in guests from this template." },
            "source": { "type": "string" },
            "guest_agent": { "type": "string", "description": "How the QEMU Guest Agent got in (Linux): pinned, package_manager or none." },
            "created_ms": { "type": "integer" },
            "ready_ms": { "type": "integer" },
            "vms": { "type": "array", "items": { "type": "string" }, "description": "VMs created from it." },
            "parent": { "type": "string", "description": "The template it lies on: made from it with a setup script, or from a VM of it." },
            "parent_id": { "type": "string" },
            "setup_sha256": { "type": "string", "description": "SHA-256 of that setup script." },
            "children": { "type": "array", "items": { "type": "string" }, "description": "Templates made from it; it cannot be deleted while there are any." },
            "kind": { "type": "string", "enum": ["disk", "live_iso"], "description": "live_iso: its VMs boot an ISO as it is; with login_user, test runs log in on its serial console." },
            "boot_menu_enter": { "type": "boolean", "description": "Live ISO: Enter is pressed at a still boot menu." },
            "ready_text": { "type": "string", "description": "Live ISO: the serial text that makes its VMs ready." },
            "iso_sha256": { "type": "string", "description": "Live ISO: SHA-256 of the ISO, once ready." },
            "login_user": { "type": "string", "description": "Live ISO with a serial console login: the user test runs log in as. The password is never returned." }
        },
        "required": ["id", "name", "guest_os", "state"]
    })
}

fn line(t: &Value) -> String {
    let mut s = format!(
        "{} ({}, {}): {}",
        t["name"].as_str().unwrap_or("?"),
        short(&t["id"]),
        t["guest_os"].as_str().unwrap_or("?"),
        t["state"].as_str().unwrap_or("?")
    );
    if let Some(p) = t["progress"].as_str() {
        s.push_str(&format!(", {p}"));
    }
    if let Some(e) = t["error"].as_str() {
        s.push_str(&format!(", error: {e}"));
    }
    s
}

fn list_schema() -> Value {
    json!({
        "type": "object",
        "properties": { "templates": { "type": "array", "items": view_schema() } },
        "required": ["templates"]
    })
}

fn template_list(ctx: &mut Ctx<'_>, _args: &Map<String, Value>) -> Result<Output, ToolError> {
    let list = ctx.call("template.list", Value::Null, QUICK)?;
    let templates: Vec<Value> = list.as_array().into_iter().flatten().map(view).collect();
    let mut summary = format!("{} templates", templates.len());
    for t in &templates {
        summary.push_str(&format!("\n- {}", line(t)));
    }
    Ok(Output {
        summary,
        structured: json!({ "templates": templates }),
        image: None,
    })
}

fn show_input() -> Value {
    input(json!({ "template": reference("template") }), &["template"])
}

fn show_schema() -> Value {
    view_schema()
}

fn template_show(ctx: &mut Ctx<'_>, args: &Map<String, Value>) -> Result<Output, ToolError> {
    let t = ctx.call(
        "template.show",
        json!({ "template": required(args, "template") }),
        QUICK,
    )?;
    let t = view(&t);
    Ok(Output {
        summary: format!("template {}", line(&t)),
        structured: t,
        image: None,
    })
}

fn create_input() -> Value {
    input(
        json!({
            "name": {
                "type": "string", "minLength": 1, "maxLength": 64,
                "description": "The new template's name."
            },
            "image": {
                "type": "string", "minLength": 1,
                "description": "Linux: the cloud image (qcow2) to build from."
            },
            "iso": {
                "type": "string", "minLength": 1,
                "description": "Windows 11: the user's installation ISO; with guest_os linux, a Linux live ISO."
            },
            "guest_os": {
                "type": "string", "enum": ["linux", "windows11"],
                "description": "With iso: what it holds. Default windows11."
            },
            "boot_menu_enter": {
                "type": "boolean",
                "description": "Linux ISO: press Enter at a still boot menu (default true)."
            },
            "ready_text": {
                "type": "string", "minLength": 1, "maxLength": 200,
                "description": "Linux ISO: its VMs are ready once this text appears on the serial port; without it, once the screen stands still for 10 s."
            },
            "login_user": {
                "type": "string", "minLength": 1, "maxLength": 32,
                "description": "Linux ISO: log in on the serial console as this user, so test runs can run commands in the live system (run and script steps). Needs login_password; not with ready_text."
            },
            "login_password": {
                "type": "string", "minLength": 1, "maxLength": 256,
                "description": "Linux ISO: the password of login_user. Kept only in A-VM's store; it is never returned, logged or shown."
            },
            "from": {
                "type": "string", "minLength": 1,
                "description": "Make it from this ready template (name or id prefix) with `setup`. The guest system, account and firmware are that template's."
            },
            "from_vm": {
                "type": "string", "minLength": 1,
                "description": "Make it from this VM (name or id prefix), which must be off and come from a template. The VM is copied and stays as it is; its files are in every VM of the new template. Takes no other field than name."
            },
            "setup": {
                "type": "string", "minLength": 1,
                "description": "With from: path of the script to run in the guest (at most 28 KiB), as the guest account, which may use sudo or is an administrator. It must end with exit code 0 and must not restart the guest."
            },
            "shell": {
                "type": "string", "enum": ["sh", "bash", "powershell"],
                "description": "With from: the script's shell. Default: sh for Linux, powershell for Windows."
            },
            "vcpus": {
                "type": "integer", "minimum": 1, "maximum": 255,
                "description": "With from: for the build and for VMs of the template; default: that template's."
            },
            "memory_mib": {
                "type": "integer", "minimum": 128,
                "description": "With from: as vcpus."
            },
            "disk_size_gib": {
                "type": "integer", "minimum": 1, "maximum": 65536,
                "description": "With from, Linux: the disk's size; default 20, or more if that template's disk is larger."
            },
            "edition": {
                "type": "string", "minLength": 1,
                "description": "Windows: the edition to install, e.g. \"Windows 11 Pro\"."
            },
            "firmware": {
                "type": "string", "enum": ["bios", "uefi", "uefi_secure_boot_tpm"],
                "description": "Default: uefi for Linux, the host's best for Windows 11."
            },
            "offline": {
                "type": "boolean",
                "description": "Linux image, or from a Linux template: build without network access in the guest."
            },
            "build_timeout_secs": {
                "type": "integer", "minimum": 60, "maximum": 86400,
                "description": "How long the build may take; with from, how long the script may run (default 3600)."
            }
        }),
        &["name"],
    )
}

/// Starting a build checks and copies the source before it returns.
const CREATE_TIMEOUT: Duration = Duration::from_secs(300);

/// The fields that go with `from` only.
const LAYER_FIELDS: [&str; 5] = ["setup", "shell", "vcpus", "memory_mib", "disk_size_gib"];
/// The fields of the other kinds of templates.
const SOURCE_FIELDS: [&str; 9] = [
    "image",
    "iso",
    "guest_os",
    "boot_menu_enter",
    "ready_text",
    "login_user",
    "login_password",
    "edition",
    "firmware",
];

/// The parameters of a template made from the template `from`.
fn layer_params(ctx: &Ctx<'_>, args: &Map<String, Value>, from: &str) -> Result<Value, ToolError> {
    if let Some(key) = SOURCE_FIELDS.iter().find(|k| args.contains_key(**k)) {
        return Err(ToolError::new(format!(
            "`{key}` does not go with `from`: the guest system is that template's"
        )));
    }
    let setup = string_arg(args, "setup")
        .ok_or_else(|| ToolError::new("`from` needs `setup`, the script to run in the guest"))?;
    let mut params = json!({
        "name": required(args, "name"),
        "from": from,
        "setup": ctx.host_path(setup, "setup")?,
    });
    if let Some(shell) = string_arg(args, "shell") {
        params["shell"] = json!(shell);
    }
    for key in ["vcpus", "memory_mib"] {
        if let Some(n) = u64_arg(args, key) {
            params[key] = json!(n);
        }
    }
    if let Some(gib) = u64_arg(args, "disk_size_gib") {
        params["disk_size_bytes"] = json!(gib << 30);
    }
    Ok(params)
}

/// The parameters of a template made from the VM `from_vm`.
fn vm_params(args: &Map<String, Value>, vm: &str) -> Result<Value, ToolError> {
    if let Some(key) = args.keys().find(|k| *k != "name" && *k != "from_vm") {
        return Err(ToolError::new(format!(
            "`{key}` does not go with `from_vm`: everything comes from the VM"
        )));
    }
    Ok(json!({ "name": required(args, "name"), "from_vm": vm }))
}

fn template_create(ctx: &mut Ctx<'_>, args: &Map<String, Value>) -> Result<Output, ToolError> {
    let params = if let Some(vm) = string_arg(args, "from_vm") {
        vm_params(args, vm)?
    } else if let Some(from) = string_arg(args, "from") {
        layer_params(ctx, args, from)?
    } else {
        source_params(ctx, args)?
    };
    start_build(ctx, args, params)
}

/// The parameters of a template built from an image or ISO.
fn source_params(ctx: &Ctx<'_>, args: &Map<String, Value>) -> Result<Value, ToolError> {
    if let Some(key) = LAYER_FIELDS.iter().find(|k| args.contains_key(**k)) {
        return Err(ToolError::new(format!(
            "`{key}` goes with `from`, the template to make this one from"
        )));
    }
    let mut params = json!({ "name": required(args, "name") });
    let linux_iso =
        string_arg(args, "iso").is_some() && string_arg(args, "guest_os") == Some("linux");
    let login = args.contains_key("login_user") || args.contains_key("login_password");
    let iso_options =
        args.contains_key("boot_menu_enter") || args.contains_key("ready_text") || login;
    if (iso_options || args.contains_key("guest_os")) && string_arg(args, "iso").is_none()
        || iso_options && !linux_iso
    {
        return Err(ToolError::new(
            "guest_os, boot_menu_enter, ready_text and the login are for an ISO; \
             boot_menu_enter, ready_text and login_user/login_password for a Linux ISO \
             (iso with guest_os linux)",
        ));
    }
    match (
        string_arg(args, "login_user"),
        string_arg(args, "login_password"),
    ) {
        (Some(user), Some(password)) => {
            params["login_user"] = json!(user);
            params["login_password"] = json!(password);
        }
        (None, None) => {}
        _ => {
            return Err(ToolError::new("login_user and login_password go together"));
        }
    }
    if let Some(enter) = args.get("boot_menu_enter").and_then(Value::as_bool) {
        params["boot_menu_enter"] = json!(enter);
    }
    if let Some(text) = string_arg(args, "ready_text") {
        params["ready_text"] = json!(text);
    }
    match (string_arg(args, "image"), string_arg(args, "iso")) {
        (Some(image), None) => {
            params["image"] = json!(ctx.host_path(image, "image")?);
            params["guest_os"] = json!("linux");
        }
        (None, Some(iso)) => {
            params["iso"] = json!(ctx.host_path(iso, "iso")?);
            params["guest_os"] = json!(string_arg(args, "guest_os").unwrap_or("windows11"));
        }
        _ => {
            return Err(ToolError::new(
                "give exactly one of `image` (a Linux cloud image), `iso` (a Windows 11 ISO, or a \
                 Linux live ISO), `from` (a template to make this one from) and `from_vm` (a VM)",
            ));
        }
    }
    for key in ["edition", "firmware"] {
        if let Some(v) = string_arg(args, key) {
            params[key] = json!(v);
        }
    }
    Ok(params)
}

fn start_build(
    ctx: &mut Ctx<'_>,
    args: &Map<String, Value>,
    mut params: Value,
) -> Result<Output, ToolError> {
    if let Some(secs) = u64_arg(args, "build_timeout_secs") {
        params["build_timeout_secs"] = json!(secs);
    }
    if bool_arg(args, "offline") {
        params["offline"] = json!(true);
    }
    let t = view(&ctx.call("template.create", params, CREATE_TIMEOUT)?);
    Ok(Output {
        summary: format!(
            "template {}; the build runs on. Poll template_show until it is ready or failed.",
            line(&t)
        ),
        structured: t,
        image: None,
    })
}

fn deleted_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" },
            "name": { "type": "string" },
            "leftover_files": {
                "type": "array", "items": { "type": "string" },
                "description": "Files that could not be removed."
            }
        },
        "required": ["id", "name", "leftover_files"]
    })
}

const DELETE_TIMEOUT: Duration = Duration::from_secs(120);

fn template_delete(ctx: &mut Ctx<'_>, args: &Map<String, Value>) -> Result<Output, ToolError> {
    let d = ctx.call(
        "template.delete",
        json!({ "template": required(args, "template") }),
        DELETE_TIMEOUT,
    )?;
    let mut summary = format!(
        "deleted template {} ({})",
        d["name"].as_str().unwrap_or("?"),
        short(&d["id"])
    );
    if d["leftover_files"]
        .as_array()
        .is_some_and(|l| !l.is_empty())
    {
        summary.push_str(&format!("; left behind: {}", d["leftover_files"]));
    }
    Ok(Output {
        summary,
        structured: Value::Object(pick(&d, &["id", "name", "leftover_files"])),
        image: None,
    })
}
