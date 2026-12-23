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
        t if t.starts_with("vm_") && t != "vm_list" => json!({"vm": "web"}),
        "guest_exec" => json!({"vm": "web", "program": "true"}),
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
