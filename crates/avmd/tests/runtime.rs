// SPDX-License-Identifier: Apache-2.0

//! The runtime manager and `doctor` through a real `avmd` (Phase 1 slice 7,
//! ADR-0018). Without QEMU: a tampered managed runtime is refused before
//! anything in it runs. With QEMU (`--ignored`): selecting a runtime by
//! path, keeping the selection across a restart, using it for `qemu-img`,
//! and a `doctor` report that passes. `runtime_install_on_windows`
//! (`--ignored`, ADR-0032) installs the pinned runtime for real.

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use avm_domain::ClientKind;
use avm_ipc::protocol::codes;
use common::{GIB, TestAvmd, rpc_code};
use serde_json::{Value, json};

/// A managed runtime root with a runtime whose files do not match the
/// manifest, and an unknown directory. Nothing in it can run: the "binaries"
/// are text files, so a test fails loudly if A-VM ever executes them.
fn tampered_root(base: &Path) -> PathBuf {
    let root = base.join("runtime-root");
    let tampered = root.join("qemu-11.1.0");
    std::fs::create_dir_all(&tampered).unwrap();
    std::fs::create_dir_all(root.join("qemu-unknown")).unwrap();
    for exe in ["qemu-system-x86_64", "qemu-img"] {
        let name = format!("{exe}{}", std::env::consts::EXE_SUFFIX);
        std::fs::write(tampered.join(name), b"not the pinned binary").unwrap();
    }
    root
}

/// Removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("avmd-t-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn find<'a>(list: &'a Value, name: &str) -> &'a Value {
    list["runtimes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == name)
        .unwrap_or_else(|| panic!("{name} not in {list:#}"))
}

fn check<'a>(report: &'a Value, name: &str) -> &'a Value {
    report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == name)
        .unwrap_or_else(|| panic!("no check {name} in {report:#}"))
}

#[test]
fn tampered_runtime_is_refused_through_avmd() {
    let scratch = Scratch::new("rt-tamper");
    let root = tampered_root(&scratch.0);
    let avmd = TestAvmd::start_searching("rt-tamper", &root, None);
    let mut c = avmd.client(ClientKind::Cli);

    let list = c.call("runtime.list", Value::Null).unwrap();
    assert_eq!(list["runtimes"].as_array().unwrap().len(), 2, "{list:#}");
    assert_eq!(list["override_dir"], Value::Null);
    // Two runtimes in the managed root and none selected: no automatic choice.
    assert!(
        list["active_problem"]
            .as_str()
            .unwrap()
            .contains("avm runtime select"),
        "{list:#}"
    );
    assert!(find(&list, "qemu-unknown")["problem"].is_string());

    // Refused: on Windows the code set does not match the manifest, on
    // Linux there is no manifest entry for this name at all.
    let refused = c.call("runtime.select", json!({ "runtime": "qemu-11.1.0" }));
    assert_eq!(rpc_code(refused), codes::OPERATION_FAILED);
    let v = c
        .call("runtime.verify", json!({ "runtime": "qemu-11.1.0" }))
        .unwrap();
    assert_eq!(v["ok"], false, "{v:#}");
    assert!(v["problem"].is_string());
    let list = c.call("runtime.list", Value::Null).unwrap();
    assert_eq!(find(&list, "qemu-11.1.0")["selected"], false);
    assert_eq!(
        find(&list, "qemu-11.1.0")["id"],
        Value::Null,
        "not recorded"
    );

    assert_eq!(
        rpc_code(c.call("runtime.rollback", Value::Null)),
        codes::INVALID_STATE
    );
    assert_eq!(
        rpc_code(c.call("runtime.select", json!({ "runtime": "rel/qemu" }))),
        codes::INVALID_PARAMS
    );
    assert_eq!(
        rpc_code(c.call("runtime.select", json!({ "runtime": "nope" }))),
        codes::NOT_FOUND
    );

    let report = c.call("doctor", Value::Null).unwrap();
    assert_eq!(report["ok"], false, "{report:#}");
    assert_eq!(check(&report, "runtime")["status"], "error");
    assert_eq!(check(&report, "accelerator")["status"], "skipped");
    assert_eq!(check(&report, "data")["status"], "ok");

    let audit = c.call("audit.list", json!({ "limit": 10 })).unwrap();
    let selects: Vec<_> = audit
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["action"] == "runtime.select")
        .collect();
    assert_eq!(selects.len(), 3, "{audit:#}");
    assert!(
        selects
            .iter()
            .all(|e| e["ok"] == false && e["client"] == "cli")
    );
}

/// Needs `AVM_TEST_QEMU_DIR`. The real runtime is selected by its path,
/// which lies outside the scratch managed root, so A-VM treats it as
/// unmanaged here; the manifest check of a real managed runtime is covered
/// by `avm runtime verify` in the manual checks (ADR-0018).
#[test]
#[ignore = "needs a QEMU runtime (AVM_TEST_QEMU_DIR)"]
fn selects_a_runtime_and_keeps_it_across_restarts() {
    let qemu = PathBuf::from(std::env::var_os("AVM_TEST_QEMU_DIR").expect("AVM_TEST_QEMU_DIR"));
    let scratch = Scratch::new("rt-select");
    let root = tampered_root(&scratch.0);
    let mut avmd = TestAvmd::start_searching("rt-select", &root, None);
    let mut c = avmd.client(ClientKind::Cli);

    let qemu_text = qemu.to_str().unwrap();
    let list = c
        .call("runtime.select", json!({ "runtime": qemu_text }))
        .unwrap();
    let name = qemu.file_name().unwrap().to_str().unwrap();
    let selected = list["runtimes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["dir"] == qemu_text)
        .unwrap_or_else(|| panic!("{list:#}"));
    assert_eq!(
        (
            &selected["selected"],
            &selected["active"],
            &selected["name"]
        ),
        (&json!(true), &json!(true), &json!(name))
    );
    assert!(selected["version"].is_string());
    assert_eq!(list["active_problem"], Value::Null);

    // A tampered runtime is refused and the selection stays.
    assert_eq!(
        rpc_code(c.call(
            "runtime.select",
            json!({ "runtime": root.join("qemu-11.1.0") })
        )),
        codes::OPERATION_FAILED
    );

    // The selection survives a restart, and qemu-img comes from it.
    drop(c);
    avmd.restart();
    let mut c = avmd.client(ClientKind::Cli);
    let list = c.call("runtime.list", Value::Null).unwrap();
    let active: Vec<_> = list["runtimes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["active"] == true)
        .collect();
    assert_eq!(active.len(), 1, "{list:#}");
    assert_eq!(active[0]["dir"], qemu_text);
    assert_eq!(active[0]["selected"], true);
    let vm = c
        .call("vm.create", json!({ "name": "rt", "disk_size_bytes": GIB }))
        .unwrap();
    assert_eq!(vm["disks"].as_array().unwrap().len(), 1, "{vm:#}");

    let v = c.call("runtime.verify", Value::Null).unwrap();
    assert_eq!(v["ok"], true, "{v:#}");

    let report = c.call("doctor", Value::Null).unwrap();
    assert_eq!(report["ok"], true, "{report:#}");
    assert_eq!(check(&report, "accelerator")["status"], "ok", "{report:#}");
    assert!(
        check(&report, "runtime")["summary"]
            .as_str()
            .unwrap()
            .contains("chosen by: selected"),
        "{report:#}"
    );
    c.call("vm.delete", json!({ "vm": "rt" })).unwrap();
}

/// The real install (ADR-0032): the pinned installer downloaded with the
/// system `curl.exe` (or, with `AVM_TEST_RUNTIME_INSTALLER`, a local copy
/// placed where an earlier attempt would have left it), checked, run as
/// the user without elevation into a scratch managed root, and the tree
/// verified, recorded and then selected.
#[test]
#[ignore = "downloads (about 200 MB) and installs the pinned QEMU for Windows; Windows only"]
fn runtime_install_on_windows() {
    if !cfg!(windows) {
        eprintln!("skipped: A-VM installs QEMU only on Windows hosts");
        return;
    }
    let scratch = Scratch::new("rti");
    let root = scratch.0.join("runtime-root");
    std::fs::create_dir_all(&root).unwrap();
    let avmd = TestAvmd::start_searching("rti", &root, None);
    let mut cli = avmd.client(ClientKind::Cli);

    let list = cli.call("runtime.list", json!({})).unwrap();
    let entry = list["installable"][0].clone();
    let id = entry["id"]
        .as_str()
        .expect("an installable runtime")
        .to_owned();
    let seeded = std::env::var_os("AVM_TEST_RUNTIME_INSTALLER").map(PathBuf::from);
    if let Some(local) = &seeded {
        let url = entry["source_url"].as_str().unwrap();
        let name = url.rsplit('/').next().unwrap();
        let dir = avmd.data_dir().join("downloads").join(&id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::copy(local, dir.join(name)).unwrap();
    }

    let mut phases: Vec<String> = Vec::new();
    let mut last_bytes = 0;
    let started = std::time::Instant::now();
    let done = cli
        .call_streaming(
            "runtime.install",
            json!({}),
            Duration::from_secs(1800),
            &mut |n| {
                assert_eq!(n.method, "runtime.progress");
                let phase = n.params["phase"].as_str().unwrap().to_owned();
                if let Some(b) = n.params["bytes"].as_u64() {
                    assert!(b >= last_bytes, "progress goes forward");
                    last_bytes = b;
                }
                if phases.last() != Some(&phase) {
                    phases.push(phase);
                }
            },
        )
        .unwrap();
    eprintln!(
        "runtime-install {{\"seconds\": {:.1}, \"downloaded\": {}, \"phases\": {phases:?}}}",
        started.elapsed().as_secs_f64(),
        done["downloaded"]
    );
    let expected: &[&str] = if seeded.is_some() {
        &["verify", "install", "check"]
    } else {
        &["download", "verify", "install", "check"]
    };
    assert_eq!(phases, expected);
    assert_eq!(done["downloaded"], seeded.is_none());
    assert_eq!(done["manifest_id"], id.as_str());
    assert_eq!(done["facts"]["managed"], true);
    let dir = PathBuf::from(done["dir"].as_str().unwrap());
    assert_eq!(dir, root.join(entry["install_dir_name"].as_str().unwrap()));
    assert!(dir.join("qemu-system-x86_64.exe").is_file());

    // Recorded, not selected; nothing left to install; selecting it works.
    let list = cli.call("runtime.list", json!({})).unwrap();
    assert_eq!(list["installable"], json!([]));
    let view = find(&list, entry["install_dir_name"].as_str().unwrap());
    assert!(
        view["id"].is_string() && view["selected"] == false,
        "{view}"
    );
    let list = cli
        .call("runtime.select", json!({"runtime": dir.to_string_lossy()}))
        .unwrap();
    assert_eq!(
        find(&list, entry["install_dir_name"].as_str().unwrap())["selected"],
        true
    );
    // A second install finds the directory and stops before downloading.
    assert_eq!(
        rpc_code(cli.call("runtime.install", json!({}))),
        codes::CONFLICT
    );
}
