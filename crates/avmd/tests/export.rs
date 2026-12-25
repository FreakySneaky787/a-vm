// SPDX-License-Identifier: Apache-2.0

//! `vm.export` through the real `avmd` with real QEMU (ADR-0039).
//!
//! Needs `AVM_TEST_QEMU_DIR`, `AVM_TEST_IMAGE` (the Debian cloud image, only
//! read), `AVM_TEST_GUEST_TOOLS` and the host's OpenSSH client.

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use avm_domain::ClientKind;
use avm_ipc::Client;
use common::{TestAvmd, wait_for_serial};
use serde_json::{Value, json};

fn env_path(name: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(name).unwrap_or_else(|| panic!("{name} must be set")))
}

fn timed(cli: &mut Client, method: &str, params: Value) -> Value {
    let started = Instant::now();
    let result = cli
        .call_with_timeout(method, params, Duration::from_secs(600))
        .unwrap_or_else(|e| panic!("{method}: {e}"));
    eprintln!("{method} {:.1} s", started.elapsed().as_secs_f64());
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

fn qemu_img(qemu: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new(qemu.join("qemu-img"))
        .args(args)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        out.status.success(),
        "{args:?}: {text} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    text
}

/// A Debian VM from a template is exported in every format. Each file
/// stands alone and holds what the VM's disk holds; a VM imported from the
/// `vhdx` starts, without the first one's UEFI variables.
#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR, AVM_TEST_IMAGE and AVM_TEST_GUEST_TOOLS"]
fn an_exported_vm_stands_alone_and_starts_elsewhere() {
    let qemu = env_path("AVM_TEST_QEMU_DIR");
    let avmd = TestAvmd::start_with_guest_tools("vx1", &qemu, &env_path("AVM_TEST_GUEST_TOOLS"));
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
    timed(&mut cli, "vm.start", json!({"vm": "src"}));
    timed(
        &mut cli,
        "vm.wait_ready",
        json!({"vm": "src", "timeout_secs": 300}),
    );
    let wrote = cli
        .call_streaming(
            "guest.exec",
            json!({"vm": "src", "program": "sh", "args": ["-c", "echo mine > keep; sync"]}),
            Duration::from_secs(120),
            &mut |_| {},
        )
        .unwrap();
    assert_eq!(wrote["exit_code"], 0, "{wrote:#}");
    stop(&mut cli, "src");
    timed(
        &mut cli,
        "snapshot.create",
        json!({"vm": "src", "name": "old"}),
    );

    let out = avmd.data_dir().parent().unwrap().join("exports");
    std::fs::create_dir(&out).unwrap();
    let count = || std::fs::read_dir(&out).unwrap().count();
    let source = vm["disks"][0]["path"].as_str().unwrap();

    // A client that goes away cancels the export.
    let mut gone = avmd.client(ClientKind::Cli);
    let stopped = gone.call_streaming_while(
        "vm.export",
        json!({"vm": "src", "path": out.join("gone.qcow2")}),
        Duration::from_secs(60),
        &mut |_| false,
    );
    assert!(stopped.is_err());
    drop(gone);
    // Until avmd noticed, the VM is still held.
    wait_for(&mut cli, "version", Value::Null, |v| v["active"] == 0);
    assert_eq!(count(), 0, "a part file was left behind");

    for format in ["qcow2", "vmdk", "vhdx"] {
        let file = out.join(format!("src.{format}"));
        let path = file.to_str().unwrap();
        let done = timed(&mut cli, "vm.export", json!({"vm": "src", "path": path}));
        eprintln!(
            "{format} {} MiB",
            done["file_bytes"].as_u64().unwrap() >> 20
        );
        assert_eq!(
            (&done["format"], &done["firmware"]),
            (&json!(format), &json!("uefi"))
        );
        let info: Value =
            serde_json::from_str(&qemu_img(&qemu, &["info", "--output=json", path])).unwrap();
        assert_eq!(info["format"], format);
        assert_eq!(info["virtual-size"], done["size_bytes"]);
        assert!(info["backing-filename"].is_null(), "{info:#}");
        assert!(info["snapshots"].is_null(), "{info:#}");
        // Fails when a byte differs.
        qemu_img(
            &qemu,
            &["compare", "-f", "qcow2", "-F", format, source, path],
        );
    }
    assert_eq!(count(), 3);

    // Neither the VM nor its template is needed any more.
    cli.call("vm.delete", json!({"vm": "src"})).unwrap();
    cli.call("template.delete", json!({"template": "deb"}))
        .unwrap();
    let back = timed(
        &mut cli,
        "vm.import",
        json!({"name": "back", "image": out.join("src.vhdx"), "firmware": "uefi"}),
    );
    timed(&mut cli, "vm.start", json!({"vm": "back"}));
    let id = back["id"].as_str().unwrap();
    wait_for_serial(&avmd, id, "login:", Duration::from_secs(180));
    stop(&mut cli, "back");
}
