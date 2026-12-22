// SPDX-License-Identifier: Apache-2.0

//! End-to-end tests of the diagnostics per VM (Phase 1 slice 9): the last
//! error in `vm.show` and `vm.logs`.
//!
//! The `#[ignore]` test starts real QEMU and needs `AVM_TEST_QEMU_DIR`.

mod common;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use avm_domain::ClientKind;
use avm_ipc::Client;
use avm_ipc::protocol::codes;
use common::{TestAvmd, rpc_code};
use serde_json::{Value, json};

const MIB: u64 = 1 << 20;

fn qemu_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("AVM_TEST_QEMU_DIR").expect("AVM_TEST_QEMU_DIR must be set"))
}

fn log<'a>(logs: &'a Value, name: &str) -> &'a Value {
    logs["logs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["name"] == name)
        .unwrap_or_else(|| panic!("no log {name} in {logs:#}"))
}

fn lines(log: &Value) -> Vec<String> {
    log["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l.as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn logs_of_a_vm_that_never_started() {
    let avmd = TestAvmd::start("dgn", None);
    let mut cli = avmd.client(ClientKind::Cli);
    cli.call("vm.create", json!({"name": "n", "firmware": "bios"}))
        .unwrap();
    let logs = cli.call("vm.logs", json!({"vm": "n"})).unwrap();
    let names: Vec<&str> = logs["logs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["qemu", "serial", "events"]);
    assert!(
        logs["logs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|l| l["exists"] == false)
    );
    assert_eq!(
        rpc_code(cli.call("vm.logs", json!({"vm": "n", "log": "nope"}))),
        codes::INVALID_PARAMS
    );
    assert_eq!(
        rpc_code(cli.call("vm.logs", json!({"vm": "n", "lines": 0}))),
        codes::INVALID_PARAMS
    );
    // A fresh VM has no last error.
    let vm = cli.call("vm.show", json!({"vm": "n"})).unwrap();
    assert!(vm.get("last_error").is_none(), "{vm:#}");
}

fn wait_state(cli: &mut Client, vm: &str, state: &str) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let now = cli.call("vm.show", json!({"vm": vm})).unwrap();
        if now["state"] == state {
            return;
        }
        assert!(Instant::now() < deadline, "{vm} is {}", now["state"]);
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
#[ignore = "starts QEMU: set AVM_TEST_QEMU_DIR"]
fn a_failed_start_shows_qemus_error_and_logs_are_kept() {
    let avmd = TestAvmd::start("dgq", Some(&qemu_dir()));
    let mut cli = avmd.client(ClientKind::Cli);
    let create = |cli: &mut Client, name: &str| {
        cli.call(
            "vm.create",
            json!({
                "name": name,
                "firmware": "bios",
                "memory_mib": 256,
                "vcpus": 1,
                "disk_size_bytes": 64 * MIB,
            }),
        )
        .unwrap()
    };

    // A system disk that is not a qcow2 image any more: QEMU refuses it.
    let bad = create(&mut cli, "bad");
    let disk = PathBuf::from(bad["config"]["system_disk"]["path"].as_str().unwrap());
    std::fs::write(&disk, vec![0x5a_u8; 64 * 1024]).unwrap();
    let err = cli.call("vm.start", json!({"vm": "bad"})).unwrap_err();
    eprintln!("start error: {err}");

    let vm = cli.call("vm.show", json!({"vm": "bad"})).unwrap();
    assert_eq!(vm["state"], "stopped");
    let message = vm["last_error"]["message"].as_str().unwrap().to_owned();
    eprintln!("last_error: {message}");
    assert!(
        message.starts_with("start failed: QEMU exited at startup"),
        "{message}"
    );
    assert!(message.contains("qemu-system-x86_64"), "{message}");
    assert!(message.contains("qcow2"), "{message}");
    assert!(vm["last_error"]["at_ms"].as_i64().unwrap() > 0);

    let logs = cli
        .call("vm.logs", json!({"vm": "bad", "log": "qemu"}))
        .unwrap();
    let qemu = log(&logs, "qemu");
    assert_eq!(qemu["exists"], true);
    assert!(lines(qemu).iter().any(|l| l.contains("qcow2")), "{qemu:#}");

    // A good VM: pause and resume show up as QMP events, and the logs can
    // be read while QEMU writes them.
    create(&mut cli, "good");
    cli.call("vm.start", json!({"vm": "good"})).unwrap();
    cli.call("vm.pause", json!({"vm": "good"})).unwrap();
    cli.call("vm.resume", json!({"vm": "good"})).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let events = loop {
        let logs = cli.call("vm.logs", json!({"vm": "good"})).unwrap();
        let events: Vec<Value> = lines(log(&logs, "events"))
            .iter()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        if events.iter().any(|e| e["event"] == "RESUME") || Instant::now() > deadline {
            assert_eq!(log(&logs, "serial")["exists"], true);
            break events;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let names: Vec<&str> = events
        .iter()
        .map(|e| e["event"].as_str().unwrap())
        .collect();
    eprintln!("events: {names:?}");
    assert!(
        names.contains(&"STOP") && names.contains(&"RESUME"),
        "{names:?}"
    );
    cli.call("vm.force_stop", json!({"vm": "good"})).unwrap();
    wait_state(&mut cli, "good", "stopped");
    // A force-stop is no error.
    let good = cli.call("vm.show", json!({"vm": "good"})).unwrap();
    assert!(good.get("last_error").is_none(), "{good:#}");
    // The failed VM's error is still there.
    let bad = cli.call("vm.show", json!({"vm": "bad"})).unwrap();
    assert_eq!(bad["last_error"]["message"], message);
}
