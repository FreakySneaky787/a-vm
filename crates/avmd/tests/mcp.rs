// SPDX-License-Identifier: Apache-2.0

//! The MCP server (`avm-mcp`'s library, in-process) against the real
//! `avmd` binary: refused until the user enables MCP, then served, and
//! refused again from the next request once disabled (Phase 4 slice 1);
//! an agent's host paths and the user-only operations (slice 2); the
//! read, template and VM tools (slice 3); the guest and test tools with
//! progress and cancellation (slice 4).

mod common;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use avm_domain::ClientKind;
use avm_ipc::protocol::codes;
use avm_ipc::{AgentInfo, Client, ClientError, ClientIdentity};
use avm_mcp::{AvmdLink, Server, Session};
use common::{Beside, TestAvmd, boot_iso};
use serde_json::{Value, json};

fn call_doctor(server: &mut Server<AvmdLink>, id: u64) -> Value {
    let request = json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
        "params": {"name": "host_doctor", "arguments": {}}});
    server.handle(&request.to_string()).unwrap()["result"].clone()
}

#[test]
fn host_doctor_answers_through_mcp_once_enabled() {
    let avmd = TestAvmd::start("mcp", None);
    let project = avmd.dir.root().to_str().map(str::to_owned);
    let mut server = Server::new(AvmdLink::new(avmd.dir.clone(), None, project));
    let init = json!({"jsonrpc": "2.0", "id": 0, "method": "initialize",
        "params": {"protocolVersion": "2025-11-25", "capabilities": {},
                   "clientInfo": {"name": "e2e-agent", "version": "1"}}});
    let r = server.handle(&init.to_string()).unwrap();
    assert_eq!(r["result"]["serverInfo"]["name"], "a-vm");

    let refused = call_doctor(&mut server, 1);
    assert_eq!(refused["isError"], true, "{refused}");
    let text = refused["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("avm mcp enable"), "{text}");

    let mut cli = avmd.client(ClientKind::Cli);
    cli.call("mcp.enable", Value::Null).unwrap();
    let report = call_doctor(&mut server, 2);
    assert_eq!(report["isError"], false, "{report}");
    let checks = report["structuredContent"]["checks"].as_array().unwrap();
    assert!(checks.iter().any(|c| c["name"] == "openssh"), "{checks:?}");
    let summary = report["content"][0]["text"].as_str().unwrap();
    assert!(summary.starts_with("A-VM host check:"), "{summary}");

    cli.call("mcp.disable", Value::Null).unwrap();
    let again = call_doctor(&mut server, 3);
    assert_eq!(again["isError"], true, "{again}");

    // Enablement is the user's: the audit log has both changes, by the CLI.
    let audit = cli.call("audit.list", json!({"limit": 10})).unwrap();
    let mcp_ops: Vec<_> = audit
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["action"].as_str().unwrap().starts_with("mcp."))
        .map(|e| (e["action"].as_str().unwrap(), e["client"].as_str().unwrap()))
        .collect();
    assert_eq!(mcp_ops, [("mcp.disable", "cli"), ("mcp.enable", "cli")]);
}

#[test]
fn the_audit_log_is_filtered_and_paged_through_avmd() {
    let avmd = TestAvmd::start("aud", None);
    let mut cli = avmd.client(ClientKind::Cli);
    let mut desktop = avmd.client(ClientKind::Desktop);
    cli.call("mcp.enable", Value::Null).unwrap();
    desktop.call("mcp.disable", Value::Null).unwrap();
    cli.call(
        "settings.set",
        json!({"key": "max_concurrent_runs", "value": 3}),
    )
    .unwrap();
    let actions = |page: Value| -> Vec<String> {
        page.as_array()
            .unwrap()
            .iter()
            .map(|e| {
                format!(
                    "{} {}",
                    e["client"].as_str().unwrap(),
                    e["action"].as_str().unwrap()
                )
            })
            .collect()
    };

    let all = cli.call("audit.list", json!({"limit": 2})).unwrap();
    assert_eq!(
        actions(all.clone()),
        ["cli settings.set", "desktop mcp.disable"]
    );
    let before = all[1]["seq"].as_i64().unwrap();
    let next = cli
        .call("audit.list", json!({"limit": 2, "before": before}))
        .unwrap();
    assert_eq!(actions(next), ["cli mcp.enable"]);

    let family = cli.call("audit.list", json!({"action": "mcp"})).unwrap();
    assert_eq!(actions(family), ["desktop mcp.disable", "cli mcp.enable"]);
    let by_desktop = cli
        .call("audit.list", json!({"client": "desktop"}))
        .unwrap();
    assert_eq!(actions(by_desktop), ["desktop mcp.disable"]);
    let none = cli.call("audit.list", json!({"agent": "codex"})).unwrap();
    assert_eq!(none, json!([]));

    let empty = cli.call("audit.list", json!({"action": " "})).unwrap_err();
    assert!(
        matches!(empty, ClientError::Rpc(ref e) if e.code == codes::INVALID_PARAMS),
        "{empty:?}"
    );
    let unknown = cli
        .call("audit.list", json!({"client": "robot"}))
        .unwrap_err();
    assert!(
        matches!(unknown, ClientError::Rpc(ref e) if e.code == codes::INVALID_PARAMS),
        "{unknown:?}"
    );
}

fn not_allowed(r: Result<Value, ClientError>) -> String {
    match r {
        Err(ClientError::Rpc(e)) if e.code == codes::NOT_ALLOWED => e.message,
        other => panic!("expected NOT_ALLOWED, got {other:?}"),
    }
}

#[test]
fn agents_stay_within_their_paths_and_leave_host_policy_alone() {
    let avmd = TestAvmd::start("mpa", None);
    let project = Beside::new(&avmd, "-proj");
    let other = Beside::new(&avmd, "-other");
    let mut iso = boot_iso();
    std::fs::write(project.0.join("a.iso"), &iso).unwrap();
    iso[0] = 1; // different content, still an ISO
    std::fs::write(other.0.join("b.iso"), &iso).unwrap();

    let mut cli = avmd.client(ClientKind::Cli);
    cli.call("mcp.enable", Value::Null).unwrap();
    let mut agent = Client::connect(
        &avmd.dir,
        ClientIdentity {
            kind: ClientKind::Mcp,
            project_dir: project.0.to_str().map(str::to_owned),
            agent: Some(AgentInfo::sanitized("e2e-agent", "1.0")),
        },
    )
    .unwrap();

    let status = agent.call("mcp.status", Value::Null).unwrap();
    let real_project = std::fs::canonicalize(&project.0).unwrap();
    assert_eq!(status["project_dir"], json!(real_project.to_str().unwrap()));
    assert_eq!(status["allowed_dirs"], json!([]));

    agent
        .call("media.add", json!({"path": project.0.join("a.iso")}))
        .unwrap();
    let outside = json!({"path": other.0.join("b.iso")});
    let m = not_allowed(agent.call("media.add", outside.clone()));
    assert!(m.contains("outside the agent's paths"), "{m}");
    let sneaky = project
        .0
        .join("..")
        .join(other.0.file_name().unwrap())
        .join("b.iso");
    not_allowed(agent.call("media.add", json!({"path": sneaky})));
    let own = avmd.dir.root().join("data").join("avm.db");
    let m = not_allowed(agent.call("media.add", json!({"path": own})));
    assert!(m.contains("A-VM's own data"), "{m}");

    // Host policy is the user's.
    not_allowed(agent.call("mcp.allow", json!({"dir": other.0})));
    not_allowed(agent.call("runtime.select", json!({"runtime": "/usr/bin"})));
    not_allowed(agent.call("runtime.rollback", Value::Null));
    not_allowed(agent.call(
        "settings.set",
        json!({"key": "max_concurrent_runs", "value": 1}),
    ));
    not_allowed(agent.call("settings.reset", json!({"key": "max_concurrent_runs"})));
    // Reading is fine.
    agent.call("settings.list", Value::Null).unwrap();

    // The user widens the agent's paths.
    let status = cli.call("mcp.allow", json!({"dir": other.0})).unwrap();
    assert_eq!(status["allowed_dirs"].as_array().unwrap().len(), 1);
    agent.call("media.add", outside).unwrap();
    cli.call("mcp.disallow", json!({"dir": other.0})).unwrap();

    // The audit log names the agent behind the MCP client.
    let audit = cli.call("audit.list", json!({"limit": 50})).unwrap();
    let agent_events: Vec<_> = audit
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["client"] == "mcp")
        .collect();
    assert!(agent_events.len() >= 9, "{agent_events:?}");
    assert!(
        agent_events
            .iter()
            .all(|e| e["client_detail"] == "e2e-agent 1.0"),
        "{agent_events:?}"
    );
    assert!(
        audit
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["client"] == "cli")
            .all(|e| e.get("client_detail").is_none())
    );
}

/// Sends one MCP request and returns its result.
fn mcp(server: &mut Server<AvmdLink>, id: u64, method: &str, params: Value) -> Value {
    let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
    let response = server.handle(&request.to_string()).unwrap();
    assert!(response.get("error").is_none(), "{response}");
    response["result"].clone()
}

/// Calls a tool; returns its structured result, or its error text.
fn tool(server: &mut Server<AvmdLink>, name: &str, args: Value) -> Result<Value, String> {
    let r = mcp(
        server,
        1,
        "tools/call",
        json!({"name": name, "arguments": args}),
    );
    if r["isError"] == true {
        Err(r["content"][0]["text"].as_str().unwrap_or("").to_owned())
    } else {
        eprintln!("{name}: {}", r["content"][0]["text"].as_str().unwrap_or(""));
        Ok(r["structuredContent"].clone())
    }
}

/// An MCP session in `project`, opened the 2025-11-25 way.
fn session(avmd: &TestAvmd, project: &Beside) -> Server<AvmdLink> {
    let mut server = Server::new(AvmdLink::new(
        avmd.dir.clone(),
        None,
        project.0.to_str().map(str::to_owned),
    ));
    mcp(
        &mut server,
        0,
        "initialize",
        json!({"protocolVersion": "2025-11-25", "capabilities": {},
               "clientInfo": {"name": "e2e-agent", "version": "3"}}),
    );
    server
}

/// The read, template and VM tools against the real `avmd`, without QEMU:
/// what they refuse (Phase 4 slice 3).
#[test]
fn vm_and_template_tools_refuse_through_mcp() {
    let avmd = TestAvmd::start("mtr", None);
    let project = Beside::new(&avmd, "-proj");
    let other = Beside::new(&avmd, "-other");
    std::fs::write(other.0.join("x.qcow2"), b"not an image").unwrap();
    avmd.client(ClientKind::Cli)
        .call("mcp.enable", Value::Null)
        .unwrap();
    let mut server = session(&avmd, &project);

    let list = mcp(&mut server, 2, "tools/list", json!({}));
    let names: Vec<&str> = list["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    for name in ["template_create", "vm_create", "vm_wait_ready", "vm_delete"] {
        assert!(names.contains(&name), "{names:?}");
    }

    assert_eq!(
        tool(&mut server, "vm_list", json!({})).unwrap(),
        json!({"vms": []})
    );
    assert_eq!(
        tool(&mut server, "template_list", json!({})).unwrap(),
        json!({"templates": []})
    );
    let e = tool(&mut server, "vm_show", json!({"vm": "nope"})).unwrap_err();
    assert!(e.contains("nope"), "{e}");
    let e = tool(
        &mut server,
        "vm_create",
        json!({"name": "a", "template": "nope"}),
    )
    .unwrap_err();
    assert!(e.contains("nope"), "{e}");
    let outside = other.0.join("x.qcow2");
    let e = tool(
        &mut server,
        "template_create",
        json!({"name": "t", "image": outside.to_str().unwrap()}),
    )
    .unwrap_err();
    assert!(e.contains("outside the agent's paths"), "{e}");
    // Relative to the project directory, and checked there.
    let e = tool(
        &mut server,
        "template_create",
        json!({"name": "t", "image": "missing.qcow2"}),
    )
    .unwrap_err();
    assert!(!e.contains("outside"), "{e}");
    let e = tool(&mut server, "vm_logs", json!({"vm": "nope", "lines": 0})).unwrap_err();
    assert!(e.contains("invalid arguments"), "{e}");
    let settings = tool(&mut server, "host_settings", json!({})).unwrap();
    assert!(settings["settings"].as_array().unwrap().len() >= 5);

    // A VM that is off has no screen, and takes no input.
    let vm = json!({"name": "off", "display": "vga"});
    avmd.client(ClientKind::Cli).call("vm.create", vm).unwrap();
    let e = tool(&mut server, "vm_screen", json!({"vm": "off"})).unwrap_err();
    assert!(e.contains("\"off\" is stopped"), "{e}");
    let typing = |actions: Value| json!({"vm": "off", "actions": actions});
    let e = tool(
        &mut server,
        "vm_input",
        typing(json!([{"type": "hunter2"}, {"keys": ["Enter"]}])),
    )
    .unwrap_err();
    assert!(e.contains("actions[1]") && e.contains("\"ret\""), "{e}");
    let e = tool(
        &mut server,
        "vm_input",
        typing(json!([{"type": "hunter2"}])),
    )
    .unwrap_err();
    assert!(e.contains("\"off\" is stopped"), "{e}");
    // Nor a desktop.
    for (name, args) in [
        ("guest_login", json!({"vm": "off", "password": "hunter2"})),
        (
            "guest_open",
            json!({"vm": "off", "program": "a.exe", "args": ["hunter2"]}),
        ),
    ] {
        let e = tool(&mut server, name, args).unwrap_err();
        assert!(e.contains("\"off\"") && !e.contains("hunter2"), "{e}");
    }
    let audit = tool(&mut server, "audit_list", json!({"limit": 10})).unwrap();
    for action in ["vm.input", "guest.login", "guest.open"] {
        assert!(audit.to_string().contains(action), "{action} in {audit:#}");
    }
    assert!(!audit.to_string().contains("hunter2"), "{audit:#}");
}

fn wait_template(server: &mut Server<AvmdLink>, name: &str, wait: Duration) -> Value {
    let deadline = Instant::now() + wait;
    loop {
        let t = tool(server, "template_show", json!({"template": name})).unwrap();
        if t["state"] != "building" {
            return t;
        }
        assert!(Instant::now() < deadline, "the build took too long: {t:#}");
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// A Debian VM created, started, made ready, stopped and deleted, all
/// through MCP under real QEMU (Phase 4 slice 3). The template is built
/// offline from `AVM_TEST_IMAGE` with the pinned agent package from
/// `AVM_TEST_GUEST_TOOLS`; the user allows the image's directory first.
#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR, AVM_TEST_IMAGE and AVM_TEST_GUEST_TOOLS"]
fn a_debian_vm_is_managed_through_mcp() {
    let var = |name: &str| {
        PathBuf::from(std::env::var_os(name).unwrap_or_else(|| panic!("{name} must be set")))
    };
    let (qemu, image, tools) = (
        var("AVM_TEST_QEMU_DIR"),
        var("AVM_TEST_IMAGE"),
        var("AVM_TEST_GUEST_TOOLS"),
    );
    let avmd = TestAvmd::start_with_guest_tools("mvm", &qemu, &tools);
    let project = Beside::new(&avmd, "-proj");
    let mut cli = avmd.client(ClientKind::Cli);
    cli.call("mcp.enable", Value::Null).unwrap();
    let mut server = session(&avmd, &project);

    // The image lies outside the project until the user allows its directory.
    let args = json!({"name": "deb", "image": image.to_str().unwrap(), "offline": true});
    let e = tool(&mut server, "template_create", args.clone()).unwrap_err();
    assert!(e.contains("avm mcp allow"), "{e}");
    cli.call("mcp.allow", json!({"dir": image.parent().unwrap()}))
        .unwrap();
    let started = Instant::now();
    let t = tool(&mut server, "template_create", args).unwrap();
    assert_eq!(t["state"], "building");
    let t = wait_template(&mut server, "deb", Duration::from_secs(600));
    assert_eq!(t["state"], "ready", "{t:#}");
    assert_eq!(t["guest_agent"], "pinned");
    let built = started.elapsed().as_secs_f64();

    let v = tool(
        &mut server,
        "vm_create",
        json!({"name": "mv", "template": "deb", "display": "vga"}),
    )
    .unwrap();
    assert_eq!(v["display"], "vga");
    assert_eq!(
        (v["state"].as_str(), v["template"].as_str()),
        (Some("stopped"), Some("deb"))
    );
    let started = Instant::now();
    tool(&mut server, "vm_start", json!({"vm": "mv"})).unwrap();
    let ready = tool(
        &mut server,
        "vm_wait_ready",
        json!({"vm": "mv", "timeout_secs": 300}),
    )
    .unwrap();
    let ready_secs = started.elapsed().as_secs_f64();
    assert!(ready["ssh_port"].as_u64().unwrap() > 0, "{ready}");
    let v = tool(&mut server, "vm_show", json!({"vm": "mv"})).unwrap();
    assert_eq!(v["state"], "running");
    assert_eq!(v["readiness"]["ready"], true, "{v:#}");
    let logs = tool(
        &mut server,
        "vm_logs",
        json!({"vm": "mv", "log": "serial", "lines": 20}),
    )
    .unwrap();
    assert_eq!(logs["logs"][0]["exists"], true, "{logs:#}");
    // The agent sees the login prompt, and what it typed there.
    let image = |r: &Value| r["content"][2]["data"].as_str().unwrap().to_owned();
    let call = |name: &str, args: Value| json!({"name": name, "arguments": args});
    let seen = mcp(
        &mut server,
        5,
        "tools/call",
        call("vm_screen", json!({"vm": "mv"})),
    );
    assert_eq!(seen["structuredContent"]["screen"]["still"], true, "{seen}");
    assert_eq!(seen["content"][2]["mimeType"], "image/png");
    // The cursor may blink: these are the pictures without any input.
    let mut without = vec![image(&seen)];
    for _ in 0..8 {
        let args = json!({"vm": "mv", "wait_still_secs": 0});
        let look = mcp(&mut server, 7, "tools/call", call("vm_screen", args));
        without.push(image(&look));
        std::thread::sleep(Duration::from_millis(170));
    }
    let actions = json!([{"type": "nobody-types-this"}]);
    let typed = mcp(
        &mut server,
        6,
        "tools/call",
        call("vm_input", json!({"vm": "mv", "actions": actions})),
    );
    assert_eq!(typed["structuredContent"]["actions"], 1);
    assert!(!without.contains(&image(&typed)), "nothing was typed");
    // It cuts a line of text out of the picture that it got, and clicks on
    // it afterwards, as a suite would.
    let screen = &typed["structuredContent"]["screen"];
    let lines = screen["height"].as_u64().unwrap() / 16;
    let line = (0..lines).find_map(|line| {
        let args = json!({"vm": "mv", "picture": screen["picture_id"],
            "area": [0, line * 16, screen["width"], 16],
            "file": "pictures/line.png", "replace": true});
        let cut = tool(&mut server, "picture_cut", args).ok()?;
        (cut["places"] == 1).then_some(line)
    });
    let line = line.expect("a line of text that is there once");
    eprintln!("mcp: cut line {line} of {lines}");
    assert!(project.0.join("pictures").join("line.png").is_file());
    let click = json!([{"click": {"picture": "pictures/line.png"}}]);
    let args = json!({"vm": "mv", "actions": click});
    let clicked = tool(&mut server, "vm_input", args).unwrap();
    assert_eq!(clicked["actions"], 1);
    // Running VMs and the template in use cannot be deleted.
    let e = tool(&mut server, "vm_delete", json!({"vm": "mv"})).unwrap_err();
    assert!(!e.is_empty());
    let e = tool(&mut server, "template_delete", json!({"template": "deb"})).unwrap_err();
    assert!(e.contains("mv"), "{e}");

    let v = tool(
        &mut server,
        "vm_stop",
        json!({"vm": "mv", "timeout_secs": 120}),
    )
    .unwrap();
    assert_eq!(v["state"], "stopped");
    let gone = tool(&mut server, "vm_delete", json!({"vm": "mv"})).unwrap();
    assert_eq!(gone["leftover_files"], json!([]));
    tool(&mut server, "template_delete", json!({"template": "deb"})).unwrap();
    assert_eq!(
        tool(&mut server, "vm_list", json!({"all": true})).unwrap(),
        json!({"vms": []})
    );
    assert_eq!(
        tool(&mut server, "template_list", json!({})).unwrap(),
        json!({"templates": []})
    );

    // Every change was the agent's, recorded with its name.
    let audit = tool(&mut server, "audit_list", json!({"limit": 50})).unwrap();
    assert!(!audit.to_string().contains("nobody-types-this"));
    let by_agent: Vec<&str> = audit["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["client"] == "mcp" && e["ok"] == true)
        .inspect(|e| assert_eq!(e["client_detail"], "e2e-agent 3"))
        .map(|e| e["action"].as_str().unwrap())
        .collect();
    for action in [
        "template.create",
        "vm.create",
        "vm.start",
        "vm.screen",
        "vm.input",
        "vm.shutdown",
        "vm.delete",
        "template.delete",
    ] {
        assert!(
            by_agent.contains(&action),
            "{action} missing in {by_agent:?}"
        );
    }
    eprintln!(
        "mcp-vm {{\"template_build_seconds\": {built:.1}, \"start_to_ready_seconds\": {ready_secs:.1}}}"
    );
}

/// The guest and test tools against the real `avmd`, without QEMU: what
/// they refuse, and suite checks (Phase 4 slice 4).
#[test]
fn guest_and_test_tools_refuse_through_mcp() {
    let avmd = TestAvmd::start("mgt", None);
    let project = Beside::new(&avmd, "-proj");
    let other = Beside::new(&avmd, "-other");
    std::fs::write(other.0.join("suite.yaml"), "schema: 1\n").unwrap();
    std::fs::write(
        project.0.join("suite.yaml"),
        "schema: 1\nname: s\ntargets: [{template: nope}]\nsteps:\n  - run: ['true']\n",
    )
    .unwrap();
    avmd.client(ClientKind::Cli)
        .call("mcp.enable", Value::Null)
        .unwrap();
    let mut server = session(&avmd, &project);

    let e = tool(
        &mut server,
        "guest_exec",
        json!({"vm": "nope", "program": "true"}),
    )
    .unwrap_err();
    assert!(e.contains("nope"), "{e}");
    let outside = other.0.join("suite.yaml");
    for (name, args) in [
        (
            "guest_upload",
            json!({"vm": "nope", "source": outside.to_str().unwrap(), "dest": "x"}),
        ),
        (
            "guest_download",
            json!({"vm": "nope", "source": "x", "dest": other.0.join("d").to_str().unwrap()}),
        ),
        ("test_validate", json!({"file": outside.to_str().unwrap()})),
        ("test_run", json!({"file": outside.to_str().unwrap()})),
    ] {
        let e = tool(&mut server, name, args).unwrap_err();
        assert!(e.contains("outside the agent's paths"), "{name}: {e}");
    }
    let check = tool(&mut server, "test_validate", json!({"file": "suite.yaml"})).unwrap();
    assert_eq!(check["valid"], false, "{check:#}");
    assert!(
        check["issues"][0]["message"]
            .as_str()
            .unwrap()
            .contains("nope"),
        "{check:#}"
    );
    let e = tool(&mut server, "test_run", json!({"file": "suite.yaml"})).unwrap_err();
    assert!(e.contains("nope"), "{e}");
    let schema = tool(&mut server, "test_schema", json!({})).unwrap();
    assert!(schema["$schema"].as_str().unwrap().contains("2020-12"));
    assert_eq!(
        tool(&mut server, "test_runs", json!({})).unwrap(),
        json!({"runs": []})
    );
    assert!(tool(&mut server, "test_show", json!({"run": "nope"})).is_err());
    assert!(tool(&mut server, "test_wait", json!({"run": "nope"})).is_err());
    let e = tool(
        &mut server,
        "guest_exec",
        json!({"vm": "x", "program": "true", "timeout_secs": 601}),
    )
    .unwrap_err();
    assert!(e.contains("invalid arguments"), "{e}");
}

/// Collects what a tool call sends; cancels it once a progress message
/// ends with `cancel_on`, or after `cancel_after`.
struct Agent {
    sent: Vec<Value>,
    started: Instant,
    cancel_on: Option<&'static str>,
    cancel_after: Option<Duration>,
    cancelled_at: Option<Instant>,
}

impl Agent {
    fn new() -> Agent {
        Agent {
            sent: Vec::new(),
            started: Instant::now(),
            cancel_on: None,
            cancel_after: None,
            cancelled_at: None,
        }
    }

    fn progress(&self) -> Vec<String> {
        self.sent
            .iter()
            .filter(|m| m["method"] == "notifications/progress")
            .map(|m| m["params"]["message"].as_str().unwrap_or("").to_owned())
            .collect()
    }
}

impl Session for Agent {
    fn cancelled(&mut self, _id: &Value) -> bool {
        let now = self
            .cancel_after
            .is_some_and(|d| self.started.elapsed() >= d)
            || self
                .cancel_on
                .is_some_and(|s| self.progress().iter().any(|m| m.ends_with(s)));
        if now && self.cancelled_at.is_none() {
            self.cancelled_at = Some(Instant::now());
        }
        now
    }

    fn notify(&mut self, message: Value) {
        if let Some(m) = message["params"]["message"].as_str() {
            eprintln!("  progress: {m}");
        }
        self.sent.push(message);
    }
}

/// Calls a tool in `agent`'s session with a progress token.
fn tool_in(
    server: &mut Server<AvmdLink>,
    agent: &mut Agent,
    name: &str,
    args: Value,
) -> Result<Value, String> {
    let request = json!({"jsonrpc": "2.0", "id": 9, "method": "tools/call",
        "params": {"name": name, "arguments": args, "_meta": {"progressToken": name}}});
    let response = server.handle_in(&request.to_string(), agent).unwrap();
    let r = &response["result"];
    if r["isError"] == true {
        Err(r["content"][0]["text"].as_str().unwrap_or("").to_owned())
    } else {
        eprintln!("{name}: {}", r["content"][0]["text"].as_str().unwrap_or(""));
        Ok(r["structuredContent"].clone())
    }
}

/// Copies the files of `from` (two levels) into `to`.
fn copy_tree(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if path.is_dir() {
            copy_tree(&path, &to.join(entry.file_name()));
        } else {
            std::fs::copy(&path, to.join(entry.file_name())).unwrap();
        }
    }
}

/// The wordcount suite runs through MCP with progress; a guest command's
/// output is cut; a cancelled call stops a command and a run; files go in
/// and out of a guest (Phase 4 slice 4, under real QEMU). The template is
/// built by the user with network access: the suite installs gcc.
#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR, AVM_TEST_IMAGE, AVM_TEST_GUEST_TOOLS and guest network access"]
fn suites_and_guest_commands_run_through_mcp() {
    let var = |name: &str| {
        PathBuf::from(std::env::var_os(name).unwrap_or_else(|| panic!("{name} must be set")))
    };
    let (qemu, image, tools) = (
        var("AVM_TEST_QEMU_DIR"),
        var("AVM_TEST_IMAGE"),
        var("AVM_TEST_GUEST_TOOLS"),
    );
    let avmd = TestAvmd::start_with_guest_tools("mst", &qemu, &tools);
    avmd.without_disk_floor();
    let project = Beside::new(&avmd, "-proj");
    let example = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/wordcount");
    copy_tree(&example, &project.0);
    // Only the Linux target.
    let yaml = std::fs::read_to_string(project.0.join("suite.yaml"))
        .unwrap()
        .replace("\r\n", "\n");
    let windows = "  - template: win11\n    name: windows-11\n";
    assert!(yaml.contains(windows));
    std::fs::write(project.0.join("suite.yaml"), yaml.replace(windows, "")).unwrap();
    std::fs::write(
        project.0.join("slow.yaml"),
        "schema: 1\nname: slow\ntargets: [{template: deb, name: slow}]\n\
         steps:\n  - run: [sleep, '600']\n",
    )
    .unwrap();

    let mut cli = avmd.client(ClientKind::Cli);
    cli.call("mcp.enable", Value::Null).unwrap();
    let created = cli
        .call(
            "template.create",
            json!({"name": "deb", "image": image, "firmware": "bios"}),
        )
        .unwrap();
    let mut server = session(&avmd, &project);
    let t = wait_template(&mut server, "deb", Duration::from_secs(600));
    assert_eq!(t["state"], "ready", "{t:#}");
    assert_eq!(t["id"], created["id"]);

    // The suite, waited for in pieces as an agent would.
    let check = tool(&mut server, "test_validate", json!({"file": "suite.yaml"})).unwrap();
    assert_eq!(check["valid"], true, "{check:#}");
    let started = Instant::now();
    let mut agent = Agent::new();
    let mut run = tool_in(
        &mut server,
        &mut agent,
        "test_run",
        json!({"file": "suite.yaml", "wait_secs": 30}),
    )
    .unwrap();
    let id = run["id"].as_str().unwrap().to_owned();
    while run["ended"] == false {
        assert!(started.elapsed() < Duration::from_secs(1800), "{run:#}");
        run = tool_in(
            &mut server,
            &mut agent,
            "test_wait",
            json!({"run": id, "wait_secs": 120}),
        )
        .unwrap();
    }
    let suite_seconds = started.elapsed().as_secs_f64();
    assert_eq!(run["state"], "passed", "{run:#}");
    assert!(run["report"].as_str().is_some() && run["junit"].as_str().is_some());
    // Progress comes from polling `test.show`, so a short-lived target state
    // can fall between two looks (under KVM the test step takes 0.2 s and
    // `debian: running` is never seen). Step results stay in the run, so
    // their messages always come.
    let progress = agent.progress();
    assert!(
        progress
            .iter()
            .any(|m| m == "debian: setup install the C compiler pass"),
        "{progress:?}"
    );
    assert!(
        progress
            .iter()
            .any(|m| m.starts_with("debian: test build and run (Linux) pass")),
        "{progress:?}"
    );
    let runs = tool(&mut server, "test_runs", json!({})).unwrap();
    assert_eq!(runs["runs"][0]["id"], id.as_str());
    // What came back, and what a step wrote although it passed.
    let files = &run["targets"][0]["artifacts"];
    assert_eq!(*files, json!(["artifacts/0-debian/0-out"]), "{run:#}");
    let build = "build and run (Linux)";
    let shown = tool(&mut server, "test_show", json!({"run": id, "step": build})).unwrap();
    let steps = shown["targets"][0]["steps"].as_array().unwrap().iter();
    let logs = |s: &Value| s["logs"]["stdout"].as_str().map(str::to_owned);
    let written: Vec<_> = steps.map(|s| (s["name"].clone(), logs(s))).collect();
    assert_eq!(written[0].1, None, "{shown:#}");
    assert_eq!(written[1].0, build);
    assert!(written[1].1.as_ref().unwrap().contains("wordcount: ok"));

    // A cancelled test_wait cancels its run.
    let mut agent = Agent::new();
    agent.cancel_on = Some("slow: running");
    let slow = tool_in(
        &mut server,
        &mut agent,
        "test_run",
        json!({"file": "slow.yaml", "wait_secs": 600}),
    )
    .unwrap();
    // The cancelled call returns at once; the run ends shortly after.
    let cancelled = agent.cancelled_at.unwrap();
    let slow_id = slow["id"].as_str().unwrap().to_owned();
    let slow = loop {
        let r = tool(&mut server, "test_show", json!({"run": slow_id})).unwrap();
        if r["ended"] == true {
            break r;
        }
        assert!(cancelled.elapsed() < Duration::from_secs(120), "{r:#}");
        std::thread::sleep(Duration::from_millis(500));
    };
    let run_cancel_seconds = cancelled.elapsed().as_secs_f64();
    assert_eq!(slow["state"], "cancelled", "{slow:#}");
    assert_eq!(slow["targets"][0]["steps"][0]["result"], "cancelled");
    assert_eq!(
        tool(&mut server, "vm_list", json!({"all": true})).unwrap(),
        json!({"vms": []})
    );

    // Commands in a VM of the agent's.
    tool(
        &mut server,
        "vm_create",
        json!({"name": "mg", "template": "deb"}),
    )
    .unwrap();
    tool(&mut server, "vm_start", json!({"vm": "mg"})).unwrap();
    tool(&mut server, "vm_wait_ready", json!({"vm": "mg"})).unwrap();
    let big = tool(
        &mut server,
        "guest_exec",
        json!({"vm": "mg", "shell": "sh",
               "program": "head -c 200000 /dev/zero | tr '\\0' a; echo; echo done >&2; exit 4"}),
    )
    .unwrap();
    assert_eq!(big["exit_code"], 4);
    assert_eq!(big["stdout"]["bytes"], 200_001);
    assert_eq!(big["stdout"]["cut_bytes"], 200_001 - 65_536);
    assert!(
        big["stdout"]["text"]
            .as_str()
            .unwrap()
            .contains("bytes cut by A-VM")
    );
    assert_eq!(big["stderr"]["text"], "done\n");

    let mut agent = Agent::new();
    agent.cancel_after = Some(Duration::from_secs(2));
    let sleeping = tool_in(
        &mut server,
        &mut agent,
        "guest_exec",
        json!({"vm": "mg", "program": "sleep", "args": ["300"]}),
    )
    .unwrap();
    let exec_cancel_seconds = agent.cancelled_at.unwrap().elapsed().as_secs_f64();
    assert_eq!(sleeping["outcome"], "cancelled", "{sleeping:#}");
    assert!(agent.started.elapsed() < Duration::from_secs(30));

    // Files in and out, relative to the project.
    let up = tool(
        &mut server,
        "guest_upload",
        json!({"vm": "mg", "source": "data", "dest": "in"}),
    )
    .unwrap();
    assert_eq!(up["files"], 2);
    let down = tool(
        &mut server,
        "guest_download",
        json!({"vm": "mg", "source": "in", "dest": "back"}),
    )
    .unwrap();
    assert_eq!(down["files"], 2);
    assert_eq!(
        std::fs::read(project.0.join("back").join("input.txt")).unwrap(),
        std::fs::read(project.0.join("data").join("input.txt")).unwrap()
    );

    tool(&mut server, "vm_stop", json!({"vm": "mg", "force": true})).unwrap();
    tool(&mut server, "vm_delete", json!({"vm": "mg"})).unwrap();
    for run in [&id, &slow_id] {
        tool(&mut server, "test_delete_run", json!({"run": run})).unwrap();
    }
    assert_eq!(
        tool(&mut server, "test_runs", json!({})).unwrap(),
        json!({"runs": []})
    );
    eprintln!(
        "mcp-test {{\"suite_seconds\": {suite_seconds:.1}, \"run_cancel_seconds\": \
         {run_cancel_seconds:.1}, \"exec_cancel_seconds\": {exec_cancel_seconds:.1}}}"
    );
}
