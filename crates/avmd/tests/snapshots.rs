// SPDX-License-Identifier: Apache-2.0

//! Snapshots and clones through the real `avmd` with real QEMU (ADR-0035).
//!
//! Needs `AVM_TEST_QEMU_DIR` and `AVM_TEST_IMAGE` (the Debian cloud image,
//! only read); the Debian guest also needs `AVM_TEST_GUEST_TOOLS` (its
//! template is built offline) and the host's OpenSSH client.

mod common;

use std::path::{Path, PathBuf};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use avm_domain::ClientKind;
use avm_ipc::Client;
use common::{GIB, TestAvmd, wait_for_serial};
use serde_json::{Value, json};

fn env_path(name: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(name).unwrap_or_else(|| panic!("{name} must be set")))
}

/// Calls a slow method and prints how long it took.
fn timed(cli: &mut Client, method: &str, params: Value) -> Value {
    let started = Instant::now();
    let result = cli
        .call_with_timeout(method, params, Duration::from_secs(600))
        .unwrap_or_else(|e| panic!("{method}: {e}"));
    eprintln!(
        "{method} {{\"seconds\": {:.2}}}",
        started.elapsed().as_secs_f64()
    );
    result
}

fn wait_for(cli: &mut Client, method: &str, params: Value, done: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(600);
    loop {
        let v = cli.call(method, params.clone()).unwrap();
        if done(&v) {
            return v;
        }
        assert!(Instant::now() < deadline, "{method}: {v:#}");
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn start_ready(cli: &mut Client, vm: &str) {
    timed(cli, "vm.start", json!({"vm": vm}));
    timed(cli, "vm.wait_ready", json!({"vm": vm, "timeout_secs": 300}));
}

fn stop(cli: &mut Client, vm: &str) {
    cli.call(
        "vm.shutdown",
        json!({"vm": vm, "timeout_secs": 120, "force_after_timeout": true}),
    )
    .unwrap();
    wait_for(cli, "vm.show", json!({"vm": vm}), |v| {
        v["state"] == "stopped"
    });
}

/// Runs a shell script in the guest; returns its output, trimmed.
fn sh(cli: &mut Client, vm: &str, script: &str) -> String {
    let r = cli
        .call_with_timeout(
            "guest.exec",
            json!({"vm": vm, "program": script, "shell": "sh"}),
            Duration::from_secs(120),
        )
        .unwrap();
    let text = |s: &Value| {
        let bytes = avm_guest::encoding::base64_decode(s["base64"].as_str().unwrap()).unwrap();
        String::from_utf8_lossy(&bytes).trim().to_owned()
    };
    assert_eq!(r["exit_code"], 0, "{script}: {}", text(&r["stderr"]));
    text(&r["stdout"])
}

fn qemu_img(qemu: &Path, args: &[&str], image: &str) -> std::process::Output {
    std::process::Command::new(qemu.join(avm_qemu::executable_name("qemu-img")))
        .args(args)
        .arg(image)
        .output()
        .unwrap()
}

const VARIABLE: &str = "/sys/firmware/efi/efivars/AvmTest-7d3f2b1c-5a64-4e0b-9f3a-2c1d0e9f8a7b";

#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR, AVM_TEST_IMAGE, AVM_TEST_GUEST_TOOLS and ssh"]
fn a_debian_vm_goes_back_and_its_clone_runs_beside_it() {
    let qemu = env_path("AVM_TEST_QEMU_DIR");
    let avmd = TestAvmd::start_with_guest_tools("sn1", &qemu, &env_path("AVM_TEST_GUEST_TOOLS"));
    avmd.without_disk_floor();
    let mut cli = avmd.client(ClientKind::Cli);
    cli.call(
        "template.create",
        json!({"name": "deb", "image": env_path("AVM_TEST_IMAGE"), "firmware": "uefi",
               "offline": true}),
    )
    .unwrap();
    let t = wait_for(&mut cli, "template.show", json!({"template": "deb"}), |t| {
        t["state"] != "building"
    });
    assert_eq!(t["state"], "ready", "{t:#}");

    let vm = cli
        .call(
            "vm.create_from_template",
            json!({"name": "src", "template": "deb"}),
        )
        .unwrap();
    let disk = vm["disks"][0].clone();
    let size = disk["size_bytes"].as_u64().unwrap();
    start_ready(&mut cli, "src");
    sh(&mut cli, "src", "echo first > keep");
    let write = |value: &str| {
        format!(
            "sudo sh -c \"[ ! -e {VARIABLE} ] || chattr -i {VARIABLE}; \
             printf '\\007\\000\\000\\000{value}' > {VARIABLE}\" && sync"
        )
    };
    sh(&mut cli, "src", &write("one"));
    stop(&mut cli, "src");
    let saved = timed(
        &mut cli,
        "snapshot.create",
        json!({"vm": "src", "name": "before"}),
    );
    assert_eq!(saved["snapshots"][0]["state"], "ready");

    cli.call(
        "disk.resize",
        json!({"disk": disk["id"], "size_bytes": size + 2 * GIB}),
    )
    .unwrap();
    start_ready(&mut cli, "src");
    sh(&mut cli, "src", &format!("rm keep; {}", write("two")));
    let read = format!("cat {VARIABLE} | tail -c +5");
    assert_eq!(sh(&mut cli, "src", &read), "two");
    stop(&mut cli, "src");

    let back = timed(
        &mut cli,
        "snapshot.restore",
        json!({"vm": "src", "snapshot": "before", "snapshot_first": true}),
    );
    assert_eq!(back["snapshots"].as_array().unwrap().len(), 2);
    assert_eq!(back["disks"][0]["size_bytes"], size);
    start_ready(&mut cli, "src");
    assert_eq!(sh(&mut cli, "src", "cat keep"), "first");
    assert_eq!(sh(&mut cli, "src", &read), "one");
    let seen = sh(&mut cli, "src", "lsblk -bdno SIZE /dev/vda");
    assert_eq!(seen, size.to_string());
    stop(&mut cli, "src");

    let copy = timed(&mut cli, "vm.clone", json!({"vm": "src", "name": "copy"}));
    let path = copy["disks"][0]["path"].as_str().unwrap().to_owned();
    let bytes = std::fs::metadata(&path).unwrap().len();
    eprintln!("clone {{\"bytes\": {bytes}}}");
    assert!(bytes < GIB, "only the differences: {bytes}");
    let info: Value =
        serde_json::from_slice(&qemu_img(&qemu, &["info", "--output=json"], &path).stdout).unwrap();
    assert_eq!(info["full-backing-filename"], t["disk_path"]);
    assert!(info["snapshots"].is_null(), "{info:#}");

    // Both at once, and what one does the other does not see.
    start_ready(&mut cli, "src");
    start_ready(&mut cli, "copy");
    assert_eq!(sh(&mut cli, "copy", "cat keep"), "first");
    assert_eq!(sh(&mut cli, "copy", &read), "one");
    sh(&mut cli, "copy", "echo changed > keep; sync");
    sh(&mut cli, "src", "echo mine > other; sync");
    assert_eq!(sh(&mut cli, "src", "cat keep"), "first");
    assert_eq!(sh(&mut cli, "copy", "test ! -e other && echo gone"), "gone");
    stop(&mut cli, "copy");
    stop(&mut cli, "src");

    // The saved state is whole, too: deleting the older one leaves it alone.
    let auto = back["snapshots"][0]["name"].clone();
    timed(
        &mut cli,
        "snapshot.delete",
        json!({"vm": "src", "snapshot": "before"}),
    );
    timed(
        &mut cli,
        "snapshot.restore",
        json!({"vm": "src", "snapshot": auto}),
    );
    start_ready(&mut cli, "src");
    assert_eq!(sh(&mut cli, "src", &read), "two");
    assert_eq!(sh(&mut cli, "src", "test ! -e keep && echo gone"), "gone");
    stop(&mut cli, "src");

    cli.call("vm.delete", json!({"vm": "src"})).unwrap();
    assert!(
        cli.call("template.delete", json!({"template": "deb"}))
            .is_err(),
        "the copy needs the template"
    );
    start_ready(&mut cli, "copy");
    assert_eq!(sh(&mut cli, "copy", "cat keep"), "changed");
}

/// Files below the data directory that belong to VMs.
fn files(avmd: &TestAvmd) -> (usize, usize) {
    let count = |dir: PathBuf| std::fs::read_dir(dir).unwrap().count();
    (count(avmd.disks_dir()), count(avmd.data_dir().join("vms")))
}

fn wait_for_files(avmd: &TestAvmd, want: (usize, usize)) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while files(avmd) != want {
        assert!(Instant::now() < deadline, "the half copy is still there");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn import(cli: &mut Client) -> Value {
    timed(
        cli,
        "vm.import",
        json!({"name": "v", "image": env_path("AVM_TEST_IMAGE"), "firmware": "bios"}),
    )
}

#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR and AVM_TEST_IMAGE"]
fn a_killed_avmd_leaves_no_half_clone() {
    let qemu = env_path("AVM_TEST_QEMU_DIR");
    let mut avmd = TestAvmd::start("sn2", Some(&qemu));
    avmd.without_disk_floor();
    import(&mut avmd.client(ClientKind::Cli));
    let before = files(&avmd);

    // A client that goes away cancels the copy.
    let mut gone = avmd.client(ClientKind::Cli);
    let clone = json!({"vm": "v", "name": "c"});
    let stopped = gone.call_streaming_while(
        "vm.clone",
        clone.clone(),
        Duration::from_secs(60),
        &mut |_| false,
    );
    assert!(stopped.is_err());
    drop(gone);
    wait_for_files(&avmd, before);

    // And so does the end of `avmd`.
    let mut busy = avmd.client(ClientKind::Cli);
    let (tx, rx) = channel();
    let copying = std::thread::spawn({
        let clone = clone.clone();
        move || {
            busy.call_streaming("vm.clone", clone, Duration::from_secs(60), &mut |n| {
                if n.params["percent"].as_f64() > Some(0.0) {
                    let _ = tx.send(());
                }
            })
        }
    });
    rx.recv_timeout(Duration::from_secs(60)).unwrap();
    assert_ne!(files(&avmd), before);
    avmd.restart();
    assert!(copying.join().unwrap().is_err(), "the copy was too fast");
    // Windows keeps files of a killed process for a moment, so `avmd` may
    // need more than one try.
    wait_for_files(&avmd, before);
    let mut cli = avmd.client(ClientKind::Cli);
    let copy = timed(&mut cli, "vm.clone", clone);
    assert_eq!(copy["state"], "stopped");
}

/// `avmd` is killed at different moments of each snapshot operation. Every
/// time, the next one has a VM that is whole or can go back.
#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR and AVM_TEST_IMAGE"]
fn a_killed_avmd_leaves_a_usable_vm() {
    let qemu = env_path("AVM_TEST_QEMU_DIR");
    let mut avmd = TestAvmd::start("sn3", Some(&qemu));
    let vm = import(&mut avmd.client(ClientKind::Cli));
    let disk = vm["disks"][0]["path"].as_str().unwrap().to_owned();
    timed(
        &mut avmd.client(ClientKind::Cli),
        "snapshot.create",
        json!({"vm": "v", "name": "base"}),
    );
    let mut interrupted = 0;
    for round in 0..18 {
        let delay = Duration::from_millis([0, 15, 30, 60, 120, 250][round / 3]);
        let (method, params) = match round % 3 {
            0 => ("snapshot.create", json!({"vm": "v", "name": "x"})),
            1 => ("snapshot.restore", json!({"vm": "v", "snapshot": "base"})),
            _ => ("snapshot.delete", json!({"vm": "v", "snapshot": "x"})),
        };
        let mut busy = avmd.client(ClientKind::Cli);
        let call = std::thread::spawn(move || {
            busy.call_with_timeout(method, params, Duration::from_secs(60))
        });
        std::thread::sleep(delay);
        avmd.restart();
        interrupted += u32::from(call.join().unwrap().is_err());
        let mut cli = avmd.client(ClientKind::Cli);
        // Unfinished snapshots go by themselves.
        let vm = wait_for(&mut cli, "vm.show", json!({"vm": "v"}), |v| {
            v["snapshots"]
                .as_array()
                .unwrap()
                .iter()
                .all(|s| s["state"] == "ready")
        });
        if vm["restoring"].is_string() {
            eprintln!("round {round}: going back was interrupted");
            assert!(cli.call("vm.start", json!({"vm": "v"})).is_err());
            timed(
                &mut cli,
                "snapshot.restore",
                json!({"vm": "v", "snapshot": "base"}),
            );
        }
        // Round 2 mod 3 expects `x`; a lost creation left none.
        if round % 3 == 0 && vm["snapshots"].as_array().unwrap().len() == 1 {
            cli.call("snapshot.create", json!({"vm": "v", "name": "x"}))
                .unwrap();
        }
        if round % 3 == 2 && vm["snapshots"].as_array().unwrap().len() == 2 {
            cli.call("snapshot.delete", json!({"vm": "v", "snapshot": "x"}))
                .unwrap();
        }
        let check = qemu_img(&qemu, &["check", "-q"], &disk);
        // 3: clusters that are only wasted.
        assert!(
            matches!(check.status.code(), Some(0 | 3)),
            "round {round}: {}{}",
            String::from_utf8_lossy(&check.stdout),
            String::from_utf8_lossy(&check.stderr)
        );
    }
    eprintln!("interrupted {{\"calls\": {interrupted}}}");
    assert!(interrupted > 3, "nothing was interrupted");
    let mut cli = avmd.client(ClientKind::Cli);
    cli.call("vm.start", json!({"vm": "v"})).unwrap();
    wait_for_serial(
        &avmd,
        vm["id"].as_str().unwrap(),
        "login:",
        Duration::from_secs(180),
    );
}
