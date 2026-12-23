// SPDX-License-Identifier: Apache-2.0

//! End-to-end tests of the VM, disk and audit methods against the real
//! `avmd` binary (Phase 1 slice 4). The `#[ignore]` test needs a QEMU
//! runtime (`AVM_TEST_QEMU_DIR`) for real `qemu-img` calls.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use avm_domain::ClientKind;
use avm_ipc::ClientError;
use avm_ipc::protocol::codes;
use common::{GIB, TestAvmd, rpc_code};
use serde_json::{Value, json};

#[test]
fn vm_definitions_round_trip_without_qemu() {
    let avmd = TestAvmd::start("defs", None);
    let mut mcp = avmd.client(ClientKind::Mcp);

    let vm = mcp
        .call(
            "vm.create",
            json!({"name": "t", "guest_os": "windows11", "memory_mib": 4096}),
        )
        .unwrap();
    assert_eq!(vm["state"], "stopped");
    assert_eq!(vm["config"]["firmware"], "uefi_secure_boot_tpm");
    assert_eq!(vm["config"]["memory_mib"], 4096);
    assert_eq!(vm["not_ready"][0]["field"], "boot", "no disk yet");
    let id = vm["id"].as_str().unwrap().to_owned();

    let list = mcp.call("vm.list", Value::Null).unwrap();
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["name"], "t");
    assert_eq!(mcp.call("vm.show", json!({"vm": id})).unwrap()["id"], id);

    let edited = mcp
        .call(
            "vm.edit",
            json!({"vm": "t", "changes": {"name": "t2", "vcpus": 6, "network": {"mode": "none"}}}),
        )
        .unwrap();
    assert_eq!(edited["config"]["name"], "t2");
    assert_eq!(edited["config"]["vcpus"], 6);
    assert_eq!(edited["config"]["network"]["mode"], "none");

    // Errors carry stable codes; validation findings are listed per field.
    assert_eq!(
        rpc_code(mcp.call("vm.show", json!({"vm": "t"}))),
        codes::NOT_FOUND
    );
    assert_eq!(
        rpc_code(mcp.call("vm.create", json!({"name": "t2"}))),
        codes::CONFLICT
    );
    match mcp.call("vm.edit", json!({"vm": "t2", "changes": {"vcpus": 0}})) {
        Err(ClientError::Rpc(e)) => {
            assert_eq!(e.code, codes::INVALID_PARAMS);
            assert_eq!(e.data.unwrap()["issues"][0]["field"], "vcpus");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        rpc_code(mcp.call(
            "vm.edit",
            json!({"vm": "t2", "changes": {"system_disk": null}})
        )),
        codes::INVALID_PARAMS,
        "disks are not editable through vm.edit"
    );
    // Creating a disk needs qemu-img, which this avmd cannot find.
    assert_eq!(
        rpc_code(mcp.call("disk.create", json!({"size_bytes": GIB}))),
        codes::OPERATION_FAILED
    );

    let deleted = mcp.call("vm.delete", json!({"vm": "t2"})).unwrap();
    assert_eq!(deleted["id"], id);
    assert_eq!(mcp.call("vm.list", Value::Null).unwrap(), json!([]));

    // The audit log names the client kind from the handshake (the user
    // enabled MCP first).
    let audit = mcp.call("audit.list", json!({"limit": 20})).unwrap();
    let events: Vec<(String, String, bool)> = audit
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .filter(|e| e["action"] != "mcp.enable")
        .map(|e| {
            (
                e["action"].as_str().unwrap().to_owned(),
                e["client"].as_str().unwrap().to_owned(),
                e["ok"].as_bool().unwrap(),
            )
        })
        .collect();
    let expected = [
        ("vm.create", true),
        ("vm.edit", true),
        ("vm.create", false),
        ("vm.edit", false),
        ("disk.create", false),
        ("vm.delete", true),
    ];
    assert_eq!(events.len(), expected.len(), "{events:?}");
    for ((action, client, ok), (want_action, want_ok)) in events.iter().zip(expected) {
        assert_eq!((action.as_str(), *ok), (want_action, want_ok));
        assert_eq!(client, "mcp");
    }
    assert!(
        std::fs::read_dir(avmd.disks_dir())
            .unwrap()
            .next()
            .is_none(),
        "no disk files"
    );
}

#[test]
fn data_survives_an_avmd_restart() {
    let mut avmd = TestAvmd::start("restart", None);
    let created = avmd
        .client(ClientKind::Cli)
        .call("vm.create", json!({"name": "keep"}))
        .unwrap();
    avmd.restart();
    let mut cli = avmd.client(ClientKind::Cli);
    let list = cli.call("vm.list", Value::Null).unwrap();
    assert_eq!(list[0]["id"], created["id"]);
    assert_eq!(
        list[0]["state"], "stopped",
        "a stopped VM is not marked crashed"
    );
}

fn virtual_size(qemu_dir: &Path, image: &Path) -> u64 {
    let img = qemu_dir.join(format!("qemu-img{}", std::env::consts::EXE_SUFFIX));
    let out = Command::new(img)
        .args(["info", "--output=json", "-f", "qcow2"])
        .arg(image)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let info: Value = serde_json::from_slice(&out.stdout).unwrap();
    info["virtual-size"].as_u64().unwrap()
}

/// `avm vm create --name t --disk 20G` and `delete` round trip with real
/// `qemu-img` (slice 4 "done when").
#[test]
#[ignore = "needs a QEMU runtime: set AVM_TEST_QEMU_DIR"]
fn disks_with_real_qemu_img() {
    let qemu_dir = PathBuf::from(
        std::env::var_os("AVM_TEST_QEMU_DIR").expect("AVM_TEST_QEMU_DIR must be set"),
    );
    let avmd = TestAvmd::start("qemu", Some(&qemu_dir));
    let mut cli = avmd.client(ClientKind::Cli);

    let vm = cli
        .call(
            "vm.create",
            json!({"name": "t", "disk_size_bytes": 20 * GIB}),
        )
        .unwrap();
    let disk = &vm["disks"][0];
    let path = PathBuf::from(disk["path"].as_str().unwrap());
    assert!(path.starts_with(avmd.disks_dir()), "{}", path.display());
    assert_eq!(virtual_size(&qemu_dir, &path), 20 * GIB);
    assert!(
        std::fs::metadata(&path).unwrap().len() < 10 << 20,
        "qcow2 is sparse"
    );
    let disk_id = disk["id"].as_str().unwrap().to_owned();

    let grown = cli
        .call(
            "disk.resize",
            json!({"disk": &disk_id[..8], "size_bytes": 30 * GIB}),
        )
        .unwrap();
    assert_eq!(grown["size_bytes"], 30 * GIB);
    assert_eq!(virtual_size(&qemu_dir, &path), 30 * GIB);
    assert_eq!(
        rpc_code(cli.call(
            "disk.resize",
            json!({"disk": disk_id, "size_bytes": 10 * GIB})
        )),
        codes::INVALID_PARAMS,
        "shrinking is refused"
    );

    // A second disk, detached, then attached to a new VM.
    let spare = cli.call("disk.create", json!({"size_bytes": GIB})).unwrap();
    let spare_id = spare["id"].as_str().unwrap().to_owned();
    let spare_path = PathBuf::from(spare["path"].as_str().unwrap());
    assert_eq!(virtual_size(&qemu_dir, &spare_path), GIB);
    cli.call("vm.create", json!({"name": "u"})).unwrap();
    let u = cli
        .call(
            "disk.attach",
            json!({"disk": spare_id, "vm": "u", "bus": "sata"}),
        )
        .unwrap();
    assert_eq!(u["config"]["system_disk"]["bus"], "sata");

    // Delete t with its disk; delete u but keep its disk.
    let deleted = cli.call("vm.delete", json!({"vm": "t"})).unwrap();
    assert_eq!(deleted["deleted_disks"][0], disk_id);
    assert!(!path.exists(), "disk file removed with its VM");
    cli.call("vm.delete", json!({"vm": "u", "keep_disks": true}))
        .unwrap();
    assert!(spare_path.exists(), "kept disk stays");
    cli.call("disk.delete", json!({"disk": spare_id})).unwrap();
    assert!(!spare_path.exists());
    assert!(
        std::fs::read_dir(avmd.disks_dir())
            .unwrap()
            .next()
            .is_none(),
        "no disk files left"
    );

    let audit = cli.call("audit.list", Value::Null).unwrap();
    let ok_actions: Vec<&str> = audit
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["ok"] == true)
        .map(|e| e["action"].as_str().unwrap())
        .collect();
    for action in [
        "vm.create",
        "disk.resize",
        "disk.create",
        "disk.attach",
        "vm.delete",
        "disk.delete",
    ] {
        assert!(ok_actions.contains(&action), "{action} in {ok_actions:?}");
    }
}

#[test]
fn a_problem_report_comes_over_the_socket() {
    let avmd = TestAvmd::start("rep", None);
    let mut cli = avmd.client(ClientKind::Cli);
    cli.call(
        "vm.create",
        json!({"name": "customer", "guest_os": "linux"}),
    )
    .unwrap();
    std::fs::write(
        avmd.dir.log(),
        "avmd[1]: connection 1 (cli 0.1.0) closed\navmd[1]: no VM named \"old-customer\"\n",
    )
    .unwrap();
    std::fs::write(
        avmd.dir.root().join("avm-desktop.log"),
        "panicked at x.rs\n",
    )
    .unwrap();
    let audited = |cli: &mut avm_ipc::Client| cli.call("audit.list", json!({})).unwrap();
    let before = audited(&mut cli);
    let report = cli
        .call("support.report", json!({"vm": "customer"}))
        .unwrap();
    let text = report["text"].as_str().unwrap();
    for part in [
        "protocol 1.",
        "logical CPUs",
        "About vm-1",
        "panicked at x.rs",
        "avmd[1]: no VM named \"<name>\"\n",
    ] {
        assert!(text.contains(part), "{part:?} is not in:\n{text}");
    }
    assert!(!text.contains("customer"), "{text}");
    assert!(!text.contains("closed"), "{text}");
    let home = std::env::var("USERPROFILE")
        .or(std::env::var("HOME"))
        .unwrap();
    assert!(!text.contains(&home), "{text}");
    assert_eq!(audited(&mut cli), before);

    let unknown = cli.call("support.report", json!({"vm": "nope"}));
    assert_eq!(rpc_code(unknown), codes::NOT_FOUND);
    let mut mcp = avmd.client(ClientKind::Mcp);
    let refused = mcp.call("support.report", json!({}));
    assert_eq!(rpc_code(refused), codes::NOT_ALLOWED);
}
