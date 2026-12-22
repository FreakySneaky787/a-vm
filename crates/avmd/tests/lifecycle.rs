// SPDX-License-Identifier: Apache-2.0

//! End-to-end tests of the VM lifecycle against the real `avmd` binary
//! (Phase 1 slice 5, ADR-0016).
//!
//! The `#[ignore]` tests start real QEMU VMs and need `AVM_TEST_QEMU_DIR`.
//! `guest_powers_off_on_the_power_button` also needs `AVM_TEST_IMAGE`, the
//! Debian cloud image from `scripts/fetch-test-image.sh`; it boots it on a
//! throwaway overlay, so the image is never written.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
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

/// Waits for the next `vm.state_changed` of VM `id` and returns it.
fn next_state(client: &mut Client, id: &str, wait: Duration) -> Value {
    let deadline = Instant::now() + wait;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "no state change of {id} within {wait:?}");
        if let Some(n) = client.next_notification(left).unwrap()
            && n.method == "vm.state_changed"
            && n.params["id"] == id
        {
            return n.params;
        }
    }
}

/// Waits until VM `id` reaches `state`; returns the event.
fn wait_for(client: &mut Client, id: &str, state: &str, wait: Duration) -> Value {
    let deadline = Instant::now() + wait;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let event = next_state(client, id, left);
        if event["state"] == state {
            return event;
        }
    }
}

fn process_alive(pid: u64) -> bool {
    if cfg!(windows) {
        let out = Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).contains(&format!("\"{pid}\""))
    } else {
        Path::new(&format!("/proc/{pid}")).exists()
    }
}

fn kill_process(pid: u64) {
    let status = if cfg!(windows) {
        Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .stdout(std::process::Stdio::null())
            .status()
    } else {
        Command::new("kill").args(["-9", &pid.to_string()]).status()
    };
    assert!(status.unwrap().success(), "cannot kill {pid}");
}

fn wait_gone(pid: u64, wait: Duration) {
    let deadline = Instant::now() + wait;
    while process_alive(pid) {
        assert!(Instant::now() < deadline, "process {pid} still runs");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// A small BIOS VM without an OS: SeaBIOS finds nothing to boot and waits,
/// which is enough for every transition except a guest power-off.
fn create_empty_vm(cli: &mut Client, name: &str) -> String {
    let vm = cli
        .call(
            "vm.create",
            json!({
                "name": name,
                "firmware": "bios",
                "memory_mib": 256,
                "vcpus": 1,
                "disk_size_bytes": 64 * MIB,
            }),
        )
        .unwrap();
    vm["id"].as_str().unwrap().to_owned()
}

fn audit_actions(cli: &mut Client) -> Vec<(String, bool, String)> {
    let events = cli.call("audit.list", json!({"limit": 200})).unwrap();
    let mut out: Vec<(String, bool, String)> = events
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["action"].as_str().unwrap().to_owned(),
                e["ok"].as_bool().unwrap(),
                e["client"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    out.reverse();
    out
}

#[test]
fn start_without_a_runtime_fails_cleanly_and_notifies() {
    let avmd = TestAvmd::start("nort", None);
    let mut cli = avmd.client(ClientKind::Cli);
    let mut watcher = avmd.client(ClientKind::Desktop);
    assert_eq!(
        watcher.call("events.subscribe", Value::Null).unwrap(),
        json!({"subscribed": true})
    );
    // Subscribing twice is harmless and does not duplicate events.
    watcher.call("events.subscribe", Value::Null).unwrap();

    // No disk: creating one would need qemu-img. The missing runtime is
    // found before the boot check.
    cli.call("vm.create", json!({"name": "t", "firmware": "bios"}))
        .unwrap();
    // No QEMU: the start fails before anything is launched.
    let code = rpc_code(cli.call("vm.start", json!({"vm": "t"})));
    assert_eq!(code, codes::OPERATION_FAILED);
    assert_eq!(
        cli.call("vm.show", json!({"vm": "t"})).unwrap()["state"],
        "stopped"
    );
    assert_eq!(
        rpc_code(cli.call("vm.pause", json!({"vm": "t"}))),
        codes::INVALID_STATE
    );
    assert_eq!(
        rpc_code(cli.call("vm.shutdown", json!({"vm": "t", "timeout_secs": 0}))),
        codes::INVALID_PARAMS
    );
    assert_eq!(
        rpc_code(cli.call("vm.start", json!({"vm": "t", "extra": 1}))),
        codes::INVALID_PARAMS
    );
    // Nothing reached the state machine, so there is nothing to notify.
    assert!(
        watcher
            .next_notification(Duration::from_millis(300))
            .unwrap()
            .is_none()
    );
    let audit = audit_actions(&mut cli);
    assert!(audit.contains(&("vm.start".into(), false, "cli".into())));
    assert!(audit.contains(&("vm.pause".into(), false, "cli".into())));
}

#[test]
#[ignore = "starts QEMU: set AVM_TEST_QEMU_DIR"]
fn every_transition_with_real_qemu() {
    let avmd = TestAvmd::start("life", Some(&qemu_dir()));
    let mut cli = avmd.client(ClientKind::Cli);
    let mut watcher = avmd.client(ClientKind::Desktop);
    watcher.call("events.subscribe", Value::Null).unwrap();
    let id = create_empty_vm(&mut cli, "t");
    let long = Duration::from_secs(30);

    // start
    let t0 = Instant::now();
    let vm = cli.call("vm.start", json!({"vm": "t"})).unwrap();
    println!("start took {:.1}s", t0.elapsed().as_secs_f64());
    assert_eq!(vm["state"], "running");
    let pid = vm["pid"].as_u64().expect("pid while running");
    assert!(process_alive(pid));
    assert_eq!(next_state(&mut watcher, &id, long)["state"], "starting");
    assert_eq!(next_state(&mut watcher, &id, long)["state"], "running");
    // A running VM cannot be started, edited, deleted or given new disks.
    assert_eq!(
        rpc_code(cli.call("vm.start", json!({"vm": "t"}))),
        codes::INVALID_STATE
    );
    assert_eq!(
        rpc_code(cli.call("vm.edit", json!({"vm": "t", "changes": {"vcpus": 2}}))),
        codes::INVALID_STATE
    );
    assert_eq!(
        rpc_code(cli.call("vm.delete", json!({"vm": "t"}))),
        codes::INVALID_STATE
    );

    // pause / resume
    assert_eq!(
        cli.call("vm.pause", json!({"vm": "t"})).unwrap()["state"],
        "paused"
    );
    assert_eq!(next_state(&mut watcher, &id, long)["state"], "paused");
    assert_eq!(
        rpc_code(cli.call("vm.shutdown", json!({"vm": "t"}))),
        codes::INVALID_STATE,
        "a paused guest cannot see the power button"
    );
    assert_eq!(
        cli.call("vm.resume", json!({"vm": "t"})).unwrap()["state"],
        "running"
    );
    assert_eq!(next_state(&mut watcher, &id, long)["state"], "running");

    // ACPI shutdown that nobody answers (no OS): back to running ...
    let vm = cli
        .call("vm.shutdown", json!({"vm": "t", "timeout_secs": 2}))
        .unwrap();
    assert_eq!(vm["state"], "shutting_down");
    assert_eq!(
        next_state(&mut watcher, &id, long)["state"],
        "shutting_down"
    );
    let back = next_state(&mut watcher, &id, long);
    assert_eq!(back["state"], "running");
    assert!(
        back["reason"]
            .as_str()
            .unwrap()
            .contains("did not power off"),
        "{back}"
    );
    // ... or forced off after the timeout.
    cli.call(
        "vm.shutdown",
        json!({"vm": "t", "timeout_secs": 2, "force_after_timeout": true}),
    )
    .unwrap();
    let off = wait_for(&mut watcher, &id, "stopped", long);
    assert!(
        off["reason"].as_str().unwrap().contains("forced off"),
        "{off}"
    );
    wait_gone(pid, Duration::from_secs(10));

    // force-stop
    let vm = cli.call("vm.start", json!({"vm": "t"})).unwrap();
    let pid = vm["pid"].as_u64().unwrap();
    let vm = cli.call("vm.force_stop", json!({"vm": "t"})).unwrap();
    assert_eq!(vm["state"], "stopped");
    assert!(vm.get("pid").is_none());
    wait_gone(pid, Duration::from_secs(10));
    wait_for(&mut watcher, &id, "stopped", long);

    // QEMU killed behind A-VM's back: crashed, with the exit in the audit.
    let vm = cli.call("vm.start", json!({"vm": "t"})).unwrap();
    let pid = vm["pid"].as_u64().unwrap();
    kill_process(pid);
    let crashed = wait_for(&mut watcher, &id, "crashed", long);
    println!("crash reason: {}", crashed["reason"]);
    assert_eq!(
        cli.call("vm.show", json!({"vm": "t"})).unwrap()["state"],
        "crashed"
    );
    let audit = audit_actions(&mut cli);
    for action in [
        "vm.start",
        "vm.pause",
        "vm.resume",
        "vm.shutdown",
        "vm.force_stop",
    ] {
        assert!(
            audit.contains(&(action.into(), true, "cli".into())),
            "{action}: {audit:?}"
        );
    }
    assert!(audit.contains(&("vm.crashed".into(), true, "avmd".into())));

    // A crashed VM can start again, and a stopped one can be deleted.
    cli.call("vm.start", json!({"vm": "t"})).unwrap();
    cli.call("vm.force_stop", json!({"vm": "t"})).unwrap();
    cli.call("vm.delete", json!({"vm": "t"})).unwrap();
    let runs = avmd.dir.root().join("vms");
    let left: Vec<_> = std::fs::read_dir(&runs)
        .map(|d| d.filter_map(Result::ok).map(|e| e.path()).collect())
        .unwrap_or_default();
    assert!(left.is_empty(), "socket directories left: {left:?}");
}

#[test]
#[ignore = "starts QEMU: set AVM_TEST_QEMU_DIR"]
fn a_killed_avmd_takes_its_vms_along() {
    let mut avmd = TestAvmd::start("orphan", Some(&qemu_dir()));
    let mut cli = avmd.client(ClientKind::Cli);
    let id = create_empty_vm(&mut cli, "t");
    let vm = cli.call("vm.start", json!({"vm": "t"})).unwrap();
    let pid = vm["pid"].as_u64().unwrap();
    drop(cli);

    // Kill avmd hard (no cleanup code runs) and start a new one.
    avmd.restart();
    wait_gone(pid, Duration::from_secs(10));
    let mut cli = avmd.client(ClientKind::Cli);
    let vm = cli.call("vm.show", json!({"vm": id})).unwrap();
    assert_eq!(vm["state"], "crashed", "crash recovery at startup");
    let audit = audit_actions(&mut cli);
    assert!(audit.contains(&("vm.mark_crashed".into(), true, "avmd".into())));
    // And it starts again under the new avmd.
    assert_eq!(
        cli.call("vm.start", json!({"vm": "t"})).unwrap()["state"],
        "running"
    );
    cli.call("vm.force_stop", json!({"vm": "t"})).unwrap();
}

#[test]
#[ignore = "boots Debian: set AVM_TEST_QEMU_DIR and AVM_TEST_IMAGE"]
fn guest_powers_off_on_the_power_button() {
    let qemu = qemu_dir();
    let image = PathBuf::from(
        std::env::var_os("AVM_TEST_IMAGE").expect("AVM_TEST_IMAGE must name the Debian image"),
    );
    let avmd = TestAvmd::start("debian", Some(&qemu));
    let mut cli = avmd.client(ClientKind::Cli);
    let mut watcher = avmd.client(ClientKind::Desktop);
    watcher.call("events.subscribe", Value::Null).unwrap();
    let vm = cli
        .call(
            "vm.create",
            json!({
                "name": "deb",
                "firmware": "uefi",
                "memory_mib": 1024,
                "vcpus": 2,
                "disk_size_bytes": 4 * common::GIB,
            }),
        )
        .unwrap();
    let id = vm["id"].as_str().unwrap().to_owned();
    // Replace the empty disk with an overlay of the cloud image: quicker
    // than a full copy. `vm.import` is tested in `media.rs`.
    let disk = PathBuf::from(vm["disks"][0]["path"].as_str().unwrap());
    std::fs::remove_file(&disk).unwrap();
    let qemu_img = qemu.join(if cfg!(windows) {
        "qemu-img.exe"
    } else {
        "qemu-img"
    });
    let status = Command::new(qemu_img)
        .args(["create", "-q", "-f", "qcow2", "-F", "qcow2", "-b"])
        .arg(&image)
        .arg(&disk)
        .status()
        .unwrap();
    assert!(status.success());

    let t0 = Instant::now();
    let vm = cli.call("vm.start", json!({"vm": "deb"})).unwrap();
    let pid = vm["pid"].as_u64().unwrap();
    // Wait for the login prompt on the serial console: systemd is up and
    // handles the power button from then on.
    let serial = avmd
        .dir
        .root()
        .join("data")
        .join("vms")
        .join(&id)
        .join("serial.log");
    let deadline = Instant::now() + Duration::from_secs(300);
    loop {
        let text =
            String::from_utf8_lossy(&std::fs::read(&serial).unwrap_or_default()).into_owned();
        if text.contains("login:") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "no login prompt; serial log:\n{text}"
        );
        std::thread::sleep(Duration::from_millis(500));
    }
    println!("boot to login prompt: {:.1}s", t0.elapsed().as_secs_f64());

    let t1 = Instant::now();
    cli.call("vm.shutdown", json!({"vm": "deb", "timeout_secs": 120}))
        .unwrap();
    let off = wait_for(&mut watcher, &id, "stopped", Duration::from_secs(150));
    println!("power-off took {:.1}s", t1.elapsed().as_secs_f64());
    assert_eq!(off["reason"], "the guest powered off", "{off}");
    wait_gone(pid, Duration::from_secs(10));
    assert!(image.is_file(), "the base image is untouched");
}
