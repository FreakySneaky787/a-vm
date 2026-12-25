// SPDX-License-Identifier: Apache-2.0

//! The step from an older release to this build: a data directory that the
//! released `avmd` filled opens here, and what is in it still works.
//!
//! Needs `AVM_TEST_OLD_RELEASE`, the unpacked archive of a release (for
//! example `a-vm-0.1.0-alpha.1`); without it the tests skip themselves. The
//! tests with VMs also need `AVM_TEST_QEMU_DIR`, `AVM_TEST_IMAGE` (the Debian
//! cloud image, only read), `AVM_TEST_GUEST_TOOLS` and the OpenSSH client, or
//! `AVM_TEST_LIVE_ISO` (the pinned Debian live ISO, only read).

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use avm_domain::ClientKind;
use avm_ipc::{Client, ClientError};
use common::{BOOT_ISO_MESSAGE, TestAvmd, boot_iso};
use serde_json::{Value, json};

fn env_path(name: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(name).unwrap_or_else(|| panic!("{name} must be set")))
}

fn old_avmd() -> Option<PathBuf> {
    let Some(dir) = std::env::var_os("AVM_TEST_OLD_RELEASE") else {
        eprintln!("skipped: AVM_TEST_OLD_RELEASE is not set");
        return None;
    };
    let program = Path::new(&dir).join(format!("avmd{}", std::env::consts::EXE_SUFFIX));
    assert!(program.is_file(), "{} is missing", program.display());
    Some(program)
}

fn call(cli: &mut Client, method: &str, params: Value) -> Value {
    cli.call_with_timeout(method, params, Duration::from_secs(600))
        .unwrap_or_else(|e| panic!("{method}: {e}"))
}

fn wait_for(cli: &mut Client, method: &str, params: Value, done: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(600);
    loop {
        let v = call(cli, method, params.clone());
        if done(&v) {
            return v;
        }
        assert!(Instant::now() < deadline, "{method}: {v:#}");
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn build(cli: &mut Client, request: Value) {
    let created = call(cli, "template.create", request);
    let id = json!({"template": created["id"]});
    let t = wait_for(cli, "template.show", id, |t| t["state"] != "building");
    assert_eq!(t["state"], "ready", "{t:#}");
}

fn start_ready(cli: &mut Client, vm: &str) {
    call(cli, "vm.start", json!({ "vm": vm }));
    call(cli, "vm.wait_ready", json!({"vm": vm, "timeout_secs": 300}));
}

fn stop(cli: &mut Client, vm: &str) {
    call(
        cli,
        "vm.shutdown",
        json!({"vm": vm, "timeout_secs": 120, "force_after_timeout": true}),
    );
    wait_for(cli, "vm.show", json!({ "vm": vm }), |v| {
        v["state"] == "stopped"
    });
}

/// Runs a shell script in the guest; returns its output, trimmed.
fn sh(cli: &mut Client, vm: &str, script: &str) -> String {
    let r = call(
        cli,
        "guest.exec",
        json!({"vm": vm, "program": script, "shell": "sh"}),
    );
    let text = |s: &Value| {
        let bytes = avm_guest::encoding::base64_decode(s["base64"].as_str().unwrap()).unwrap();
        String::from_utf8_lossy(&bytes).trim().to_owned()
    };
    assert_eq!(r["exit_code"], 0, "{script}: {}", text(&r["stderr"]));
    text(&r["stdout"])
}

const SUITE: &str = "schema: 1\nname: kept\ntargets: [{template: deb, name: debian}]\n\
                     steps:\n  - name: hello\n    run: [echo, hello]\n    \
                     expect:\n      stdout:\n        contains: [hello]\n";

fn run_suite(cli: &mut Client) -> Value {
    let run = cli
        .call_streaming(
            "test.run",
            json!({"yaml": SUITE, "wait": true}),
            Duration::from_secs(600),
            &mut |_| {},
        )
        .unwrap();
    assert_eq!(run["state"], "passed", "{run:#}");
    run
}

/// Everything clients can read about the installation, by a label.
fn everything(cli: &mut Client, run: &Value) -> Vec<(String, Value)> {
    let mut all = Vec::new();
    for (method, params) in [
        ("vm.show", json!({"vm": "work"})),
        ("vm.show", json!({"vm": "busy"})),
        ("vm.show", json!({"vm": "plain"})),
        ("vm.show", json!({"vm": "live"})),
        ("template.show", json!({"template": "deb"})),
        ("template.show", json!({"template": "bootiso"})),
        ("disk.list", json!({})),
        ("media.list", json!({})),
        ("settings.list", json!({})),
        ("mcp.status", json!({})),
        ("test.runs", json!({})),
        ("test.show", json!({ "run": run })),
        ("test.report", json!({ "run": run })),
        ("audit.list", json!({"limit": 1000})),
    ] {
        let label = format!("{method} {params}");
        all.push((label, call(cli, method, params)));
    }
    all
}

/// `after` holds all of `before`; it may have more fields, and more items
/// in its lists. Returns the first difference.
fn lost(before: &Value, after: &Value, at: &str) -> Option<String> {
    match (before, after) {
        (Value::Object(b), Value::Object(a)) => b.iter().find_map(|(k, v)| {
            let at = format!("{at}.{k}");
            match a.get(k) {
                Some(now) => lost(v, now, &at),
                None => Some(format!("{at} is gone; it was {v}")),
            }
        }),
        (Value::Array(b), Value::Array(a)) => b.iter().enumerate().find_map(|(i, v)| {
            let found = a.iter().any(|now| lost(v, now, "").is_none());
            (!found).then(|| format!("{at}[{i}] is not in the list any more: {v}"))
        }),
        _ => (before != after).then(|| format!("{at} was {before}, now {after}")),
    }
}

#[test]
fn a_loss_is_found() {
    let before = json!({"a": 1, "l": [{"id": 1}, {"id": 2}]});
    let more = json!({"a": 1, "b": 2, "l": [{"id": 3}, {"id": 2, "x": 0}, {"id": 1}]});
    assert_eq!(lost(&before, &more, ""), None);
    for less in [
        json!({"l": [{"id": 1}, {"id": 2}]}),
        json!({"a": 2, "l": [{"id": 1}, {"id": 2}]}),
        json!({"a": 1, "l": [{"id": 1}]}),
    ] {
        assert!(lost(&before, &less, "").is_some(), "{less}");
    }
}

#[test]
#[ignore = "needs AVM_TEST_OLD_RELEASE, AVM_TEST_QEMU_DIR, AVM_TEST_IMAGE, AVM_TEST_GUEST_TOOLS and ssh"]
fn the_data_of_an_older_release_keeps_working() {
    let Some(old) = old_avmd() else { return };
    let qemu = env_path("AVM_TEST_QEMU_DIR");
    let tools = env_path("AVM_TEST_GUEST_TOOLS");
    let mut avmd = TestAvmd::start_release("up1", &old, Some(&qemu), Some(&tools));
    let mut cli = avmd.client(ClientKind::Cli);
    eprintln!("from {}", json!(cli.server()));

    // The old release fills the data directory with one of everything.
    call(
        &mut cli,
        "settings.set",
        json!({"key": "min_free_disk", "value": 0}),
    );
    call(&mut cli, "mcp.enable", Value::Null);
    let files = avmd.dir.root().join("user files");
    std::fs::create_dir_all(&files).unwrap();
    call(&mut cli, "mcp.allow", json!({ "dir": files }));
    let iso = files.join("boot test.iso");
    std::fs::write(&iso, boot_iso()).unwrap();
    call(
        &mut cli,
        "media.add",
        json!({"path": iso, "name": "tiny", "copy": true}),
    );
    build(
        &mut cli,
        json!({"name": "deb", "image": env_path("AVM_TEST_IMAGE"), "firmware": "uefi",
               "offline": true}),
    );
    build(
        &mut cli,
        json!({"name": "bootiso", "guest_os": "linux", "iso": iso, "firmware": "bios",
               "ready_text": BOOT_ISO_MESSAGE}),
    );
    for (vm, template) in [("work", "deb"), ("busy", "deb"), ("live", "bootiso")] {
        call(
            &mut cli,
            "vm.create_from_template",
            json!({"name": vm, "template": template}),
        );
    }
    call(
        &mut cli,
        "vm.create",
        json!({"name": "plain", "firmware": "bios", "disk_size_bytes": 64 << 20}),
    );
    call(
        &mut cli,
        "vm.attach_media",
        json!({"vm": "plain", "media": "tiny", "boot": true}),
    );
    // A disk of no VM.
    let loose = call(&mut cli, "disk.create", json!({"size_bytes": 64 << 20}));
    start_ready(&mut cli, "work");
    sh(&mut cli, "work", "echo precious > keep; sync");
    stop(&mut cli, "work");
    let run = run_suite(&mut cli)["id"].clone();
    // Its state is `running` when the old avmd ends.
    start_ready(&mut cli, "busy");
    sh(&mut cli, "busy", "echo written > keep; sync");
    let mut before = everything(&mut cli, &run);

    drop(cli);
    avmd.upgrade();
    let mut cli = avmd.client(ClientKind::Cli);
    eprintln!("to {}", json!(cli.server()));

    // Nothing is lost. Only the VM that ran is another one now.
    let after = everything(&mut cli, &run);
    let (_, busy) = &mut before[1];
    assert_eq!(busy["state"], "running");
    *busy = json!({"id": busy["id"], "config": busy["config"], "state": "crashed"});
    for ((what, before), (_, after)) in before.iter().zip(&after) {
        if let Some(difference) = lost(before, after, "") {
            panic!("{what}: {difference}");
        }
    }

    // And everything still works, with what this build adds.
    start_ready(&mut cli, "busy");
    assert_eq!(sh(&mut cli, "busy", "cat keep"), "written");
    stop(&mut cli, "busy");
    call(
        &mut cli,
        "snapshot.create",
        json!({"vm": "work", "name": "upgraded"}),
    );
    start_ready(&mut cli, "work");
    assert_eq!(sh(&mut cli, "work", "cat keep"), "precious");
    sh(&mut cli, "work", "rm keep; sync");
    stop(&mut cli, "work");
    call(
        &mut cli,
        "snapshot.restore",
        json!({"vm": "work", "snapshot": "upgraded"}),
    );
    call(&mut cli, "vm.clone", json!({"vm": "work", "name": "copy"}));
    start_ready(&mut cli, "copy");
    assert_eq!(sh(&mut cli, "copy", "cat keep"), "precious");
    stop(&mut cli, "copy");
    for vm in ["live", "plain"] {
        call(&mut cli, "vm.start", json!({ "vm": vm }));
        let id = call(&mut cli, "vm.show", json!({ "vm": vm }))["id"].clone();
        common::wait_for_serial(
            &avmd,
            id.as_str().unwrap(),
            BOOT_ISO_MESSAGE,
            Duration::from_secs(120),
        );
        call(&mut cli, "vm.force_stop", json!({ "vm": vm }));
    }
    run_suite(&mut cli);

    // A template of the old release is good enough to build on (ADR-0038).
    let setup = avmd.data_dir().parent().unwrap().join("tool.sh");
    std::fs::write(&setup, "echo there > ~/tool\n").unwrap();
    build(
        &mut cli,
        json!({"name": "deb-tool", "from": "deb", "setup": setup, "offline": true}),
    );
    call(
        &mut cli,
        "vm.create_from_template",
        json!({"name": "layered", "template": "deb-tool"}),
    );
    start_ready(&mut cli, "layered");
    assert_eq!(sh(&mut cli, "layered", "cat tool"), "there");
    stop(&mut cli, "layered");
    call(&mut cli, "vm.delete", json!({"vm": "layered"}));
    call(&mut cli, "template.delete", json!({"template": "deb-tool"}));

    // What the old release made can be removed, too.
    call(&mut cli, "test.delete_run", json!({ "run": run }));
    for vm in ["work", "busy", "copy", "live", "plain"] {
        call(&mut cli, "vm.delete", json!({ "vm": vm }));
    }
    for template in ["deb", "bootiso"] {
        call(&mut cli, "template.delete", json!({ "template": template }));
    }
    call(&mut cli, "media.remove", json!({"media": "tiny"}));
    call(&mut cli, "disk.delete", json!({"disk": loose["id"]}));
    let left = |dir: &str| std::fs::read_dir(avmd.data_dir().join(dir)).map_or(0, |d| d.count());
    for dir in ["vms", "disks", "templates", "media"] {
        assert_eq!(left(dir), 0, "{dir}");
    }
}

/// The password of a live ISO's console login is only in the store: a run
/// needs it to log in.
#[test]
#[ignore = "needs AVM_TEST_OLD_RELEASE, AVM_TEST_QEMU_DIR and AVM_TEST_LIVE_ISO"]
fn a_console_login_of_an_older_release_keeps_working() {
    let Some(old) = old_avmd() else { return };
    let qemu = env_path("AVM_TEST_QEMU_DIR");
    let mut avmd = TestAvmd::start_release("up3", &old, Some(&qemu), None);
    avmd.without_disk_floor();
    build(
        &mut avmd.client(ClientKind::Cli),
        json!({"name": "live", "guest_os": "linux", "iso": env_path("AVM_TEST_LIVE_ISO"),
               "firmware": "bios", "login_user": "user", "login_password": "live"}),
    );

    avmd.upgrade();
    let run = avmd
        .client(ClientKind::Cli)
        .call_streaming(
            "test.run",
            json!({"yaml": "schema: 2\nname: login\ntargets: [{template: live}]\n\
                            steps:\n  - run: [id, -un]\n    expect:\n      stdout:\n        \
                            contains: [user]\n", "wait": true}),
            Duration::from_secs(900),
            &mut |_| {},
        )
        .unwrap();
    assert_eq!(run["state"], "passed", "{run:#}");
}

/// While the old `avmd` still runs, new clients talk to it: what it does not
/// know must say so. Once this build has opened the data, the old one must
/// not touch it any more.
#[test]
#[ignore = "needs AVM_TEST_OLD_RELEASE"]
fn an_older_avmd_is_named_and_refuses_newer_data() {
    let Some(old) = old_avmd() else { return };
    let mut avmd = TestAvmd::start_release("up2", &old, None, None);
    let mut cli = avmd.client(ClientKind::Cli);
    call(&mut cli, "vm.create", json!({"name": "a"}));
    let version = cli.server().server_version.clone();
    let suite = "schema: 99\nname: s\ntargets: [{template: t}]\nsteps: [{run: [x]}]\n";
    for (method, params) in [
        // Stand for what comes with later builds, whatever the old one knows.
        ("no.such_method", json!({})),
        ("test.run", json!({ "yaml": suite })),
        // New since 0.1.0-alpha.2 (protocol 1.42): fields of a known method.
        (
            "template.create",
            json!({"name": "t", "from": "deb", "setup": env_path("AVM_TEST_OLD_RELEASE")}),
        ),
    ] {
        match cli.call(method, params) {
            Err(ClientError::Rpc(e)) => {
                assert!(e.message.contains(&version), "{method}: {e}");
                assert!(e.message.contains("older"), "{method}: {e}");
            }
            other => panic!("{method}: {other:?}"),
        }
    }
    drop(cli);

    avmd.upgrade();
    let shown = call(&mut avmd.client(ClientKind::Cli), "vm.list", json!({}));
    assert_eq!(shown[0]["name"], "a");
    // A client of the old release, such as an agent's, still gets answers.
    let old_cli = old.with_file_name(format!("avm{}", std::env::consts::EXE_SUFFIX));
    let out = Command::new(old_cli)
        .args(["--json", "--no-start", "--runtime-dir"])
        .arg(avmd.dir.root())
        .args(["vm", "show", "a"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let seen: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(seen["id"], shown[0]["id"]);
    let _ = avmd.child.kill();
    let _ = avmd.child.wait();

    let out = Command::new(&old)
        .arg("--runtime-dir")
        .arg(avmd.dir.root())
        .arg("--data-dir")
        .arg(avmd.data_dir())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{said}");
    assert!(said.contains("written by a newer A-VM"), "{said}");
    // The refusal changed nothing.
    avmd.restart();
    let again = call(&mut avmd.client(ClientKind::Cli), "vm.list", json!({}));
    assert_eq!(again, shown);
}
