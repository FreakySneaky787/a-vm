// SPDX-License-Identifier: Apache-2.0

//! ISO templates with a serial console login through `avmd` with real QEMU
//! (ADR-0034, slice 2): the Debian live ISO (`scripts/fetch-debian-live.sh`,
//! pinned in `poc/debian-live.json`) becomes a template with the login
//! `user`/`live`, under BIOS (isolinux) and UEFI (GRUB). Suites run
//! commands in the live system over its second serial line. Needs
//! `AVM_TEST_QEMU_DIR` and `AVM_TEST_LIVE_ISO`.

mod common;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use avm_domain::ClientKind;
use avm_ipc::Client;
use common::{BOOT_DISK_MESSAGE, TestAvmd, disk_boot_sector};
use serde_json::{Value, json};

fn env_path(name: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(name).unwrap_or_else(|| panic!("{name} must be set")))
}

/// Waits until the template is no longer building; it must be ready.
fn wait_built(cli: &mut Client, id: &Value) -> Value {
    let deadline = Instant::now() + Duration::from_secs(15 * 60);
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

/// Runs a suite to its end.
fn run(cli: &mut Client, yaml: &str) -> Value {
    cli.call_streaming(
        "test.run",
        json!({"yaml": yaml, "wait": true}),
        Duration::from_secs(30 * 60),
        &mut |_| {},
    )
    .unwrap()
}

fn target_artifacts(run: &Value) -> PathBuf {
    let dir = PathBuf::from(run["dir"].as_str().unwrap()).join("artifacts");
    std::fs::read_dir(&dir)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
}

fn steps(run: &Value) -> Vec<Value> {
    run["targets"][0]["steps"].as_array().unwrap().clone()
}

/// A project goes in and artifacts come out over the serial console, a file
/// of the largest size each way; a larger one is refused.
fn check_transfers(avmd: &TestAvmd, cli: &mut Client, target: &str, firmware: &str) {
    let project = avmd.dir.root().join(format!("project-{firmware}"));
    std::fs::create_dir_all(project.join("it's ü")).unwrap();
    // Not compressible, not repeating: a lost or doubled piece shows.
    let mut x = 0x2545_f491_u32;
    let big: Vec<u8> = (0..1 << 20)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            (x >> 8) as u8
        })
        .collect();
    std::fs::write(project.join("it's ü/big.bin"), &big).unwrap();
    std::fs::write(project.join("hello.txt"), "hello\n").unwrap();
    let suite = |more: &str| {
        format!(
            "schema: 2\nname: transfer-{firmware}\n{target}\n\
             project: {{path: '{}', exclude: [too-big.bin]}}\nsteps:\n  \
             - name: use\n    script: mkdir out && cp -r \"it's ü\" out/ && cat hello.txt\n    \
               expect: {{stdout: {{contains: [hello]}}, files: [out]}}\n\
             artifacts: [{{path: project/out}}{more}]\n",
            project.display()
        )
    };
    let r = run(cli, &suite(""));
    assert_eq!(r["state"], "passed", "{r:#}");
    // What was sent is known, for the suite's history (ADR-0040).
    let report = std::fs::read_to_string(r["report"].as_str().unwrap()).unwrap();
    let report: Value = serde_json::from_str(&report).unwrap();
    let sent = &report["targets"][0]["environment"]["project_sha256"];
    assert_eq!(sent.as_str().map(str::len), Some(64), "{report:#}");
    let got = std::fs::read(target_artifacts(&r).join("0-out/it's ü/big.bin")).unwrap();
    assert!(got == big, "the file came back changed");
    for action in ["guest.upload", "guest.download"] {
        let audit = cli
            .call("audit.list", json!({"action": action, "limit": 1}))
            .unwrap();
        eprintln!(
            "debian-live-transfer {{\"firmware\": \"{firmware}\", \"{action}\": {}}}",
            audit[0]["detail"]
        );
    }

    // Too large: the upload is refused before a step runs.
    std::fs::write(project.join("too-big.bin"), vec![0u8; (1 << 20) + 1]).unwrap();
    let r = run(cli, &suite("").replace("too-big.bin", "nothing"));
    assert_eq!(r["state"], "error", "{r:#}");
    let error = r["targets"][0]["error"].as_str().unwrap_or("");
    assert!(error.contains("too-big.bin has 1048577 bytes"), "{r:#}");
}

fn check_firmware(avmd: &TestAvmd, cli: &mut Client, iso: &PathBuf, firmware: &str, loader: &str) {
    let name = format!("dl-{firmware}");
    let started = Instant::now();
    let created = cli
        .call(
            "template.create",
            json!({"name": name, "guest_os": "linux", "iso": iso, "firmware": firmware,
                   "login_user": "user", "login_password": "live"}),
        )
        .unwrap();
    let t = wait_built(cli, &created["id"]);
    eprintln!(
        "debian-live-template {{\"firmware\": \"{firmware}\", \"seconds\": {:.1}}}",
        started.elapsed().as_secs_f64()
    );
    assert_eq!(t["login_user"], "user", "{t:#}");
    assert!(!t.to_string().contains("\"live\""), "no password: {t:#}");

    // A VM from it says how it logs in; commands outside runs are refused.
    let vm_name = format!("v-{firmware}");
    let vm = cli
        .call(
            "vm.create_from_template",
            json!({"name": vm_name, "template": name}),
        )
        .unwrap();
    assert_eq!(
        vm["config"]["live_iso"]["kernel_edit"]["loader"], loader,
        "{vm:#}"
    );
    let err = cli
        .call(
            "guest.exec",
            json!({"vm": vm_name, "program": "true", "args": []}),
        )
        .unwrap_err()
        .to_string();
    assert!(err.contains("run only in test runs"), "{err}");
    cli.call("vm.delete", json!({ "vm": vm_name })).unwrap();

    // Commands, output, exit codes, a timeout, a screenshot, the account.
    let target = format!("targets: [{{template: {name}, name: os}}]");
    let suite = format!(
        "schema: 2\nname: live-{firmware}\n{target}\nsteps:\n  \
         - name: kernel\n    script: uname -a\n    expect: {{stdout: {{contains: [Linux]}}}}\n  \
         - name: codes\n    script: echo out; echo err >&2; exit 3\n    \
           expect: {{exit_code: 3, stderr: {{contains: [err]}}}}\n  \
         - name: hang\n    script: sleep 60\n    timeout_secs: 5\n    continue_on_failure: true\n  \
         - name: after\n    run: ['true']\n  \
         - screenshot: live\n  \
         - name: account\n    script: test \"$(id -un)\" = user\n"
    );
    let r = run(cli, &suite);
    assert_eq!(r["state"], "failed", "{r:#}");
    for s in steps(&r) {
        let expected = if s["name"] == "hang" { "fail" } else { "pass" };
        assert_eq!(s["result"], expected, "{s:#}");
    }
    let artifacts = target_artifacts(&r);
    let console = std::fs::read_to_string(artifacts.join("console.log")).unwrap();
    assert!(console.contains("login:"), "{console}");
    assert!(
        std::fs::read(artifacts.join("screenshot-live.png"))
            .unwrap()
            .starts_with(b"\x89PNG")
    );

    check_transfers(avmd, cli, &target, firmware);

    // The starter suite runs as it is, and passes on an ISO in order.
    let starter = cli
        .call("test.starter", json!({ "template": name }))
        .unwrap();
    let r = run(cli, starter["yaml"].as_str().unwrap());
    assert_eq!(r["state"], "passed", "{r:#}");
    let names: Vec<Value> = steps(&r).iter().map(|s| s["name"].clone()).collect();
    assert_eq!(names[..2], ["kernel", "no failed services"], "{r:#}");

    // A reboot loses the session, and says so. Like a lost SSH session in
    // other guests, it is an error of the run, not a failed check. The
    // command returns before the reboot: the sleep keeps the step running.
    let reboot = format!(
        "schema: 2\nname: reboot-{firmware}\n{target}\nsteps:\n  \
         - script: sudo systemctl reboot; sleep 120\n    continue_on_failure: true\n  \
         - script: 'true'\n"
    );
    let started = Instant::now();
    let r = run(cli, &reboot);
    eprintln!(
        "debian-live-reboot {{\"firmware\": \"{firmware}\", \"seconds\": {:.1}}}",
        started.elapsed().as_secs_f64()
    );
    assert_eq!(r["state"], "error", "{r:#}");
    let s = steps(&r);
    assert_eq!(s[0]["result"], "error", "{r:#}");
    assert!(
        s[0]["message"].as_str().unwrap_or("").contains("rebooted"),
        "{r:#}"
    );
    assert_eq!(s[1]["result"], "skipped", "{r:#}");

    // A cancel ends a running command.
    let long = format!(
        "schema: 2\nname: cancel-{firmware}\n{target}\nsteps:\n  \
         - script: sleep 120\n    timeout_secs: 300\n"
    );
    let (tx, rx) = std::sync::mpsc::channel();
    let mut watcher = avmd.client(ClientKind::Cli);
    let waiting = std::thread::spawn(move || {
        watcher
            .call_streaming(
                "test.run",
                json!({"yaml": long, "wait": true}),
                Duration::from_secs(30 * 60),
                &mut |n| {
                    if n.params["event"] == "step_started" {
                        let _ = tx.send(n.params["run_id"].as_str().unwrap_or("").to_owned());
                    }
                },
            )
            .unwrap()
    });
    let id = rx
        .recv_timeout(Duration::from_secs(15 * 60))
        .expect("the step started");
    std::thread::sleep(Duration::from_secs(3));
    let cancelled_at = Instant::now();
    cli.call("test.cancel", json!({ "run": id })).unwrap();
    let r = waiting.join().unwrap();
    assert!(
        cancelled_at.elapsed() < Duration::from_secs(10),
        "{:?}",
        cancelled_at.elapsed()
    );
    assert_eq!(r["state"], "cancelled", "{r:#}");

    for run in cli
        .call("test.runs", json!({}))
        .unwrap()
        .as_array()
        .unwrap()
    {
        cli.call("test.delete_run", json!({ "run": run["id"] }))
            .unwrap();
    }
    cli.call("template.delete", json!({ "template": name }))
        .unwrap();
}

#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR and AVM_TEST_LIVE_ISO"]
fn debian_live_runs_commands_under_bios() {
    debian_live("ldb", "bios", "isolinux");
}

#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR and AVM_TEST_LIVE_ISO"]
fn debian_live_runs_commands_under_uefi() {
    debian_live("ldu", "uefi", "grub");
}

fn debian_live(tag: &str, firmware: &str, loader: &str) {
    let qemu = env_path("AVM_TEST_QEMU_DIR");
    let iso = env_path("AVM_TEST_LIVE_ISO");
    let avmd = TestAvmd::start(tag, Some(&qemu));
    avmd.without_disk_floor();
    let mut cli = avmd.client(ClientKind::Cli);
    check_firmware(&avmd, &mut cli, &iso, firmware, loader);
    assert!(
        cli.call("vm.list", json!({ "all": true }))
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty()
    );
}

/// `boot: disk` with a real live system: it puts a boot loader on the disk
/// (a boot sector under BIOS, the ISO's own GRUB under UEFI), turns itself
/// off, and the disk boots. A disk without one fails the same suite.
fn restart_from_disk(tag: &str, firmware: &str, install: &str) {
    let qemu = env_path("AVM_TEST_QEMU_DIR");
    let iso = env_path("AVM_TEST_LIVE_ISO");
    let avmd = TestAvmd::start(tag, Some(&qemu));
    avmd.without_disk_floor();
    let mut cli = avmd.client(ClientKind::Cli);
    let created = cli
        .call(
            "template.create",
            json!({"name": "live", "guest_os": "linux", "iso": iso, "firmware": firmware,
                   "login_user": "user", "login_password": "live"}),
        )
        .unwrap();
    wait_built(&mut cli, &created["id"]);
    let suite = |install: &str| {
        let script: String = install.lines().map(|l| format!("      {l}\n")).collect();
        format!(
            "schema: 3\nname: restart\ntargets: [{{template: live}}]\nsteps:\n  \
             - name: install\n    script: |\n{script}  \
             - name: restart\n    boot: disk\n  \
             - name: up\n    serial: {BOOT_DISK_MESSAGE}\n    timeout_secs: 60\n"
        )
    };
    let passes = run(&mut cli, &suite(install));
    assert_eq!(passes["state"], "passed", "{passes:#}");
    let artifacts = target_artifacts(&passes);
    let console = std::fs::read(artifacts.join("console-live.log")).unwrap();
    assert!(String::from_utf8_lossy(&console).contains("login:"));
    assert!(artifacts.join("serial-live.log").is_file());
    let fails = run(&mut cli, &suite("true"));
    assert_eq!(fails["state"], "failed", "{fails:#}");
    assert_eq!(steps(&fails)[1]["result"], "pass", "{fails:#}");
    assert_eq!(steps(&fails)[2]["result"], "fail", "{fails:#}");
}

#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR and AVM_TEST_LIVE_ISO"]
fn a_live_system_restarts_from_the_disk_under_bios() {
    let sector: String = disk_boot_sector()
        .iter()
        .map(|b| format!("\\{b:03o}"))
        .collect();
    // Without `conv=fsync`: a forced power-off must not lose the write.
    restart_from_disk(
        "lrb",
        "bios",
        &format!("printf '{sector}' | sudo dd of=/dev/vda bs=512 conv=notrunc"),
    );
}

#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR and AVM_TEST_LIVE_ISO"]
fn a_live_system_restarts_from_the_disk_under_uefi() {
    // The ISO's EFI image is a FAT file system with GRUB: as the whole disk,
    // the firmware starts it like a removable medium.
    let install = format!(
        "set -e
sudo dd if=/run/live/medium/boot/grub/efi.img of=/dev/vda bs=1M conv=notrunc
sudo mount /dev/vda /mnt
printf 'serial --unit=0 --speed=115200\\nterminal_output serial\\necho \"{BOOT_DISK_MESSAGE}\"\\nsleep 600\\n' |
  sudo tee /mnt/boot/grub/grub.cfg
sudo umount /mnt"
    );
    restart_from_disk("lru", "uefi", &install);
}
