// SPDX-License-Identifier: Apache-2.0

//! ISO templates through `avmd` with real QEMU (ADR-0034, slice 1): a
//! tiny BIOS-bootable ISO that prints a line on COM1 becomes a template,
//! a VM from it is ready on that line, and a suite checks it with serial,
//! keys and screenshot steps. Needs `AVM_TEST_QEMU_DIR`; no download.

mod common;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use avm_domain::ClientKind;
use avm_ipc::Client;
use common::{BOOT_DISK_MESSAGE, BOOT_ISO_MESSAGE, TestAvmd, boot_iso, installer_iso};
use serde_json::{Value, json};

fn env_path(name: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(name).unwrap_or_else(|| panic!("{name} must be set")))
}

/// Waits until the template is no longer building; it must be ready.
fn wait_built(cli: &mut Client, id: &Value) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10 * 60);
    loop {
        let t = cli
            .call("template.show", json!({ "template": id }))
            .unwrap();
        if t["state"] != "building" {
            assert_eq!(t["state"], "ready", "{t:#}");
            return t;
        }
        assert!(Instant::now() < deadline, "the probe boot took too long");
        std::thread::sleep(Duration::from_millis(500));
    }
}

#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR"]
fn an_iso_template_runs_boot_checks() {
    let qemu = env_path("AVM_TEST_QEMU_DIR");
    let avmd = TestAvmd::start("liv", Some(&qemu));
    avmd.without_disk_floor();
    let mut cli = avmd.client(ClientKind::Cli);

    // A path with a space, as users' ISOs have.
    let src = std::env::temp_dir().join(format!("avm-liv-{}", std::process::id()));
    std::fs::create_dir_all(&src).unwrap();
    let iso = src.join("boot test.iso");
    std::fs::write(&iso, boot_iso()).unwrap();

    let started = Instant::now();
    let created = cli
        .call(
            "template.create",
            json!({"name": "bootiso", "guest_os": "linux", "iso": iso,
                   "firmware": "bios", "ready_text": BOOT_ISO_MESSAGE}),
        )
        .unwrap();
    let t = wait_built(&mut cli, &created["id"]);
    eprintln!(
        "iso-template {{\"seconds\": {:.1}}}",
        started.elapsed().as_secs_f64()
    );
    assert_eq!(t["kind"], "live_iso");
    let sha = t["iso_sha256"].as_str().expect("iso_sha256").to_owned();
    assert_eq!(sha.len(), 64);
    // The ISO is only read.
    assert_eq!(std::fs::read(&iso).unwrap(), boot_iso());

    // A VM from it is ready on the serial line.
    let vm = cli
        .call(
            "vm.create_from_template",
            json!({"name": "live", "template": "bootiso"}),
        )
        .unwrap();
    assert_eq!(vm["config"]["boot"], "cdrom", "{vm:#}");
    cli.call("vm.start", json!({ "vm": "live" })).unwrap();
    let ready = cli
        .call("vm.wait_ready", json!({"vm": "live", "timeout_secs": 120}))
        .unwrap();
    assert!(ready.get("ssh_port").is_none(), "{ready:#}");
    let shown = cli.call("vm.show", json!({ "vm": "live" })).unwrap();
    assert_eq!(shown["live_iso"]["readiness"]["ready"], true, "{shown:#}");
    cli.call("vm.force_stop", json!({ "vm": "live" })).unwrap();

    // A suite checks it with serial, keys and screenshot steps.
    let suite = format!(
        "schema: 2\nname: boot\ntargets: [{{template: bootiso, name: iso}}]\nsteps:\n  \
         - serial: {BOOT_ISO_MESSAGE}\n    timeout_secs: 120\n  \
         - keys: [ret]\n    when_still: true\n    timeout_secs: 60\n  \
         - screenshot: screen\n"
    );
    let r = cli
        .call_streaming(
            "test.run",
            json!({"yaml": suite, "wait": true}),
            Duration::from_secs(10 * 60),
            &mut |_| {},
        )
        .unwrap();
    assert_eq!(r["state"], "passed", "{r:#}");
    let dir = PathBuf::from(r["dir"].as_str().unwrap()).join("artifacts");
    let target = std::fs::read_dir(&dir)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let png = std::fs::read(target.join("screenshot-screen.png")).unwrap();
    assert!(png.starts_with(b"\x89PNG"), "a PNG screenshot");
    let serial = std::fs::read_to_string(target.join("serial.log")).unwrap();
    assert!(serial.contains(BOOT_ISO_MESSAGE), "{serial}");
    let report: Value = serde_json::from_str(
        &std::fs::read_to_string(r["report"].as_str().expect("report")).unwrap(),
    )
    .unwrap();
    let env = &report["targets"][0]["environment"];
    assert_eq!(env["iso_sha256"], sha.as_str(), "{report:#}");
    assert_eq!(env["firmware"], "bios", "{report:#}");

    // Its starter suite runs as it is.
    let starter = cli
        .call("test.starter", json!({ "template": "bootiso" }))
        .unwrap();
    let r = cli
        .call_streaming(
            "test.run",
            json!({"yaml": starter["yaml"], "wait": true}),
            Duration::from_secs(10 * 60),
            &mut |_| {},
        )
        .unwrap();
    assert_eq!(r["state"], "passed", "{r:#}");

    // Commands need a login, which an ISO template has not.
    let commands = "schema: 2\nname: cmd\ntargets: [{template: bootiso, name: iso}]\n\
                    steps:\n  - script: 'uname -a'\n";
    let err = cli
        .call("test.run", json!({ "yaml": commands }))
        .unwrap_err()
        .to_string();
    assert!(err.contains("without a login"), "{err}");

    // The template stays while a VM boots its ISO.
    let err = cli
        .call("template.delete", json!({ "template": "bootiso" }))
        .unwrap_err()
        .to_string();
    assert!(err.contains("live"), "{err}");

    cli.call("vm.delete", json!({ "vm": "live" })).unwrap();
    for run in cli
        .call("test.runs", json!({}))
        .unwrap()
        .as_array()
        .unwrap()
    {
        cli.call("test.delete_run", json!({ "run": run["id"] }))
            .unwrap();
    }
    cli.call("template.delete", json!({ "template": "bootiso" }))
        .unwrap();
    assert_eq!(cli.call("template.list", Value::Null).unwrap(), json!([]));
    std::fs::remove_dir_all(&src).unwrap();
}

/// `boot: disk`: the ISO writes a boot sector to the disk, and the restarted
/// VM boots it; without one, the same suite fails. The tiny system ignores
/// the power button, so this is the hard way off, too.
#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR"]
fn an_iso_target_restarts_from_the_disk_it_wrote() {
    let qemu = env_path("AVM_TEST_QEMU_DIR");
    let avmd = TestAvmd::start("lbd", Some(&qemu));
    avmd.without_disk_floor();
    let mut cli = avmd.client(ClientKind::Cli);
    let src = std::env::temp_dir().join(format!("avm-lbd-{}", std::process::id()));
    std::fs::create_dir_all(&src).unwrap();
    for (name, iso) in [("installs", installer_iso()), ("forgets", boot_iso())] {
        let file = src.join(format!("{name}.iso"));
        std::fs::write(&file, iso).unwrap();
        let created = cli
            .call(
                "template.create",
                json!({"name": name, "guest_os": "linux", "iso": file,
                       "firmware": "bios", "ready_text": BOOT_ISO_MESSAGE}),
            )
            .unwrap();
        wait_built(&mut cli, &created["id"]);
    }
    let suite = format!(
        "schema: 3\nname: restart\ntargets: [{{template: installs}}, {{template: forgets}}]\n\
         steps:\n  - boot: disk\n  - serial: {BOOT_DISK_MESSAGE}\n    timeout_secs: 60\n"
    );
    let r = cli
        .call_streaming(
            "test.run",
            json!({"yaml": suite, "wait": true}),
            Duration::from_secs(10 * 60),
            &mut |_| {},
        )
        .unwrap();
    for t in r["targets"].as_array().unwrap() {
        let expected = if t["name"] == "installs" {
            "passed"
        } else {
            "failed"
        };
        assert_eq!(t["state"], expected, "{r:#}");
        assert_eq!(t["steps"][0]["result"], "pass", "{r:#}");
    }
    // Neither log mixes the two systems.
    let artifacts = PathBuf::from(r["dir"].as_str().unwrap()).join("artifacts");
    for target in std::fs::read_dir(artifacts).unwrap().flatten() {
        let read = |f: &str| {
            String::from_utf8_lossy(&std::fs::read(target.path().join(f)).unwrap()).into_owned()
        };
        assert!(read("serial-live.log").contains(BOOT_ISO_MESSAGE));
        assert!(!read("serial.log").contains(BOOT_ISO_MESSAGE));
    }
    std::fs::remove_dir_all(&src).unwrap();
}
