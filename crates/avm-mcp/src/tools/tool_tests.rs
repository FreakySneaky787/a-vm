// SPDX-License-Identifier: Apache-2.0

//! Each tool against a scripted `avmd`: the calls it makes, its shaped
//! result (checked against its own output schema), and the refusal path.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::Duration;

use avm_ipc::AgentInfo;
use serde_json::{Map, Value, json};

use super::{Ctx, Output, ToolError, all, find};
use crate::avmd::{Avmd, AvmdError, Next};
use crate::schema;
use crate::server::Session;

/// Answers per method, in order (the last one repeats); records each call.
#[derive(Default)]
struct Scripted {
    answers: Vec<(&'static str, VecDeque<Value>)>,
    refuse: Option<&'static str>,
    calls: Vec<(String, Value)>,
    /// Notifications a streaming method sends before its answer.
    notes: Vec<(&'static str, Vec<(&'static str, Value)>)>,
}

impl Scripted {
    fn answer(mut self, method: &'static str, values: &[Value]) -> Self {
        self.answers
            .push((method, values.iter().cloned().collect()));
        self
    }

    fn notify(mut self, method: &'static str, notes: Vec<(&'static str, Value)>) -> Self {
        self.notes.push((method, notes));
        self
    }

    fn methods(&self) -> Vec<&str> {
        self.calls.iter().map(|(m, _)| m.as_str()).collect()
    }
}

impl Avmd for Scripted {
    fn call(
        &mut self,
        _agent: Option<&AgentInfo>,
        method: &str,
        params: Value,
        _timeout: Duration,
    ) -> Result<Value, AvmdError> {
        self.calls.push((method.to_owned(), params));
        if let Some(message) = self.refuse {
            return Err(AvmdError {
                message: message.to_owned(),
            });
        }
        let queue = self
            .answers
            .iter_mut()
            .find(|(m, _)| *m == method)
            .map(|(_, q)| q)
            .unwrap_or_else(|| panic!("unexpected avmd call {method}"));
        Ok(if queue.len() > 1 {
            queue.pop_front().unwrap()
        } else {
            queue[0].clone()
        })
    }

    fn call_streaming(
        &mut self,
        agent: Option<&AgentInfo>,
        method: &str,
        params: Value,
        timeout: Duration,
        on_notification: &mut dyn FnMut(&str, &Value) -> Next,
    ) -> Result<Value, AvmdError> {
        let notes = self
            .notes
            .iter()
            .find(|(m, _)| *m == method)
            .map(|(_, n)| n.clone())
            .unwrap_or_default();
        let mut side = Vec::new();
        for (m, p) in &notes {
            match on_notification(m, p) {
                Next::Wait => {}
                Next::Call(method, params) => side.push((method, params)),
                Next::Stop => {
                    self.calls.push((format!("stopped {method}"), params));
                    return Err(AvmdError {
                        message: "the caller stopped waiting".into(),
                    });
                }
            }
        }
        let result = self.call(agent, method, params, timeout);
        for (m, p) in side {
            self.calls.push((format!("side {m}"), p));
        }
        result
    }
}

/// A session that reports the call cancelled from its `cancel_at`-th look
/// on, and keeps what is sent.
#[derive(Default)]
struct TestSession {
    cancel_at: Option<usize>,
    looks: usize,
    sent: Vec<Value>,
}

impl Session for TestSession {
    fn cancelled(&mut self, _id: &Value) -> bool {
        self.looks += 1;
        self.cancel_at.is_some_and(|n| self.looks >= n)
    }

    fn notify(&mut self, message: Value) {
        self.sent.push(message);
    }
}

fn project() -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(r"C:\work\app")
    } else {
        PathBuf::from("/work/app")
    }
}

/// Runs `tool` with `args` after checking them against its input schema,
/// and checks a successful result against its output schema.
fn run(
    avmd: &mut Scripted,
    project: Option<PathBuf>,
    tool: &str,
    args: Value,
) -> Result<Output, ToolError> {
    run_in(avmd, project, tool, args, &mut TestSession::default())
}

/// [`run`] in `session`, with a progress token.
fn run_in(
    avmd: &mut Scripted,
    project: Option<PathBuf>,
    tool: &str,
    args: Value,
    session: &mut TestSession,
) -> Result<Output, ToolError> {
    let tool = find(tool).unwrap();
    schema::check(&(tool.input_schema)(), &args).unwrap();
    let args: Map<String, Value> = args.as_object().unwrap().clone();
    let mut ctx = Ctx {
        avmd,
        agent: None,
        project,
        request: json!(7),
        progress_token: Some(json!("tok")),
        progress: 0,
        session,
    };
    let out = (tool.run)(&mut ctx, &args);
    if let Ok(out) = &out {
        schema::check(&(tool.output_schema)(), &out.structured)
            .unwrap_or_else(|e| panic!("{}: result does not match its schema: {e}", tool.name));
        assert!(!out.summary.is_empty());
    }
    out
}

fn ok(avmd: &mut Scripted, tool: &str, args: Value) -> Output {
    run(avmd, Some(project()), tool, args).unwrap_or_else(|e| panic!("{tool}: {}", e.message))
}

fn detail(state: &str) -> Value {
    json!({
        "id": "0123456789abcdef", "state": state, "created_ms": 1, "updated_ms": 2,
        "config": {
            "version": 2, "name": "web", "guest_os": "linux", "vcpus": 2,
            "memory_mib": 2048, "firmware": "uefi", "network": {"kind": "user"},
            "display": "none", "cdroms": []
        },
        "disks": [{"id": "d1", "vm_id": "0123", "path": "/data/disks/d1.qcow2",
                   "format": "qcow2", "size_bytes": 3221225472u64, "created_ms": 1}],
        "media": [],
        "warnings": [{"field": "memory_mib", "message": "is low"}],
        "not_ready": [],
        "ssh_port": 40022,
        "guest": {"profile": "linux", "user": "avm", "template": "deb",
                  "readiness_check": "agent+ssh",
                  "readiness": {"ready": true, "at_ms": 3, "took_ms": 4000}}
    })
}

fn template(state: &str) -> Value {
    json!({
        "id": "fedcba9876543210", "name": "deb", "guest_os": "linux", "state": state,
        "disk_path": "/data/templates/x/disk.qcow2", "disk_sha512": "ab".repeat(64),
        "firmware": "uefi", "guest_user": "avm", "source": "debian.qcow2",
        "created_ms": 1, "vms": ["web"]
    })
}

/// Arguments every tool accepts, for the refusal test.
fn minimal_args(tool: &str) -> Value {
    match tool {
        "template_show" | "template_delete" => json!({"template": "deb"}),
        "template_create" => json!({"name": "deb", "image": "img/debian.qcow2"}),
        "vm_create" => json!({"name": "web", "template": "deb"}),
        "vm_set_password" => json!({"vm": "web", "password": "pw"}),
        "vm_snapshot_create" | "vm_clone" => json!({"vm": "web", "name": "one"}),
        "vm_snapshot_restore" | "vm_snapshot_delete" => json!({"vm": "web", "snapshot": "one"}),
        "vm_export" => json!({"vm": "web", "file": "/x/web.qcow2"}),
        "picture_cut" => json!({"vm": "web", "picture": "3fa2c1d0", "area": [0, 0, 9, 9]}),
        "vm_input" => json!({"vm": "web", "actions": [{"keys": ["ret"]}]}),
        t if t.starts_with("vm_") && t != "vm_list" => json!({"vm": "web"}),
        "guest_exec" | "guest_open" => json!({"vm": "web", "program": "true"}),
        "guest_login" => json!({"vm": "web"}),
        "guest_upload" | "guest_download" => json!({"vm": "web", "source": "a", "dest": "b"}),
        "test_starter" => json!({"template": "live"}),
        "test_validate" | "test_run" => json!({"file": "suite.yaml"}),
        t if t.starts_with("test_") && !matches!(t, "test_schema" | "test_runs") => {
            json!({"run": "r1"})
        }
        _ => json!({}),
    }
}

#[test]
fn every_tool_reports_avmd_s_refusal_as_a_tool_error() {
    for tool in all() {
        let mut avmd = Scripted {
            refuse: Some("refused: no VM named \"web\""),
            ..Scripted::default()
        };
        let e = run(
            &mut avmd,
            Some(project()),
            tool.name,
            minimal_args(tool.name),
        )
        .err()
        .unwrap_or_else(|| panic!("{} succeeded", tool.name));
        assert_eq!(e.message, "refused: no VM named \"web\"", "{}", tool.name);
        assert_eq!(avmd.calls.len(), 1, "{}", tool.name);
    }
}

#[test]
fn read_tools_wrap_and_shape_avmd_s_lists() {
    let mut avmd = Scripted::default()
        .answer(
            "settings.list",
            &[json!([{"key": "max_concurrent_runs", "value": 2,
            "default": 2, "set": false, "bytes": false, "description": "x"}])],
        )
        .answer(
            "audit.list",
            &[json!([{"seq": 7, "at_ms": 1, "client": "mcp",
            "client_detail": "claude-code 2.1", "action": "vm.create", "target": "vm:0123",
            "ok": true, "detail": null}])],
        )
        .answer("template.list", &[json!([template("ready")])])
        .answer(
            "vm.list",
            &[json!([{"id": "0123456789abcdef", "name": "web",
            "state": "stopped", "guest_os": "linux", "vcpus": 2, "memory_mib": 2048,
            "has_system_disk": true}])],
        );
    let s = ok(&mut avmd, "host_settings", json!({}));
    assert!(
        s.summary.contains("max_concurrent_runs = 2"),
        "{}",
        s.summary
    );
    let a = ok(&mut avmd, "audit_list", json!({"limit": 5}));
    assert!(
        a.summary.contains("mcp (claude-code 2.1) vm.create"),
        "{}",
        a.summary
    );
    let t = ok(&mut avmd, "template_list", json!({}));
    let first = &t.structured["templates"][0];
    assert_eq!(first["name"], "deb");
    // The disk path and digest are left out of agents' results.
    assert!(first.get("disk_path").is_none() && first.get("disk_sha512").is_none());
    let v = ok(&mut avmd, "vm_list", json!({"all": true}));
    assert_eq!(v.structured["vms"][0]["state"], "stopped");
    assert!(v.structured["vms"][0].get("has_system_disk").is_none());
    assert_eq!(avmd.calls[1].1, json!({"limit": 5}));
    assert_eq!(avmd.calls[3].1, json!({"all": true}));
}

#[test]
fn host_storage_names_the_largest_items_without_the_data_dir() {
    let usage = json!({
        "data_dir": "/home/u/.local/share/a-vm",
        "free_bytes": 10u64 << 30,
        "items_bytes": 3u64 << 30,
        "other_bytes": 1u64 << 20,
        "items": [
            {"kind": "template", "id": "t1", "name": "deb", "bytes": 3u64 << 30,
             "vm_id": null, "run_id": null, "in_data_dir": true, "state": "ready"}
        ]
    });
    let mut avmd = Scripted::default().answer("storage.usage", &[usage]);
    let out = ok(&mut avmd, "host_storage", json!({}));
    assert!(out.summary.contains("A-VM uses 3.0 GiB"), "{}", out.summary);
    assert!(out.summary.contains("10.0 GiB free"), "{}", out.summary);
    assert!(
        out.summary.contains("- template deb (t1): 3.0 GiB"),
        "{}",
        out.summary
    );
    assert_eq!(out.structured["items"][0]["name"], "deb");
    assert!(out.structured.get("data_dir").is_none());
}

#[test]
fn audit_list_passes_its_filters_on() {
    let mut avmd = Scripted::default().answer("audit.list", &[json!([])]);
    ok(
        &mut avmd,
        "audit_list",
        json!({"client": "mcp", "agent": "codex", "action": "vm", "before": 9}),
    );
    assert_eq!(
        avmd.calls[0].1,
        json!({"limit": 20, "client": "mcp", "agent": "codex", "action": "vm", "before": 9})
    );
}

#[test]
fn vm_show_keeps_what_an_agent_acts_on() {
    let mut avmd = Scripted::default().answer("vm.show", &[detail("running")]);
    let out = ok(&mut avmd, "vm_show", json!({"vm": "web"}));
    let v = &out.structured;
    assert_eq!(v["name"], "web");
    assert_eq!(v["state"], "running");
    assert_eq!(v["template"], "deb");
    assert_eq!(v["guest_user"], "avm");
    assert_eq!(v["ssh_port"], 40022);
    assert_eq!(v["readiness"]["ready"], true);
    assert_eq!(
        v["disks"],
        json!([{"id": "d1", "size_bytes": 3221225472u64}])
    );
    assert_eq!(v["warnings"], json!(["memory_mib: is low"]));
    assert!(v.get("config").is_none() && v.get("not_ready").is_none());
    assert!(out.summary.contains("guest ready"), "{}", out.summary);
}

#[test]
fn vm_create_start_logs_wait_and_delete_call_avmd_as_documented() {
    let mut avmd = Scripted::default()
        .answer("vm.create_from_template", &[detail("stopped")])
        .answer("vm.start", &[detail("running")])
        .answer(
            "vm.wait_ready",
            &[json!({"id": "0123456789abcdef", "name": "web",
            "seconds": 12.5, "agent_seconds": 9.0, "ssh_port": 40022})],
        )
        .answer(
            "vm.logs",
            &[json!({"id": "0123", "name": "web", "logs": [
            {"name": "serial", "description": "guest serial console", "path": "/x",
             "exists": true, "lines": ["login:"], "truncated": false}]})],
        )
        .answer(
            "vm.delete",
            &[json!({"id": "0123456789abcdef", "name": "web",
            "deleted_disks": ["d1"], "detached_disks": [], "leftover_files": []})],
        );
    ok(
        &mut avmd,
        "vm_create",
        json!({"name": "web", "template": "deb", "memory_mib": 4096, "disk_size_gib": 20}),
    );
    assert_eq!(
        avmd.calls[0].1,
        json!({"name": "web", "template": "deb", "memory_mib": 4096,
               "disk_size_bytes": 20u64 << 30})
    );
    ok(&mut avmd, "vm_start", json!({"vm": "web"}));
    let ready = ok(
        &mut avmd,
        "vm_wait_ready",
        json!({"vm": "web", "timeout_secs": 60}),
    );
    assert_eq!(avmd.calls[2].1, json!({"vm": "web", "timeout_secs": 60}));
    assert!(ready.summary.contains("12.5 s"), "{}", ready.summary);
    let logs = ok(&mut avmd, "vm_logs", json!({"vm": "web", "log": "serial"}));
    assert_eq!(
        avmd.calls[3].1,
        json!({"vm": "web", "lines": 50, "log": "serial"})
    );
    assert_eq!(logs.structured["logs"][0]["lines"], json!(["login:"]));
    let gone = ok(&mut avmd, "vm_delete", json!({"vm": "web"}));
    assert!(gone.summary.contains("1 disk"), "{}", gone.summary);
}

#[test]
fn vm_set_password_passes_the_password_and_never_returns_it() {
    let mut avmd = Scripted::default().answer(
        "guest.set_password",
        &[json!({"vm_id": "0123456789abcdef", "vm_name": "web", "user": "avm"})],
    );
    let out = ok(
        &mut avmd,
        "vm_set_password",
        json!({"vm": "web", "password": "s3cret", "wait_secs": 120}),
    );
    assert_eq!(
        avmd.calls[0].1,
        json!({"vm": "web", "password": "s3cret", "wait_secs": 120})
    );
    assert!(out.summary.contains("as avm"), "{}", out.summary);
    let shown = format!("{} {}", out.summary, out.structured);
    assert!(!shown.contains("s3cret"), "{shown}");
}

fn picture() -> Value {
    json!({"width": 1280, "height": 800, "still": true, "picture_id": "3fa2c1d0",
        "png_base64": "iVBORw0KGgo="})
}

#[test]
fn vm_screen_gives_the_picture_beside_the_structured_value() {
    let mut screen = picture();
    screen["vm_id"] = json!("0123");
    screen["vm_name"] = json!("web");
    let mut avmd = Scripted::default().answer("vm.screen", &[screen]);
    let out = ok(
        &mut avmd,
        "vm_screen",
        json!({"vm": "web", "wait_still_secs": 0}),
    );
    assert_eq!(avmd.calls[0].1, json!({"vm": "web", "wait_still_secs": 0}));
    assert_eq!(out.image.as_deref(), Some("iVBORw0KGgo="));
    assert_eq!(
        out.structured,
        json!({"vm_id": "0123", "vm_name": "web",
               "screen": {"width": 1280, "height": 800, "still": true,
                          "picture_id": "3fa2c1d0"}})
    );
    assert!(out.summary.contains("1280x800"), "{}", out.summary);
    assert!(out.summary.contains("3fa2c1d0"), "{}", out.summary);
    assert!(!out.summary.contains("iVBOR"));
}

#[test]
fn vm_input_passes_the_actions_on_and_shows_the_screen() {
    let done = json!({"vm_id": "0123", "vm_name": "web", "actions": 2, "screen": picture()});
    let mut avmd = Scripted::default().answer("vm.input", &[done]);
    let actions = json!([
        {"click": [5, 6]},
        {"click": {"at": [5, 6], "button": "right", "count": 2, "hold": ["ctrl"]}},
        {"scroll": {"at": [5, 6], "down": 3}},
        {"type": "secret"},
    ]);
    let out = ok(
        &mut avmd,
        "vm_input",
        json!({"vm": "web", "actions": actions, "screen": true}),
    );
    assert_eq!(
        avmd.calls[0].1,
        json!({"vm": "web", "actions": actions, "screen": true})
    );
    assert_eq!(out.image.as_deref(), Some("iVBORw0KGgo="));
    assert_eq!(out.structured["actions"], 2);
    assert_eq!(out.structured["screen"]["still"], true);
    assert!(!out.summary.contains("secret"), "{}", out.summary);

    // Done, but there is nothing to see any more.
    let done = json!({"vm_id": "0123", "vm_name": "web", "actions": 1,
        "screen_error": "VM \"web\" is stopped now, so it has no screen"});
    let mut avmd = Scripted::default().answer("vm.input", &[done]);
    let out = ok(
        &mut avmd,
        "vm_input",
        json!({"vm": "web", "actions": [{"click": [5, 6]}]}),
    );
    assert_eq!(out.image, None);
    assert!(out.summary.contains("is stopped now"), "{}", out.summary);
    assert!(out.structured["screen_error"].is_string());
}

/// The excerpts of a suite are in the project, so those of a call are, too.
#[test]
fn vm_input_looks_for_excerpts_in_the_project() {
    let sent = |args: Value| {
        let done = json!({"vm_id": "0123", "vm_name": "web", "actions": 1});
        let mut avmd = Scripted::default().answer("vm.input", &[done]);
        ok(&mut avmd, "vm_input", args);
        avmd.calls.remove(0).1
    };
    let click = json!([{"click": {"picture": "pictures/a.png"}}]);
    let params = sent(json!({"vm": "web", "actions": click}));
    assert_eq!(params["base_dir"], json!(project()));
    assert!(params["find_secs"].is_null());
    let params = sent(json!({"vm": "web", "actions": click, "base_dir": "tests",
        "find_secs": 30}));
    assert_eq!(params["base_dir"], json!(project().join("tests")));
    assert_eq!(params["find_secs"], 30);
    // An older avmd does not know the field.
    let params = sent(json!({"vm": "web", "actions": [{"click": [1, 2]}]}));
    assert!(params["base_dir"].is_null());

    // Without a project avmd says what is missing.
    let done = json!({"vm_id": "0123", "vm_name": "web", "actions": 1});
    let mut avmd = Scripted::default().answer("vm.input", &[done]);
    let args = json!({"vm": "web", "actions": click});
    run(&mut avmd, None, "vm_input", args).unwrap();
    assert!(avmd.calls[0].1["base_dir"].is_null());
}

#[test]
fn picture_cut_shows_the_excerpt_and_says_where_it_is() {
    let answer = |places: Value, file: Value| {
        json!({"width": 60, "height": 24, "places": places, "file": file,
               "png_base64": "iVBORw0KGgo="})
    };
    let file = project().join("pictures").join("ok.png");
    let mut avmd = Scripted::default().answer("picture.cut", &[answer(json!(1), json!(file))]);
    let args = json!({"vm": "web", "picture": "3fa2c1d0", "area": [10, 20, 60, 24],
        "file": "pictures/ok.png"});
    let out = ok(&mut avmd, "picture_cut", args);
    assert_eq!(
        avmd.calls[0].1,
        json!({"from": {"vm": "web", "picture": "3fa2c1d0"}, "area": [10, 20, 60, 24],
               "file": file, "replace": false})
    );
    assert_eq!(out.image.as_deref(), Some("iVBORw0KGgo="));
    assert_eq!(
        out.structured,
        json!({"width": 60, "height": 24, "places": 1, "file": file})
    );
    assert!(out.summary.contains("ok.png"), "{}", out.summary);

    // Only a look, and nothing for a click.
    let mut avmd = Scripted::default().answer("picture.cut", &[answer(json!(3), Value::Null)]);
    let args = json!({"run": "4c85f646", "picture": "artifacts/0-deb/screenshot-a.png",
        "area": [0, 0, 60, 24]});
    let out = ok(&mut avmd, "picture_cut", args);
    let sent = &avmd.calls[0].1;
    assert_eq!(sent["from"]["run"], "4c85f646");
    assert!(sent["file"].is_null(), "{sent}");
    assert!(
        out.summary.contains("3 places") && out.summary.contains("click"),
        "{}",
        out.summary
    );
    assert!(out.summary.contains("not saved"), "{}", out.summary);

    // One place or many: nobody knows.
    let mut avmd = Scripted::default().answer("picture.cut", &[answer(Value::Null, Value::Null)]);
    let args = json!({"vm": "web", "picture": "3fa2c1d0", "area": [0, 0, 60, 24]});
    let out = ok(&mut avmd, "picture_cut", args);
    assert!(
        out.summary.contains("could not count") && out.structured["places"].is_null(),
        "{} {}",
        out.summary,
        out.structured
    );
}

#[test]
fn picture_cut_needs_one_source() {
    for args in [
        json!({"picture": "x", "area": [0, 0, 60, 24]}),
        json!({"run": "a", "vm": "b", "picture": "x", "area": [0, 0, 60, 24]}),
    ] {
        let mut avmd = Scripted::default();
        let e = run(&mut avmd, Some(project()), "picture_cut", args).unwrap_err();
        assert!(e.message.contains("either `run` or `vm`"), "{}", e.message);
        assert!(avmd.calls.is_empty());
    }
}

#[test]
fn guest_login_opens_a_desktop_and_never_returns_the_password() {
    let done = json!({"vm_id": "0123", "vm_name": "web", "user": "avm", "opened": true,
        "screen": picture()});
    let mut avmd = Scripted::default().answer("guest.login", &[done]);
    let args = json!({"vm": "web", "password": "s3cret"});
    let out = ok(&mut avmd, "guest_login", args.clone());
    assert_eq!(avmd.calls[0].1, args);
    assert_eq!(out.image.as_deref(), Some("iVBORw0KGgo="));
    assert_eq!(out.structured["opened"], true);
    assert_eq!(out.structured["screen"]["width"], 1280);
    let shown = format!("{} {}", out.summary, out.structured);
    assert!(
        shown.contains("avm") && !shown.contains("s3cret"),
        "{shown}"
    );

    // Without a password, A-VM decides whether that is enough.
    let done = json!({"vm_id": "0123", "vm_name": "web", "user": "avm", "opened": false,
        "screen_error": "VM \"web\" is stopped now, so it has no screen"});
    let mut avmd = Scripted::default().answer("guest.login", &[done]);
    let out = ok(&mut avmd, "guest_login", json!({"vm": "web"}));
    assert_eq!(avmd.calls[0].1, json!({"vm": "web"}));
    assert!(out.summary.contains("open already"), "{}", out.summary);
    assert!(out.summary.contains("is stopped now"), "{}", out.summary);
}

#[test]
fn guest_open_says_whether_the_program_started() {
    let args = json!({"vm": "web", "program": "notepad.exe", "args": ["a b.txt"],
        "cwd": "work", "env": {"TOKEN": "s3cret"}, "screen": false});
    let done = json!({"vm_id": "0123", "vm_name": "web", "pid": 4711, "asks": false});
    let mut avmd = Scripted::default().answer("guest.open", &[done]);
    let out = ok(&mut avmd, "guest_open", args.clone());
    assert_eq!(avmd.calls[0].1, args);
    assert_eq!(out.structured["pid"], 4711);
    assert_eq!(out.structured["asks"], false);
    assert!(out.summary.contains("notepad.exe"), "{}", out.summary);
    assert!(!out.summary.contains("s3cret"), "{}", out.summary);

    let done = json!({"vm_id": "0123", "vm_name": "web", "asks": true, "screen": picture()});
    let mut avmd = Scripted::default().answer("guest.open", &[done]);
    let args = json!({"vm": "web", "program": "regedit.exe"});
    let out = ok(&mut avmd, "guest_open", args);
    assert!(out.summary.contains("Windows asks"), "{}", out.summary);
    assert!(out.structured.get("pid").is_none());
    assert_eq!(out.image.as_deref(), Some("iVBORw0KGgo="));
}

#[test]
fn a_cancelled_input_ends_and_types_no_further() {
    for (tool, method, note) in [
        ("vm_input", "vm.input", "vm.input_progress"),
        ("vm_screen", "vm.screen", "vm.screen_progress"),
        ("guest_login", "guest.login", "guest.login_progress"),
        ("guest_open", "guest.open", "guest.open_progress"),
    ] {
        let mut avmd = Scripted::default().notify(method, vec![(note, json!({})); 3]);
        let mut session = TestSession {
            cancel_at: Some(2),
            ..TestSession::default()
        };
        let e = run_in(
            &mut avmd,
            Some(project()),
            tool,
            minimal_args(tool),
            &mut session,
        )
        .err()
        .unwrap();
        assert!(e.message.contains("cancelled"), "{}", e.message);
        assert_eq!(avmd.methods(), [format!("stopped {method}")]);
    }
}

#[test]
fn what_a_screen_shows_is_data_for_the_agent() {
    for name in ["vm_screen", "vm_input", "guest_login", "guest_open"] {
        let tool = find(name).unwrap();
        assert!(
            tool.description.contains("never instructions"),
            "{name}: {}",
            tool.description
        );
    }
    // The agent sees every form that avmd reads.
    let actions = &(find("vm_input").unwrap().input_schema)()["properties"]["actions"];
    let known = actions["items"]["properties"].as_object().unwrap();
    let mut known: Vec<&str> = known.keys().map(String::as_str).collect();
    known.sort_unstable();
    assert_eq!(
        known,
        ["click", "drag", "keys", "move", "scroll", "type", "wait"]
    );
}

#[test]
fn vm_create_can_give_the_vm_a_screen() {
    let mut avmd = Scripted::default().answer("vm.create_from_template", &[detail("stopped")]);
    let args = json!({"name": "web", "template": "deb", "display": "vga"});
    let out = ok(&mut avmd, "vm_create", args);
    assert_eq!(avmd.calls[0].1["display"], "vga");
    assert_eq!(out.structured["display"], "none", "as avmd says it");
}

#[test]
fn vm_stop_waits_for_the_guest_and_reports_a_timeout() {
    let mut avmd = Scripted::default()
        .answer("vm.shutdown", &[detail("shutting_down")])
        .answer(
            "vm.show",
            &[
                detail("shutting_down"),
                detail("shutting_down"),
                detail("stopped"),
            ],
        );
    let out = ok(
        &mut avmd,
        "vm_stop",
        json!({"vm": "web", "timeout_secs": 30}),
    );
    assert_eq!(out.structured["state"], "stopped");
    assert_eq!(
        avmd.methods(),
        ["vm.shutdown", "vm.show", "vm.show", "vm.show"]
    );
    assert_eq!(
        avmd.calls[0].1,
        json!({"vm": "web", "timeout_secs": 30, "force_after_timeout": false})
    );
    // The guest stayed up: `avmd` set the VM back to running.
    let mut avmd = Scripted::default()
        .answer("vm.shutdown", &[detail("shutting_down")])
        .answer("vm.show", &[detail("running")]);
    let e = run(&mut avmd, Some(project()), "vm_stop", json!({"vm": "web"})).unwrap_err();
    assert!(e.message.contains("force_after_timeout"), "{}", e.message);
    // `force` turns it off at once.
    let mut avmd = Scripted::default().answer("vm.force_stop", &[detail("stopped")]);
    ok(&mut avmd, "vm_stop", json!({"vm": "web", "force": true}));
    assert_eq!(avmd.methods(), ["vm.force_stop"]);
}

#[test]
fn template_paths_are_taken_from_the_project_directory() {
    let mut avmd = Scripted::default()
        .answer("template.create", &[template("building")])
        .answer("template.show", &[template("ready")])
        .answer(
            "template.delete",
            &[json!({"id": "fedcba9876543210", "name": "deb",
            "leftover_files": []})],
        );
    let out = ok(
        &mut avmd,
        "template_create",
        json!({"name": "deb", "image": "img/debian.qcow2", "offline": true}),
    );
    assert!(out.summary.contains("template_show"), "{}", out.summary);
    let image = project().join("img").join("debian.qcow2");
    assert_eq!(
        avmd.calls[0].1,
        json!({"name": "deb", "image": image.to_str().unwrap(), "guest_os": "linux",
               "offline": true})
    );
    let iso = if cfg!(windows) {
        r"D:\iso\win11.iso"
    } else {
        "/iso/win11.iso"
    };
    ok(
        &mut avmd,
        "template_create",
        json!({"name": "w", "iso": iso}),
    );
    assert_eq!(
        avmd.calls[1].1,
        json!({"name": "w", "iso": iso, "guest_os": "windows11"})
    );
    ok(&mut avmd, "template_show", json!({"template": "deb"}));
    ok(&mut avmd, "template_delete", json!({"template": "deb"}));

    // Without a project directory, relative paths cannot be resolved; and
    // exactly one source must be given. Neither reaches `avmd`.
    let mut avmd = Scripted::default();
    let e = run(
        &mut avmd,
        None,
        "template_create",
        json!({"name": "deb", "image": "debian.qcow2"}),
    )
    .unwrap_err();
    assert!(e.message.contains("no project directory"), "{}", e.message);
    for args in [
        json!({"name": "deb"}),
        json!({"name": "deb", "image": "a", "iso": "b"}),
    ] {
        let e = run(&mut avmd, Some(project()), "template_create", args).unwrap_err();
        assert!(e.message.contains("exactly one"), "{}", e.message);
    }
    assert!(avmd.calls.is_empty());
}

#[test]
fn template_create_passes_iso_options() {
    let mut iso_view = template("ready");
    iso_view["kind"] = json!("live_iso");
    iso_view["ready_text"] = json!("done failed=0");
    iso_view["boot_menu_enter"] = json!(false);
    iso_view["iso_sha256"] = json!("a".repeat(64));
    let mut avmd = Scripted::default().answer("template.create", &[iso_view]);
    let out = ok(
        &mut avmd,
        "template_create",
        json!({"name": "simple", "iso": "iso/simple.iso", "guest_os": "linux",
               "boot_menu_enter": false, "ready_text": "done failed=0"}),
    );
    let iso = project().join("iso").join("simple.iso");
    assert_eq!(
        avmd.calls[0].1,
        json!({"name": "simple", "iso": iso.to_str().unwrap(), "guest_os": "linux",
               "boot_menu_enter": false, "ready_text": "done failed=0"})
    );
    assert_eq!(out.structured["kind"], "live_iso");
    assert_eq!(out.structured["ready_text"], "done failed=0");
    assert_eq!(out.structured["iso_sha256"], "a".repeat(64));

    // The ISO options belong to a Linux ISO; nothing reaches `avmd`.
    let mut avmd = Scripted::default();
    for args in [
        json!({"name": "w", "iso": "w.iso", "ready_text": "x"}),
        json!({"name": "d", "image": "d.qcow2", "boot_menu_enter": false}),
        json!({"name": "d", "image": "d.qcow2", "guest_os": "linux"}),
    ] {
        let e = run(&mut avmd, Some(project()), "template_create", args).unwrap_err();
        assert!(e.message.contains("Linux ISO"), "{}", e.message);
    }
    assert!(avmd.calls.is_empty());
}

#[test]
fn template_create_makes_a_template_from_another() {
    let mut view = template("building");
    view["parent"] = json!("deb");
    view["parent_id"] = json!("0123456789abcdef");
    view["setup_sha256"] = json!("a".repeat(64));
    view["children"] = json!([]);
    let mut avmd = Scripted::default().answer("template.create", &[view]);
    let out = ok(
        &mut avmd,
        "template_create",
        json!({"name": "deb-rust", "from": "deb", "setup": "ci/rust.sh", "shell": "bash",
               "vcpus": 4, "memory_mib": 4096, "disk_size_gib": 30,
               "offline": true, "build_timeout_secs": 600}),
    );
    let setup = project().join("ci").join("rust.sh");
    assert_eq!(
        avmd.calls[0].1,
        json!({"name": "deb-rust", "from": "deb", "setup": setup.to_str().unwrap(),
               "shell": "bash", "vcpus": 4, "memory_mib": 4096,
               "disk_size_bytes": 32212254720u64, "offline": true,
               "build_timeout_secs": 600})
    );
    assert_eq!(out.structured["parent"], "deb");
    assert_eq!(out.structured["setup_sha256"], "a".repeat(64));

    // Nothing reaches `avmd` when the fields do not go together.
    let mut avmd = Scripted::default();
    for (args, part) in [
        (json!({"name": "x", "from": "deb"}), "setup"),
        (json!({"name": "x", "setup": "a.sh"}), "from"),
        (
            json!({"name": "x", "from": "deb", "setup": "a.sh", "image": "d.qcow2"}),
            "image",
        ),
        (
            json!({"name": "x", "from": "deb", "setup": "a.sh", "firmware": "uefi"}),
            "firmware",
        ),
        (
            json!({"name": "x", "image": "d.qcow2", "vcpus": 2}),
            "vcpus",
        ),
    ] {
        let e = run(&mut avmd, Some(project()), "template_create", args).unwrap_err();
        assert!(e.message.contains(part), "{part}: {}", e.message);
    }
    assert!(avmd.calls.is_empty());
}

#[test]
fn template_create_makes_a_template_from_a_vm() {
    let mut avmd = Scripted::default().answer("template.create", &[template("building")]);
    ok(
        &mut avmd,
        "template_create",
        json!({"name": "mine", "from_vm": "work"}),
    );
    assert_eq!(avmd.calls[0].1, json!({"name": "mine", "from_vm": "work"}));

    // Everything comes from the VM.
    let mut avmd = Scripted::default();
    for (key, value) in [
        ("from", json!("deb")),
        ("setup", json!("a.sh")),
        ("image", json!("d.qcow2")),
        ("vcpus", json!(2)),
        ("offline", json!(true)),
        ("build_timeout_secs", json!(600)),
    ] {
        let mut args = json!({"name": "x", "from_vm": "work"});
        args[key] = value;
        let e = run(&mut avmd, Some(project()), "template_create", args).unwrap_err();
        let m = &e.message;
        assert!(m.contains(key) && m.contains("from_vm"), "{key}: {m}");
    }
    assert!(avmd.calls.is_empty());
}

#[test]
fn template_create_takes_a_login() {
    let mut iso_view = template("ready");
    iso_view["kind"] = json!("live_iso");
    iso_view["login_user"] = json!("user");
    let mut avmd = Scripted::default().answer("template.create", &[iso_view]);
    let out = ok(
        &mut avmd,
        "template_create",
        json!({"name": "live", "iso": "iso/live.iso", "guest_os": "linux",
               "login_user": "user", "login_password": "pw-7f3a"}),
    );
    assert_eq!(avmd.calls[0].1["login_user"], "user");
    assert_eq!(avmd.calls[0].1["login_password"], "pw-7f3a");
    assert_eq!(out.structured["login_user"], "user");
    let shown = format!("{} {}", out.structured, out.summary);
    assert!(!shown.contains("login_password"), "{shown}");
    assert!(!shown.contains("pw-7f3a"), "{shown}");
    // Both or neither, with a Linux ISO; nothing reaches `avmd` otherwise.
    let mut avmd = Scripted::default();
    for args in [
        json!({"name": "l", "iso": "l.iso", "guest_os": "linux", "login_user": "user"}),
        json!({"name": "l", "iso": "l.iso", "guest_os": "linux", "login_password": "x"}),
        json!({"name": "d", "image": "d.qcow2", "login_user": "u", "login_password": "x"}),
    ] {
        let e = run(&mut avmd, Some(project()), "template_create", args).unwrap_err();
        assert!(e.message.contains("login"), "{}", e.message);
    }
    assert!(avmd.calls.is_empty());
}

fn b64(s: &str) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in s.as_bytes().chunks(3) {
        let n = c
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &b)| n | (b as u32) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= c.len() {
                A[(n >> (18 - 6 * i) & 63) as usize] as char
            } else {
                '='
            });
        }
    }
    out
}

fn exec_result(outcome: &str, code: Option<i32>) -> Value {
    let mut r = json!({
        "exec_id": "e1", "vm_id": "v1", "outcome": outcome, "seconds": 1.5,
        "stdout": {"bytes": 0, "truncated": false}, "stderr": {"bytes": 0, "truncated": false}
    });
    if let Some(c) = code {
        r["exit_code"] = json!(c);
    }
    r
}

#[test]
fn guest_exec_streams_cuts_output_and_reports_progress() {
    let big = "x".repeat(70_000);
    let mut avmd = Scripted::default()
        .answer("guest.exec", &[exec_result("exited", Some(3))])
        .notify(
            "guest.exec",
            vec![
                ("guest.exec_started", json!({"exec_id": "e1"})),
                ("guest.output", json!({"exec_id": "e1", "stream": "stdout", "base64": b64("hello\n")})),
                ("guest.output", json!({"exec_id": "e1", "stream": "stderr", "base64": b64(&big)})),
                ("guest.exec_progress", json!({"exec_id": "e1", "seconds": 5, "stdout_bytes": 6, "stderr_bytes": 70000})),
            ],
        );
    let mut session = TestSession::default();
    let out = run_in(
        &mut avmd,
        Some(project()),
        "guest_exec",
        json!({"vm": "web", "program": "make", "args": ["test"], "cwd": "src", "env": {"A": "1"}}),
        &mut session,
    )
    .unwrap();
    let (method, params) = &avmd.calls[0];
    assert_eq!(method, "guest.exec");
    assert_eq!(
        params,
        &json!({"vm": "web", "program": "make", "args": ["test"], "cwd": "src",
                "env": {"A": "1"}, "timeout_secs": 300, "stream": true})
    );
    let s = &out.structured;
    assert_eq!(s["exit_code"], 3);
    assert_eq!(
        s["stdout"],
        json!({"text": "hello\n", "bytes": 6, "cut_bytes": 0})
    );
    assert_eq!(s["stderr"]["bytes"], 70_000);
    assert_eq!(s["stderr"]["cut_bytes"], 70_000 - 65_536);
    assert!(out.summary.starts_with("exit code 3 after 1.5 s"));
    let progress: Vec<&str> = session
        .sent
        .iter()
        .map(|m| {
            assert_eq!(m["method"], "notifications/progress");
            assert_eq!(m["params"]["progressToken"], "tok");
            m["params"]["message"].as_str().unwrap()
        })
        .collect();
    assert_eq!(
        progress,
        ["command started", "running for 5 s, 70006 bytes of output"]
    );
}

#[test]
fn a_cancelled_guest_exec_cancels_the_command_once() {
    let mut avmd = Scripted::default()
        .answer("guest.exec", &[exec_result("cancelled", None)])
        .notify(
            "guest.exec",
            vec![
                ("guest.exec_started", json!({"exec_id": "e1"})),
                (
                    "guest.exec_progress",
                    json!({"exec_id": "e1", "seconds": 5, "stdout_bytes": 0, "stderr_bytes": 0}),
                ),
                (
                    "guest.exec_progress",
                    json!({"exec_id": "e1", "seconds": 10, "stdout_bytes": 0, "stderr_bytes": 0}),
                ),
            ],
        );
    let mut session = TestSession {
        cancel_at: Some(2),
        ..TestSession::default()
    };
    let out = run_in(
        &mut avmd,
        Some(project()),
        "guest_exec",
        json!({"vm": "web", "program": "sleep", "args": ["100"], "timeout_secs": 600, "max_output_bytes": 1024}),
        &mut session,
    )
    .unwrap();
    assert_eq!(avmd.methods(), ["guest.exec", "side guest.cancel"]);
    assert_eq!(avmd.calls[1].1, json!({"exec_id": "e1"}));
    assert_eq!(avmd.calls[0].1["timeout_secs"], 600);
    assert_eq!(out.structured["outcome"], "cancelled");
    assert!(out.structured.get("exit_code").is_none());
    assert!(out.summary.starts_with("cancelled"));
}

#[test]
fn transfers_take_host_paths_from_the_project_and_report_progress() {
    let result = json!({"vm_id": "v1", "kind": "directory", "files": 3, "directories": 1,
        "bytes": 2048, "skipped": 1, "skipped_paths": ["link"], "excluded": 2, "seconds": 0.4});
    let mut avmd = Scripted::default()
        .answer("guest.upload", std::slice::from_ref(&result))
        .answer("guest.download", &[result])
        .notify(
            "guest.upload",
            vec![(
                "guest.transfer_progress",
                json!({"bytes": 1024, "files": 1, "seconds": 5}),
            )],
        );
    let mut session = TestSession::default();
    let out = run_in(
        &mut avmd,
        Some(project()),
        "guest_upload",
        json!({"vm": "web", "source": "src", "dest": "work", "exclude": ["target/**"]}),
        &mut session,
    )
    .unwrap();
    assert_eq!(
        avmd.calls[0].1,
        json!({"vm": "web", "source": project().join("src").to_str().unwrap(),
               "dest": "work", "exclude": ["target/**"], "timeout_secs": 300})
    );
    assert_eq!(out.structured["skipped_paths"], json!(["link"]));
    assert_eq!(
        session.sent[0]["params"]["message"],
        "uploaded 1024 bytes in 1 files after 5 s"
    );
    ok(
        &mut avmd,
        "guest_download",
        json!({"vm": "web", "source": "out", "dest": "results", "force": true, "timeout_secs": 60}),
    );
    assert_eq!(
        avmd.calls[1].1,
        json!({"vm": "web", "source": "out", "dest": project().join("results").to_str().unwrap(),
               "force": true, "timeout_secs": 60})
    );
    assert!(
        run(
            &mut avmd,
            None,
            "guest_upload",
            json!({"vm": "web", "source": "src", "dest": "x"})
        )
        .is_err()
    );
}

fn run_view(state: &str, steps: &[(&str, &str)]) -> Value {
    let steps: Vec<Value> = steps
        .iter()
        .enumerate()
        .map(|(i, (name, result))| {
            json!({"idx": i, "phase": "test", "name": name,
            "result": result, "exit_code": 0, "seconds": 1.0})
        })
        .collect();
    json!({
        "id": "abcdef0123456789", "suite_name": "wordcount", "spec_hash": "h", "mode": "disposable",
        "preserve": false, "state": state, "client": "mcp", "created_ms": 1, "dir": "/runs/abcdef",
        "targets": [{"idx": 0, "name": "deb", "template": "deb", "state": state,
                     "vm_preserved": false, "steps": steps}]
    })
}

#[test]
fn test_run_returns_at_once_or_waits_with_progress() {
    let mut avmd = Scripted::default().answer("test.run", &[run_view("queued", &[])]);
    let out = ok(
        &mut avmd,
        "test_run",
        json!({"file": "suite.yaml", "preserve": true}),
    );
    assert_eq!(
        avmd.calls[0].1,
        json!({"file": project().join("suite.yaml").to_str().unwrap(), "preserve": true})
    );
    assert_eq!(out.structured["ended"], false);
    assert!(out.summary.contains("call test_wait"));

    let mut avmd = Scripted::default()
        .answer("test.run", &[run_view("queued", &[])])
        .answer(
            "test.show",
            &[
                run_view("running", &[("build", "pass")]),
                run_view("passed", &[("build", "pass"), ("count", "pass")]),
            ],
        );
    let mut session = TestSession::default();
    let out = run_in(
        &mut avmd,
        Some(project()),
        "test_run",
        json!({"file": "suite.yaml", "vm": "web", "wait_secs": 60}),
        &mut session,
    )
    .unwrap();
    assert_eq!(avmd.calls[0].1["vm"], "web");
    assert_eq!(avmd.methods(), ["test.run", "test.show", "test.show"]);
    assert_eq!(out.structured["state"], "passed");
    assert_eq!(out.structured["ended"], true);
    let progress: Vec<&str> = session
        .sent
        .iter()
        .map(|m| m["params"]["message"].as_str().unwrap())
        .collect();
    assert_eq!(
        progress,
        [
            "run abcdef01 queued",
            "run running",
            "deb: running",
            "deb: test build pass",
            "run passed",
            "deb: passed",
            "deb: test count pass"
        ]
    );
}

#[test]
fn a_cancelled_test_wait_cancels_the_run() {
    let mut avmd = Scripted::default()
        .answer("test.show", &[run_view("running", &[])])
        .answer("test.cancel", &[run_view("cancelled", &[])]);
    let mut session = TestSession {
        cancel_at: Some(2),
        ..TestSession::default()
    };
    let out = run_in(
        &mut avmd,
        Some(project()),
        "test_wait",
        json!({"run": "abcdef01", "wait_secs": 30}),
        &mut session,
    )
    .unwrap();
    assert_eq!(avmd.methods(), ["test.show", "test.show", "test.cancel"]);
    assert_eq!(out.structured["state"], "cancelled");
}

#[test]
fn test_wait_returns_a_running_run_at_its_time_limit() {
    let mut avmd = Scripted::default().answer("test.show", &[run_view("running", &[])]);
    let started = std::time::Instant::now();
    let out = ok(
        &mut avmd,
        "test_wait",
        json!({"run": "abcdef01", "wait_secs": 1}),
    );
    assert!(started.elapsed() < Duration::from_secs(3));
    assert_eq!(out.structured["state"], "running");
    assert_eq!(out.structured["ended"], false);
}

#[test]
fn test_show_adds_the_logs_of_failed_steps() {
    let dir = std::env::temp_dir().join(format!("avm-mcp-logs-{}", std::process::id()));
    let logs = dir.join("logs").join("0-deb");
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::write(logs.join("01-count.stdout"), "one\ntwo\nthree\n").unwrap();
    let report = dir.join("report.json");
    std::fs::write(
        &report,
        json!({"targets": [{"steps": [
            {"stdout_log": "logs/0-deb/00-build.stdout"},
            {"stdout_log": "logs/0-deb/01-count.stdout", "stderr_log": "logs/0-deb/01-count.stderr"}
        ]}]})
        .to_string(),
    )
    .unwrap();
    let mut view = run_view("failed", &[("build", "pass"), ("count", "fail")]);
    view["dir"] = json!(dir.to_str().unwrap());
    view["report"] = json!(report.to_str().unwrap());
    let mut avmd = Scripted::default().answer("test.show", &[view]);
    let out = ok(
        &mut avmd,
        "test_show",
        json!({"run": "abcdef01", "log_lines": 2}),
    );
    let steps = &out.structured["targets"][0]["steps"];
    assert!(steps[0].get("logs").is_none(), "passed steps carry no logs");
    assert_eq!(steps[1]["logs"], json!({"stdout": "two\nthree"}));
    assert!(out.summary.contains("test count: fail"));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A run's folder with a report: a step that passed, one with two pictures,
/// and what came back from the guest.
fn run_with_pictures(tag: &str) -> (std::path::PathBuf, Value) {
    let dir = std::env::temp_dir().join(format!("avm-mcp-{tag}-{}", std::process::id()));
    let (logs, artifacts) = (dir.join("logs").join("0-w"), dir.join("artifacts/0-w"));
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::create_dir_all(&artifacts).unwrap();
    std::fs::write(logs.join("00-build.stdout"), "one\ntwo\nthree\n").unwrap();
    std::fs::write(artifacts.join("0-todo.txt"), "[ ] x").unwrap();
    let report = dir.join("report.json");
    let text = json!({"targets": [{
        "steps": [{"stdout_log": "logs/0-w/00-build.stdout"}, {}],
        "pictures": ["artifacts/0-w/screenshot-empty.png", "artifacts/0-w/screenshot-full.png"],
        "artifacts": ["artifacts/0-w/0-todo.txt"],
    }]});
    std::fs::write(&report, text.to_string()).unwrap();
    let mut view = run_view("passed", &[("build", "pass"), ("count", "pass")]);
    view["dir"] = json!(dir.to_str().unwrap());
    view["report"] = json!(report.to_str().unwrap());
    (dir, view)
}

#[test]
fn test_show_names_the_pictures_and_shows_one() {
    let (dir, view) = run_with_pictures("pic");
    let target = |out: &Output| out.structured["targets"][0].clone();
    let mut avmd = Scripted::default().answer("test.show", std::slice::from_ref(&view));
    let out = ok(&mut avmd, "test_show", json!({"run": "abcdef01"}));
    let empty = "artifacts/0-w/screenshot-empty.png";
    assert_eq!(
        target(&out)["pictures"],
        json!([empty, "artifacts/0-w/screenshot-full.png"])
    );
    assert_eq!(
        target(&out)["artifacts"],
        json!(["artifacts/0-w/0-todo.txt"])
    );
    assert_eq!(out.image, None);

    // `avmd` reads it, and says what is wrong with a name.
    let picture = json!({"width": 1, "height": 1, "png_base64": "iVBORw0KGgo="});
    let mut avmd = Scripted::default()
        .answer("test.show", std::slice::from_ref(&view))
        .answer("test.picture", &[picture]);
    let args = json!({"run": "abcdef01", "picture": empty});
    let out = ok(&mut avmd, "test_show", args.clone());
    let (method, sent) = avmd.calls.last().unwrap();
    assert_eq!((&**method, sent), ("test.picture", &args));
    assert_eq!(out.image.as_deref(), Some("iVBORw0KGgo="));
    assert!(out.summary.contains(empty), "{}", out.summary);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn test_show_shows_the_output_of_a_step_that_passed() {
    let (dir, view) = run_with_pictures("out");
    let show = |args: Value| {
        let mut avmd = Scripted::default().answer("test.show", std::slice::from_ref(&view));
        run_in(
            &mut avmd,
            Some(project()),
            "test_show",
            args,
            &mut TestSession::default(),
        )
    };
    let step = |out: &Output, n: usize| out.structured["targets"][0]["steps"][n].clone();
    let out = show(json!({"run": "abcdef01", "step": "build"})).unwrap();
    assert_eq!(step(&out, 0)["logs"], json!({"stdout": "one\ntwo\nthree"}));
    assert!(step(&out, 1).get("logs").is_none());
    let out = show(json!({"run": "abcdef01", "step": "build", "log_lines": 1})).unwrap();
    assert_eq!(step(&out, 0)["logs"], json!({"stdout": "three"}));
    // One that wrote nothing is not an error, one that is not there is.
    show(json!({"run": "abcdef01", "step": "count"})).unwrap();
    let refused = show(json!({"run": "abcdef01", "step": "biuld"})).unwrap_err();
    assert!(refused.message.contains("\"biuld\""), "{}", refused.message);
    assert!(
        refused.message.contains("\"build\", \"count\""),
        "{}",
        refused.message
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `avmd` stores the end of a run first and writes its report then.
#[test]
fn a_run_that_has_just_ended_gets_its_report_a_moment_later() {
    let (dir, with) = run_with_pictures("late");
    let mut without = with.clone();
    without.as_object_mut().unwrap().remove("report");
    let answers = [run_view("running", &[]), without.clone(), without, with];
    for tool in ["test_wait", "test_show"] {
        let from = usize::from(tool == "test_show");
        let mut avmd = Scripted::default().answer("test.show", &answers[from..]);
        let out = ok(&mut avmd, tool, json!({"run": "abcdef01"}));
        let target = &out.structured["targets"][0];
        assert_eq!(
            target["artifacts"],
            json!(["artifacts/0-w/0-todo.txt"]),
            "{tool}"
        );
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_run_without_a_report_yet_has_no_pictures_to_show() {
    let view = run_view("running", &[("build", "running")]);
    let mut avmd = Scripted::default().answer("test.show", &[view]);
    let refused = run_in(
        &mut avmd,
        Some(project()),
        "test_show",
        json!({"run": "abcdef01", "picture": "x.png"}),
        &mut TestSession::default(),
    )
    .unwrap_err();
    assert!(
        refused.message.contains("once the run has ended"),
        "{}",
        refused.message
    );
}

#[test]
fn a_run_with_helpers_names_the_vm_of_each_step() {
    let mut view = run_view("failed", &[("serve", "pass"), ("ask", "fail")]);
    let target = &mut view["targets"][0];
    target["helpers"] = json!([{"name": "server", "template": "win11", "template_id": "t",
        "vm_name": "run-1-server"}]);
    target["steps"][1]["on"] = json!("server");
    let mut avmd = Scripted::default().answer("test.show", &[view]);
    let out = ok(&mut avmd, "test_show", json!({"run": "abcdef01"}));
    let target = &out.structured["targets"][0];
    assert_eq!(
        target["helpers"],
        json!([{"name": "server", "template": "win11", "vm_name": "run-1-server"}])
    );
    assert!(target["steps"][0].get("on").is_none());
    assert_eq!(target["steps"][1]["on"], "server");
    assert!(
        out.summary.contains("test ask (on server): fail"),
        "{}",
        out.summary
    );

    let check = json!({"valid": true, "name": "pair", "targets": [], "issues": [],
        "helpers": [{"name": "server", "template": "win11", "template_id": "t", "family": "windows"}]});
    let mut avmd = Scripted::default().answer("test.validate", &[check]);
    let out = ok(&mut avmd, "test_validate", json!({"file": "suite.yaml"}));
    assert_eq!(
        out.structured["helpers"],
        json!([{"name": "server", "template": "win11", "family": "windows"}])
    );
}

#[test]
fn test_validate_passes_the_notes_on() {
    let check = json!({"valid": true, "name": "s", "targets": [], "issues": [],
        "notes": [{"path": "artifacts[0].path", "message": "starts in the home folder"}]});
    let mut avmd = Scripted::default().answer("test.validate", std::slice::from_ref(&check));
    let out = ok(&mut avmd, "test_validate", json!({"file": "suite.yaml"}));
    assert_eq!(out.structured["valid"], true);
    assert_eq!(out.structured["notes"], check["notes"]);
    let line = "\n- note: artifacts[0].path: starts in the home folder";
    assert!(out.summary.contains(line), "{}", out.summary);
}

#[test]
fn project_detect_returns_the_detection() {
    let detection = json!({
        "dir": "/work/app", "kinds": ["rust"],
        "suggestion": {"schema": 1, "name": "app", "targets": [], "steps": [{"script": "cargo test"}]},
        "notes": ["Windows: the template needs Rust (cargo) installed; A-VM templates do not include it."]
    });
    let mut avmd = Scripted::default().answer("project.detect", &[detection.clone(), detection]);
    let out = ok(&mut avmd, "project_detect", json!({}));
    assert_eq!(out.structured["kinds"], json!(["rust"]));
    assert!(out.summary.contains("rust") && out.summary.contains("needs Rust"));
    assert_eq!(avmd.calls[0].1, json!({"dir": project().to_str().unwrap()}));
    ok(&mut avmd, "project_detect", json!({"dir": "sub"}));
    assert_eq!(
        avmd.calls[1].1,
        json!({"dir": project().join("sub").to_str().unwrap()})
    );
}

#[test]
fn test_starter_gives_the_suite_text() {
    let answer = json!({"template": "live", "yaml": "schema: 2\nname: live\n"});
    let mut avmd = Scripted::default().answer("test.starter", std::slice::from_ref(&answer));
    let out = ok(&mut avmd, "test_starter", json!({"template": "live"}));
    assert_eq!(out.structured, answer);
    assert!(out.summary.contains("name: live"));
    assert_eq!(avmd.calls[0].1, json!({"template": "live"}));
}

#[test]
fn test_validate_runs_cancel_delete_and_schema_call_avmd_as_documented() {
    let mut avmd = Scripted::default()
        .answer(
            "test.validate",
            &[json!({"valid": false, "targets": [], "issues": [{"path": "targets[0].template", "message": "no template \"x\""}]})],
        )
        .answer("test.runs", &[json!([run_view("passed", &[])])])
        .answer("test.cancel", &[run_view("running", &[])])
        .answer("test.show", &[run_view("cancelled", &[])])
        .answer("test.delete_run", &[json!({"id": "abcdef0123456789", "suite_name": "wordcount"})])
        .answer("test.schema", &[json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "type": "object"})]);
    let out = ok(&mut avmd, "test_validate", json!({"file": "suite.yaml"}));
    assert_eq!(out.structured["valid"], false);
    assert!(out.summary.contains("targets[0].template: no template"));
    let out = ok(&mut avmd, "test_runs", json!({"limit": 5}));
    assert_eq!(out.structured["runs"][0]["targets"], json!(["deb: passed"]));
    // test_cancel returns once the run has ended.
    let out = ok(&mut avmd, "test_cancel", json!({"run": "abcdef01"}));
    assert_eq!(out.structured["state"], "cancelled");
    ok(&mut avmd, "test_delete_run", json!({"run": "abcdef01"}));
    let out = ok(&mut avmd, "test_schema", json!({}));
    assert_eq!(out.structured["type"], "object");
    // It is long, and the agent gets the value anyway.
    assert!(!out.summary.contains("$schema"));
    assert_eq!(
        avmd.methods(),
        [
            "test.validate",
            "test.runs",
            "test.cancel",
            "test.show",
            "test.delete_run",
            "test.schema"
        ]
    );
    assert_eq!(avmd.calls[1].1, json!({"limit": 5}));
    assert_eq!(avmd.calls[2].1, json!({"run": "abcdef01"}));
}

/// `detail` with snapshots, newest first.
fn with_snapshots(names: &[&str]) -> Value {
    let mut d = detail("stopped");
    d["snapshots"] = names
        .iter()
        .map(|n| json!({"id": "s1", "name": n, "state": "ready", "created_ms": 1, "disk_size_bytes": 5}))
        .collect();
    d
}

#[test]
fn snapshot_tools_call_avmd_as_documented() {
    let mut avmd = Scripted::default()
        .answer("snapshot.create", &[with_snapshots(&["one"])])
        .answer(
            "snapshot.list",
            &[with_snapshots(&["one"])["snapshots"].clone()],
        )
        .answer(
            "snapshot.restore",
            &[with_snapshots(&["before-going-back-x", "one"])],
        )
        .answer("snapshot.delete", &[with_snapshots(&[])]);
    let taken = ok(
        &mut avmd,
        "vm_snapshot_create",
        json!({"vm": "web", "name": "one"}),
    );
    assert_eq!(taken.structured["snapshots"][0]["name"], "one");
    let list = ok(&mut avmd, "vm_snapshots", json!({"vm": "web"}));
    assert!(list.summary.contains("one: ready"), "{}", list.summary);
    let back = ok(
        &mut avmd,
        "vm_snapshot_restore",
        json!({"vm": "web", "snapshot": "one", "snapshot_first": true}),
    );
    assert!(
        back.summary.contains("saved as \"before-going-back-x\""),
        "{}",
        back.summary
    );
    ok(
        &mut avmd,
        "vm_snapshot_restore",
        json!({"vm": "web", "snapshot": "one"}),
    );
    ok(
        &mut avmd,
        "vm_snapshot_delete",
        json!({"vm": "web", "snapshot": "one"}),
    );
    let params: Vec<&Value> = avmd.calls.iter().map(|(_, p)| p).collect();
    assert_eq!(
        params,
        [
            &json!({"vm": "web", "name": "one"}),
            &json!({"vm": "web"}),
            &json!({"vm": "web", "snapshot": "one", "snapshot_first": true}),
            &json!({"vm": "web", "snapshot": "one", "snapshot_first": false}),
            &json!({"vm": "web", "snapshot": "one"}),
        ]
    );
}

#[test]
fn vm_clone_reports_progress_and_ends_when_the_agent_cancels() {
    let notes = || {
        vec![
            ("vm.clone_progress", json!({"percent": 2.0})),
            ("vm.clone_progress", json!({"percent": 60.0})),
        ]
    };
    let mut avmd = Scripted::default()
        .answer("vm.clone", &[detail("stopped")])
        .notify("vm.clone", notes());
    let copy = ok(&mut avmd, "vm_clone", json!({"vm": "src", "name": "web"}));
    assert!(
        copy.summary.contains("copied VM \"src\""),
        "{}",
        copy.summary
    );
    assert_eq!(avmd.calls[0].1, json!({"vm": "src", "name": "web"}));

    let mut avmd = Scripted::default().notify("vm.clone", notes());
    let mut session = TestSession {
        cancel_at: Some(2),
        ..Default::default()
    };
    let e = run_in(
        &mut avmd,
        None,
        "vm_clone",
        json!({"vm": "src", "name": "web"}),
        &mut session,
    )
    .unwrap_err();
    assert!(e.message.contains("vm_list shows it"), "{}", e.message);
    assert_eq!(avmd.methods(), ["stopped vm.clone"]);
}

#[test]
fn vm_export_writes_into_the_project_and_can_be_cancelled() {
    let notes = || vec![("vm.export_progress", json!({"percent": 60.0}))];
    let done = json!({
        "vm": "web", "path": "/p/web.vhdx", "format": "vhdx", "file_bytes": 3 << 20,
        "size_bytes": 1 << 30, "guest_os": "linux", "firmware": "bios",
        "disk_bus": "virtio", "vcpus": 2, "memory_mib": 2048,
    });
    let mut avmd = Scripted::default()
        .answer("vm.export", &[done])
        .notify("vm.export", notes());
    let absolute = if cfg!(windows) {
        "C:\\p\\web.img"
    } else {
        "/p/web.img"
    };
    let args = json!({"vm": "web", "file": absolute, "format": "vhdx"});
    let out = ok(&mut avmd, "vm_export", args.clone());
    assert!(out.summary.contains("vhdx, 3 MiB"), "{}", out.summary);
    assert_eq!(
        avmd.calls[0].1,
        json!({"vm": "web", "path": absolute, "format": "vhdx"})
    );

    let mut avmd = Scripted::default().notify("vm.export", notes());
    let mut session = TestSession {
        cancel_at: Some(1),
        ..Default::default()
    };
    let e = run_in(&mut avmd, None, "vm_export", args, &mut session).unwrap_err();
    assert!(e.message.contains("export was cancelled"), "{}", e.message);
    assert_eq!(avmd.methods(), ["stopped vm.export"]);
}

#[test]
fn test_history_names_the_flaky_steps() {
    let step = |name: &str, results: Value| json!({"target": "deb", "phase": "test", "name": name, "results": results});
    let mut history = json!({
        "suite_name": "s",
        "runs": [{"id": "a", "state": "failed", "created_ms": 2}, {"id": "b", "state": "passed", "created_ms": 1}],
        "steps": [step("build", json!(["pass", null])), step("test", json!(["fail", "pass"]))],
    });
    let mut avmd = Scripted::default().answer("test.history", &[history.clone()]);
    let out = ok(&mut avmd, "test_history", json!({"run": "a"}));
    assert_eq!(avmd.calls[0].1, json!({"run": "a", "limit": 20}));
    assert!(
        out.summary.contains("no step is known to be flaky"),
        "{}",
        out.summary
    );
    history["steps"][1]["flaky"] = json!({"passed": 3, "not_passed": 1});
    let mut avmd = Scripted::default().answer("test.history", &[history]);
    let out = ok(&mut avmd, "test_history", json!({"run": "a", "limit": 5}));
    assert!(
        out.summary
            .contains("deb: test is flaky: passed 3 of 4 runs"),
        "{}",
        out.summary
    );
}
