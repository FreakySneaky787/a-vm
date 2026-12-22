// SPDX-License-Identifier: Apache-2.0

//! End-to-end tests of templates and VMs made from them against the real
//! `avmd` binary (Phase 2 slice 2, ADR-0020).
//!
//! `builds_a_linux_template_and_boots_a_vm_from_it` runs real QEMU and needs
//! `AVM_TEST_QEMU_DIR`, `AVM_TEST_IMAGE` (the Debian cloud image from
//! `scripts/fetch-test-image.sh`, only read) and the OpenSSH client
//! (`ssh-keygen`). Its guest needs network access to install the QEMU
//! Guest Agent. `builds_offline_linux_templates` builds without any network
//! access in the guest; it also needs `AVM_TEST_GUEST_TOOLS`, a directory
//! with the pinned agent package (`scripts/fetch-qemu-guest-agent-debian.sh`).

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use avm_domain::ClientKind;
use avm_ipc::Client;
use avm_ipc::protocol::{codes, protocol_version};
use common::{TestAvmd, rpc_code, wait_for_serial};
use serde_json::{Value, json};

fn env_path(name: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(name).unwrap_or_else(|| panic!("{name} must be set")))
}

fn audit_actions(cli: &mut Client) -> Vec<(String, bool)> {
    cli.call("audit.list", json!({"limit": 200}))
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .map(|e| (e["action"].as_str().unwrap().to_owned(), e["ok"] == true))
        .collect()
}

fn wait_built(cli: &mut Client, id: &Value, wait: Duration) -> Value {
    let deadline = Instant::now() + wait;
    let mut last = String::new();
    loop {
        let t = cli.call("template.show", json!({"template": id})).unwrap();
        if t["state"] != "building" {
            return t;
        }
        let progress = t["progress"].as_str().unwrap_or("").to_owned();
        if progress != last {
            eprintln!("template build: {progress}");
            last = progress;
        }
        assert!(Instant::now() < deadline, "the build took too long: {t:#}");
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn wait_state(cli: &mut Client, vm: &str, state: &str, wait: Duration) {
    let deadline = Instant::now() + wait;
    loop {
        let v = cli.call("vm.show", json!({"vm": vm})).unwrap();
        if v["state"] == state {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{vm} is {}, not {state}",
            v["state"]
        );
        std::thread::sleep(Duration::from_millis(250));
    }
}

#[test]
fn template_requests_are_checked_through_avmd() {
    let avmd = TestAvmd::start("tpq", None);
    let mut cli = avmd.client(ClientKind::Cli);
    assert_eq!(cli.server().protocol, protocol_version());
    assert_eq!(cli.call("template.list", Value::Null).unwrap(), json!([]));
    let missing = avmd.dir.root().join("missing.qcow2");
    assert_eq!(
        rpc_code(cli.call("template.create", json!({"name": "t", "image": missing}))),
        codes::NOT_FOUND
    );
    assert_eq!(
        rpc_code(cli.call(
            "template.create",
            json!({"name": "t", "image": missing, "guest_os": "windows11"})
        )),
        codes::INVALID_PARAMS
    );
    assert_eq!(
        rpc_code(cli.call(
            "vm.create_from_template",
            json!({"name": "v", "template": "nope"})
        )),
        codes::NOT_FOUND
    );
    assert_eq!(
        rpc_code(cli.call("template.show", json!({"template": "x", "extra": 1}))),
        codes::INVALID_PARAMS
    );
    assert_eq!(
        audit_actions(&mut cli),
        [
            ("template.create".into(), false),
            ("template.create".into(), false),
            ("vm.create".into(), false)
        ]
    );
}

#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR, AVM_TEST_IMAGE, ssh-keygen and guest network access"]
fn builds_a_linux_template_and_boots_a_vm_from_it() {
    let qemu = env_path("AVM_TEST_QEMU_DIR");
    let image = env_path("AVM_TEST_IMAGE");
    let avmd = TestAvmd::start("tpl", Some(&qemu));
    let mut cli = avmd.client(ClientKind::Cli);

    let started = Instant::now();
    let created = cli
        .call(
            "template.create",
            json!({"name": "debian", "image": image, "firmware": "bios"}),
        )
        .unwrap();
    assert_eq!(created["state"], "building");
    let t = wait_built(&mut cli, &created["id"], Duration::from_secs(30 * 60));
    let build_secs = started.elapsed().as_secs_f64();
    assert_eq!(t["state"], "ready", "{t:#}");
    // No pinned package in the test's guest tools: the package manager.
    assert_eq!(t["guest_agent"], "package_manager", "{t:#}");
    eprintln!("template-build {{\"seconds\": {build_secs:.1}}}");
    let base = PathBuf::from(t["disk_path"].as_str().unwrap());
    let sha = t["disk_sha512"].as_str().unwrap().to_owned();
    assert_eq!(sha.len(), 128);
    assert!(std::fs::metadata(&base).unwrap().permissions().readonly());

    // A VM from the template: overlay, seed, its own keys.
    let vm = cli
        .call(
            "vm.create_from_template",
            json!({"name": "web", "template": "debian", "disk_size_bytes": 8u64 << 30}),
        )
        .unwrap();
    let id = vm["id"].as_str().unwrap().to_owned();
    assert_eq!(vm["config"]["guest"]["user"], "avm");
    assert_eq!(vm["config"]["firmware"], "bios");
    let data = avmd.dir.root().join("data");
    let key = data.join("vms").join(&id).join("guest_key");
    assert!(key.is_file(), "client key in the VM directory");
    let overlay_bytes = std::fs::metadata(vm["config"]["system_disk"]["path"].as_str().unwrap())
        .unwrap()
        .len();
    assert!(
        overlay_bytes < 1 << 20,
        "a new overlay is small: {overlay_bytes}"
    );

    let started = Instant::now();
    cli.call("vm.start", json!({"vm": "web"})).unwrap();
    // cloud-init ran the VM's own seed: its final message is on the console.
    let marker = format!("avm-ready-{}", &id[..8]);
    wait_for_serial(&avmd, &id, &marker, Duration::from_secs(300));
    eprintln!(
        "template-vm-ready {{\"seconds\": {:.1}}}",
        started.elapsed().as_secs_f64()
    );

    // Slice 3: the guest answers on its channel (agent, then SSH with the
    // VM's key against its pinned host key).
    let ready = cli
        .call("vm.wait_ready", json!({"vm": "web", "timeout_secs": 120}))
        .unwrap();
    eprintln!(
        "guest-ready {{\"seconds\": {}, \"agent_seconds\": {}, \"since_start\": {:.1}}}",
        ready["seconds"],
        ready["agent_seconds"],
        started.elapsed().as_secs_f64()
    );
    let port = ready["ssh_port"].as_u64().unwrap();
    assert!(ready["agent_seconds"].is_number());
    let shown = cli.call("vm.show", json!({"vm": "web"})).unwrap();
    assert_eq!(shown["ssh_port"].as_u64(), Some(port));
    // The forward listens on loopback.
    assert!(std::net::TcpStream::connect(("127.0.0.1", port as u16)).is_ok());

    // A guest without sshd: the wait fails with a reason that says so.
    let qga = avmd.dir.root().join("vms").join(&id).join("qga.sock");
    let mut agent = avm_guest::qga::connect_local(&qga).unwrap();
    let stopped = agent
        .exec(
            &avm_guest::GuestCommand::new("/usr/bin/systemctl", &["stop", "ssh.service"]),
            Duration::from_secs(30),
        )
        .unwrap();
    assert_eq!(stopped.exit_code, Some(0), "{stopped:?}");
    drop(agent);
    let err = cli
        .call("vm.wait_ready", json!({"vm": "web", "timeout_secs": 5}))
        .unwrap_err()
        .to_string();
    eprintln!("no-sshd reason: {err}");
    assert!(err.contains("is sshd installed and running"), "{err}");
    let last = cli.call("vm.show", json!({"vm": "web"})).unwrap()["last_error"]["message"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(last.contains("not ready"), "{last}");
    cli.call("vm.shutdown", json!({"vm": "web", "timeout_secs": 120}))
        .unwrap();
    wait_state(&mut cli, "web", "stopped", Duration::from_secs(150));

    // The base disk is unchanged; the guest wrote into its overlay.
    assert_eq!(avm_qemu::sha512_file(&base).unwrap(), sha);
    let overlay = PathBuf::from(
        vm["config"]["system_disk"]["path"]
            .as_str()
            .unwrap()
            .to_owned(),
    );
    assert!(overlay.starts_with(data.join("disks")));
    assert_backing(&qemu, &overlay, &base);

    // The template stays while a VM uses it.
    assert_eq!(
        rpc_code(cli.call("template.delete", json!({"template": "debian"}))),
        codes::CONFLICT
    );
    cli.call("vm.delete", json!({"vm": "web"})).unwrap();
    assert!(!key.exists());
    cli.call("template.delete", json!({"template": "debian"}))
        .unwrap();
    assert!(!base.exists());
    let ok = |a: &str| (a.to_owned(), true);
    assert_eq!(
        audit_actions(&mut cli),
        [
            ok("template.create"),
            ok("template.build"),
            ok("vm.create"),
            ok("vm.start"),
            ok("vm.shutdown"),
            ("template.delete".into(), false),
            ok("vm.delete"),
            ok("template.delete")
        ]
    );
}

/// Builds template `name` offline and waits for it.
fn build_offline(cli: &mut Client, name: &str) -> (Value, f64) {
    build_offline_with(cli, name, "bios")
}

fn build_offline_with(cli: &mut Client, name: &str, firmware: &str) -> (Value, f64) {
    let image = env_path("AVM_TEST_IMAGE");
    let started = Instant::now();
    let created = cli
        .call(
            "template.create",
            json!({"name": name, "image": image, "firmware": firmware, "offline": true}),
        )
        .unwrap();
    let t = wait_built(cli, &created["id"], Duration::from_secs(30 * 60));
    assert_eq!(t["state"], "ready", "{t:#}");
    (t, started.elapsed().as_secs_f64())
}

/// Starts a VM from `template` and runs one command in it; returns what
/// `vm.wait_ready` said.
fn boot_and_exec(cli: &mut Client, vm: &str, template: &str) -> Value {
    cli.call(
        "vm.create_from_template",
        json!({"name": vm, "template": template}),
    )
    .unwrap();
    cli.call("vm.start", json!({"vm": vm})).unwrap();
    let ready = cli
        .call("vm.wait_ready", json!({"vm": vm, "timeout_secs": 180}))
        .unwrap();
    let r = cli
        .call_with_timeout(
            "guest.exec",
            json!({"vm": vm, "program": "uname", "args": ["-s"]}),
            Duration::from_secs(120),
        )
        .unwrap();
    assert_eq!(r["exit_code"], 0, "{r:#}");
    assert_eq!(b64(&r["stdout"]), b"Linux\n");
    cli.call("vm.force_stop", json!({"vm": vm})).unwrap();
    wait_state(cli, vm, "stopped", Duration::from_secs(60));
    cli.call("vm.delete", json!({"vm": vm})).unwrap();
    ready
}

#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR, AVM_TEST_IMAGE, AVM_TEST_GUEST_TOOLS and ssh-keygen"]
fn builds_offline_linux_templates() {
    let qemu = env_path("AVM_TEST_QEMU_DIR");
    let tools = env_path("AVM_TEST_GUEST_TOOLS");
    assert!(
        tools
            .join(avm_guest::cloudinit::PINNED_AGENT_FILE)
            .is_file(),
        "run scripts/fetch-qemu-guest-agent-debian.sh"
    );

    // With the pinned package: the agent, though the guest reaches nothing.
    let avmd = TestAvmd::start_with_guest_tools("off", &qemu, &tools);
    let mut cli = avmd.client(ClientKind::Cli);
    let (t, secs) = build_offline(&mut cli, "pinned");
    assert_eq!(t["guest_agent"], "pinned", "{t:#}");
    eprintln!("offline-build-pinned {{\"seconds\": {secs:.1}}}");
    let ready = boot_and_exec(&mut cli, "p", "pinned");
    assert!(ready["agent_seconds"].is_number(), "{ready:#}");
    let shown = cli
        .call("template.show", json!({"template": "pinned"}))
        .unwrap();
    assert!(
        shown["source"]
            .as_str()
            .unwrap()
            .ends_with("built without network access")
    );
    drop(cli);
    drop(avmd);

    // Without it: no agent, and VMs are checked over SSH alone.
    let avmd = TestAvmd::start("off2", Some(&qemu));
    let mut cli = avmd.client(ClientKind::Cli);
    let (t, secs) = build_offline(&mut cli, "bare");
    assert_eq!(t["guest_agent"], "none", "{t:#}");
    eprintln!("offline-build-none {{\"seconds\": {secs:.1}}}");
    cli.call(
        "vm.create_from_template",
        json!({"name": "b", "template": "bare"}),
    )
    .unwrap();
    let vm = cli.call("vm.show", json!({"vm": "b"})).unwrap();
    assert_eq!(vm["config"]["guest"]["agentless"], true, "{vm:#}");
    assert_eq!(vm["guest"]["readiness_check"], "SSH");
    cli.call("vm.delete", json!({"vm": "b"})).unwrap();
    let ready = boot_and_exec(&mut cli, "b2", "bare");
    assert!(ready["agent_seconds"].is_null(), "{ready:#}");
    eprintln!("offline-vm-ready {{\"seconds\": {}}}", ready["seconds"]);
}

/// A VM with a screen from a Linux template built for UEFI shows its
/// console. The Debian cloud image's GRUB draws with `gfxterm` and its own
/// `video_bochs` driver, which leaves the VGA card in a mode the firmware's
/// GOP does not know; Linux's `efifb` then draws where nothing is shown, and
/// the screen stays black. The build switches GRUB to the firmware console.
#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR, AVM_TEST_IMAGE and ssh-keygen"]
fn a_uefi_vm_from_a_linux_template_shows_its_console() {
    let qemu = env_path("AVM_TEST_QEMU_DIR");
    let avmd = TestAvmd::start("ufi", Some(&qemu));
    let mut cli = avmd.client(ClientKind::Cli);
    let (t, _) = build_offline_with(&mut cli, "efi", "uefi");
    assert_eq!(t["firmware"], "uefi", "{t:#}");
    let vm = cli
        .call(
            "vm.create_from_template",
            json!({"name": "scr", "template": "efi", "display": "vga"}),
        )
        .unwrap();
    let id = vm["id"].as_str().unwrap().to_owned();
    cli.call("vm.start", json!({"vm": "scr"})).unwrap();
    wait_for_serial(&avmd, &id, "login:", Duration::from_secs(300));
    // tty1 on the screen prompts at about the same time as the serial line.
    std::thread::sleep(Duration::from_secs(3));

    let socket = avmd.dir.root().join("vms").join(&id).join("vnc.sock");
    let vnc = avm_qemu::ipc::connect(&socket).unwrap();
    vnc.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    let mut rfb = common::rfb::Rfb::connect(vnc);
    let frame = rfb.full_frame();
    common::rfb::dump(&rfb, &frame, "uefi-template-console");
    let lit = common::rfb::lit_pixels(&frame, rfb.bytes_per_pixel);
    eprintln!(
        "uefi-template-console {{\"screen\": \"{}x{}\", \"lit_pixels\": {lit}}}",
        rfb.width, rfb.height
    );
    // The two lines "Debian GNU/Linux 13 scr tty1" and "scr login:" alone
    // light several hundred pixels.
    assert!(lit > 300, "the screen is black ({lit} lit pixels)");
    drop(rfb);

    cli.call("vm.force_stop", json!({"vm": "scr"})).unwrap();
    wait_state(&mut cli, "scr", "stopped", Duration::from_secs(60));
    cli.call("vm.delete", json!({"vm": "scr"})).unwrap();
}

/// The overlay's backing file is the template's base, in qcow2.
fn assert_backing(qemu: &Path, overlay: &Path, base: &Path) {
    let img = qemu.join(avm_qemu::executable_name("qemu-img"));
    let out = std::process::Command::new(img)
        .args(["info", "--output=json", "-U"])
        .arg(overlay)
        .output()
        .unwrap();
    assert!(out.status.success());
    let info: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(info["backing-filename"].as_str(), base.to_str());
    assert_eq!(info["backing-filename-format"], "qcow2");
}

/// Builds the template `debian` and starts the ready VM `g` from it;
/// returns the VM id.
fn ready_guest(cli: &mut Client) -> String {
    let image = env_path("AVM_TEST_IMAGE");
    let created = cli
        .call(
            "template.create",
            json!({"name": "debian", "image": image, "firmware": "bios"}),
        )
        .unwrap();
    let t = wait_built(cli, &created["id"], Duration::from_secs(30 * 60));
    assert_eq!(t["state"], "ready", "{t:#}");
    let vm = cli
        .call(
            "vm.create_from_template",
            json!({"name": "g", "template": "debian"}),
        )
        .unwrap();
    cli.call("vm.start", json!({"vm": "g"})).unwrap();
    cli.call("vm.wait_ready", json!({"vm": "g", "timeout_secs": 180}))
        .unwrap();
    vm["id"].as_str().unwrap().to_owned()
}

fn b64(v: &Value) -> Vec<u8> {
    avm_guest::encoding::base64_decode(v["base64"].as_str().unwrap()).unwrap()
}

fn exec(cli: &mut Client, params: Value) -> Value {
    cli.call_with_timeout("guest.exec", params, Duration::from_secs(120))
        .unwrap()
}

/// No `sleep` process is left in the guest.
fn assert_no_sleep(cli: &mut Client) {
    let r = exec(
        cli,
        json!({"vm": "g", "program": "pgrep", "args": ["-x", "sleep"]}),
    );
    assert_eq!(
        r["exit_code"],
        1,
        "a sleep survived: {}",
        String::from_utf8_lossy(&b64(&r["stdout"]))
    );
}

#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR, AVM_TEST_IMAGE, ssh and guest network access"]
fn runs_commands_in_a_guest() {
    let qemu = env_path("AVM_TEST_QEMU_DIR");
    let avmd = TestAvmd::start("gex", Some(&qemu));
    let mut cli = avmd.client(ClientKind::Cli);
    ready_guest(&mut cli);

    // Words arrive unchanged: spaces, quotes, shell syntax, Unicode.
    let words = ["a b", "it's", "\"q\"", "$HOME", "`id`", "*", "ü€", ""];
    let mut args = vec!["%s|\\n".to_owned()];
    args.extend(words.iter().map(|w| (*w).to_owned()));
    let started = Instant::now();
    let r = exec(
        &mut cli,
        json!({"vm": "g", "program": "printf", "args": args}),
    );
    eprintln!(
        "exec-roundtrip {{\"seconds\": {:.3}}}",
        started.elapsed().as_secs_f64()
    );
    assert_eq!(
        (r["outcome"].as_str(), r["exit_code"].as_i64()),
        (Some("exited"), Some(0))
    );
    let expected: String = words.iter().map(|w| format!("{w}|\n")).collect();
    assert_eq!(String::from_utf8(b64(&r["stdout"])).unwrap(), expected);

    // Failure with both streams; working directory and environment.
    let r = exec(
        &mut cli,
        json!({"vm": "g", "program": "sh", "args": ["-c", "pwd; echo \"$X\"; echo err >&2; exit 7"],
               "cwd": "/tmp", "env": {"X": "a b"}}),
    );
    assert_eq!(r["exit_code"], 7);
    assert_eq!(b64(&r["stdout"]), b"/tmp\na b\n");
    assert_eq!(b64(&r["stderr"]), b"err\n");
    let r = exec(
        &mut cli,
        json!({"vm": "g", "program": "true", "cwd": "/nonexistent"}),
    );
    assert_eq!(r["exit_code"], 126);
    let r = exec(&mut cli, json!({"vm": "g", "program": "no-such-program"}));
    assert_eq!(r["exit_code"], 127);

    // A bash script gets its text unchanged (bash_script_text_is_passed_unchanged).
    let r = exec(
        &mut cli,
        json!({"vm": "g", "shell": "bash",
               "program": "printf '%s|' \"$0\" \"a b\" '$HOME' \"q\\\"t\"; echo\necho two"}),
    );
    assert_eq!(r["exit_code"], 0, "{r:#}");
    assert_eq!(
        String::from_utf8(b64(&r["stdout"])).unwrap(),
        "bash|a b|$HOME|q\"t|\ntwo\n"
    );

    // 50 MB of output, streamed: everything arrives; the result keeps 16 MiB.
    let total = 50u64 << 20;
    let mut streamed = 0u64;
    let mut sum = 0u64;
    let started = Instant::now();
    let r = cli
        .call_streaming(
            "guest.exec",
            json!({"vm": "g", "program": "head", "args": ["-c", total.to_string(), "/dev/urandom"], "stream": true}),
            Duration::from_secs(300),
            &mut |n| {
                if n.method == "guest.output" {
                    let data = avm_guest::encoding::base64_decode(n.params["base64"].as_str().unwrap()).unwrap();
                    streamed += data.len() as u64;
                    sum = data.iter().fold(sum, |s, b| s.wrapping_add(u64::from(*b)));
                }
            },
        )
        .unwrap();
    eprintln!(
        "exec-50mb-streamed {{\"seconds\": {:.1}}}",
        started.elapsed().as_secs_f64()
    );
    assert_eq!(r["exit_code"], 0);
    assert_eq!(streamed, total);
    assert_eq!(r["stdout"]["bytes"].as_u64(), Some(total));
    assert_eq!(r["stdout"]["truncated"], true);
    assert!(r["stdout"].get("base64").is_none());
    assert!(sum > 0);
    // Not streamed: the result itself carries the first 16 MiB.
    let r = cli
        .call_with_timeout(
            "guest.exec",
            json!({"vm": "g", "program": "head", "args": ["-c", total.to_string(), "/dev/zero"]}),
            Duration::from_secs(300),
        )
        .unwrap();
    assert_eq!(b64(&r["stdout"]).len(), 16 << 20);
    assert_eq!(r["stdout"]["bytes"].as_u64(), Some(total));

    // A timeout ends the command and its process group in the guest.
    let started = Instant::now();
    let r = exec(
        &mut cli,
        json!({"vm": "g", "program": "sh", "args": ["-c", "sleep 300 & sleep 301"], "timeout_secs": 2}),
    );
    assert_eq!(r["outcome"], "timed_out");
    assert!(started.elapsed() < Duration::from_secs(10));
    std::thread::sleep(Duration::from_millis(500));
    assert_no_sleep(&mut cli);

    // Cancelled from a second connection.
    let mut other = avmd.client(ClientKind::Cli);
    let (tx, rx) = std::sync::mpsc::channel();
    let runner = std::thread::spawn(move || {
        other
            .call_streaming(
                "guest.exec",
                json!({"vm": "g", "program": "sleep", "args": ["300"], "stream": true}),
                Duration::from_secs(120),
                &mut |n| {
                    if n.method == "guest.exec_started" {
                        let _ = tx.send(n.params["exec_id"].as_str().unwrap().to_owned());
                    }
                },
            )
            .unwrap()
    });
    let exec_id = rx.recv_timeout(Duration::from_secs(30)).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    cli.call("guest.cancel", json!({"exec_id": exec_id}))
        .unwrap();
    let r = runner.join().unwrap();
    assert_eq!(r["outcome"], "cancelled");
    std::thread::sleep(Duration::from_millis(500));
    assert_no_sleep(&mut cli);

    // The audit log has the program, never its arguments.
    let events = cli.call("audit.list", json!({"limit": 50})).unwrap();
    let execs: Vec<&Value> = events
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["action"] == "guest.exec")
        .collect();
    assert!(execs.len() >= 9);
    for e in &execs {
        let d = e["detail"].as_str().unwrap_or_default();
        assert!(!d.contains("a b") && !d.contains("sleep 300"), "{d}");
    }
    cli.call("vm.force_stop", json!({"vm": "g"})).unwrap();
}

/// Every file and directory below `root`, with file contents.
fn tree(root: &std::path::Path) -> Vec<(String, Option<Vec<u8>>)> {
    fn walk(dir: &std::path::Path, rel: &str, out: &mut Vec<(String, Option<Vec<u8>>)>) {
        let mut children: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|c| c.unwrap())
            .collect();
        children.sort_by_key(|c| c.file_name());
        for c in children {
            let name = format!("{rel}{}", c.file_name().to_str().unwrap());
            let meta = std::fs::symlink_metadata(c.path()).unwrap();
            if meta.is_dir() {
                out.push((name.clone(), None));
                walk(&c.path(), &format!("{name}/"), out);
            } else if meta.is_file() {
                out.push((name, Some(std::fs::read(c.path()).unwrap())));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, "", &mut out);
    out
}

#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR, AVM_TEST_IMAGE, ssh and guest network access"]
fn transfers_files_to_and_from_a_guest() {
    let qemu = env_path("AVM_TEST_QEMU_DIR");
    let avmd = TestAvmd::start("gxf", Some(&qemu));
    let mut cli = avmd.client(ClientKind::Cli);
    ready_guest(&mut cli);
    let host = std::env::temp_dir().join(format!("avm-gxf-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&host);
    let src = host.join("proj");
    for d in ["src/deep/er", "empty-dir", "target/debug", "ü € 日本"] {
        std::fs::create_dir_all(src.join(d)).unwrap();
    }
    std::fs::write(src.join("src/deep/er/main.rs"), b"fn main() {}\n").unwrap();
    std::fs::write(src.join("empty"), b"").unwrap();
    // Windows file names cannot hold `"`, so the quote test uses `'` and `$` there.
    let quoted = if cfg!(windows) {
        "it's 'quoted' $x.txt"
    } else {
        "it's \"quoted\" $x.txt"
    };
    std::fs::write(src.join("ü € 日本").join(quoted), "ünïcödé\n").unwrap();
    std::fs::write(src.join(format!("{}.long", "n".repeat(200))), b"long name").unwrap();
    std::fs::write(src.join("target/debug/junk"), vec![9u8; 4096]).unwrap();
    // 64 MiB that do not compress, to measure throughput.
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    let big: Vec<u8> = (0..64 << 20)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect();
    std::fs::write(src.join("big.bin"), &big).unwrap();
    std::fs::write(src.join("run.sh"), b"#!/bin/sh\necho ran \"$@\"\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(src.join("run.sh"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        std::os::unix::fs::symlink("/etc/passwd", src.join("host-link")).unwrap();
    }

    let started = Instant::now();
    let up = cli
        .call_with_timeout(
            "guest.upload",
            json!({"vm": "g", "source": src, "dest": "work/proj", "exclude": ["target"]}),
            Duration::from_secs(600),
        )
        .unwrap();
    eprintln!(
        "upload {{\"seconds\": {:.2}, \"bytes\": {}}}",
        started.elapsed().as_secs_f64(),
        up["bytes"]
    );
    assert_eq!(up["kind"], "directory");
    assert_eq!(up["excluded"], 1);
    assert_eq!(up["files"], 6);
    if cfg!(unix) {
        assert_eq!(up["skipped_paths"], json!(["host-link"]));
    }
    // It arrived intact, and executable on a Unix host.
    let r = exec(
        &mut cli,
        json!({"vm": "g", "program": "sha256sum", "args": ["big.bin"], "cwd": "work/proj"}),
    );
    let guest_sum = String::from_utf8(b64(&r["stdout"])).unwrap();
    assert_eq!(r["exit_code"], 0, "{guest_sum}");
    if cfg!(unix) {
        let r = exec(
            &mut cli,
            json!({"vm": "g", "program": "./run.sh", "args": ["a b"], "cwd": "work/proj"}),
        );
        assert_eq!(b64(&r["stdout"]), b"ran a b\n");
    }
    // A symlink and a new file in the guest, then everything back.
    let r = exec(
        &mut cli,
        json!({"vm": "g", "program": "sh", "args": ["-c", "ln -s /etc work/proj/etc-link && echo new > work/proj/src/new.txt"]}),
    );
    assert_eq!(r["exit_code"], 0);
    let back = host.join("back");
    let started = Instant::now();
    let down = cli
        .call_with_timeout(
            "guest.download",
            json!({"vm": "g", "source": "work/proj", "dest": back}),
            Duration::from_secs(600),
        )
        .unwrap();
    eprintln!(
        "download {{\"seconds\": {:.2}, \"bytes\": {}}}",
        started.elapsed().as_secs_f64(),
        down["bytes"]
    );
    assert_eq!(down["skipped_paths"], json!(["etc-link"]));
    std::fs::remove_file(back.join("src/new.txt")).unwrap();
    std::fs::remove_dir_all(src.join("target")).unwrap();
    let _ = std::fs::remove_file(src.join("host-link"));
    let (a, b) = (tree(&src), tree(&back));
    assert_eq!(
        a.iter().map(|(p, _)| p).collect::<Vec<_>>(),
        b.iter().map(|(p, _)| p).collect::<Vec<_>>()
    );
    assert!(a == b, "contents differ after the round trip");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(back.join("run.sh"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o111, 0o111);
    }

    // Not into a non-empty directory; a missing guest path says so and
    // leaves nothing behind; a single file becomes the target.
    let e = cli
        .call(
            "guest.download",
            json!({"vm": "g", "source": "work/proj", "dest": back}),
        )
        .unwrap_err();
    assert!(format!("{e:?}").contains("not empty"), "{e:?}");
    let e = cli
        .call(
            "guest.download",
            json!({"vm": "g", "source": "no/such", "dest": host.join("m")}),
        )
        .unwrap_err();
    assert!(format!("{e:?}").contains("No such file"), "{e:?}");
    assert!(!host.join("m").exists());
    cli.call(
        "guest.download",
        json!({"vm": "g", "source": "/etc/hostname", "dest": host.join("hostname")}),
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(host.join("hostname")).unwrap(),
        "g\n"
    );
    // A relative host path is refused.
    assert!(
        cli.call(
            "guest.upload",
            json!({"vm": "g", "source": "proj", "dest": "x"})
        )
        .is_err()
    );

    let events = cli.call("audit.list", json!({"limit": 30})).unwrap();
    let actions: Vec<&str> = events
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["action"].as_str())
        .collect();
    assert!(actions.contains(&"guest.upload") && actions.contains(&"guest.download"));
    cli.call("vm.force_stop", json!({"vm": "g"})).unwrap();
    std::fs::remove_dir_all(&host).unwrap();
}

/// The guest's boot id, which changes with every boot.
fn boot_id(cli: &mut Client) -> String {
    try_boot_id(cli).expect("the guest's boot id")
}

/// The guest's boot id, or `None` while the guest cannot answer (for
/// example while it shuts down for a reboot).
fn try_boot_id(cli: &mut Client) -> Option<String> {
    let r = cli
        .call_with_timeout(
            "guest.exec",
            json!({"vm": "g", "program": "cat", "args": ["/proc/sys/kernel/random/boot_id"]}),
            Duration::from_secs(120),
        )
        .ok()?;
    (r["exit_code"] == 0).then(|| {
        String::from_utf8(b64(&r["stdout"]))
            .unwrap()
            .trim()
            .to_owned()
    })
}

fn pid(cli: &mut Client) -> u64 {
    let v = cli.call("vm.show", json!({"vm": "g"})).unwrap();
    v["pid"].as_u64().unwrap_or_else(|| panic!("no pid: {v:#}"))
}

/// A reboot from inside the guest keeps the VM running, and the guest is
/// ready again afterwards. Under WHPX, where a VM reset is broken, the
/// supervisor launches QEMU again (`guest_reboot_exits`); elsewhere the
/// guest resets in place.
#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR, AVM_TEST_IMAGE, ssh and guest network access"]
fn a_guest_reboot_keeps_the_vm_running() {
    let qemu = env_path("AVM_TEST_QEMU_DIR");
    let avmd = TestAvmd::start("grb", Some(&qemu));
    let mut cli = avmd.client(ClientKind::Cli);
    ready_guest(&mut cli);
    let doctor = cli.call("doctor", json!({})).unwrap();
    let whpx = doctor["checks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["name"] == "accelerator" && c["summary"] == "whpx");
    let before = (boot_id(&mut cli), pid(&mut cli));

    // The SSH session may end with the guest; either outcome is fine.
    let _ = cli.call_with_timeout(
        "guest.exec",
        json!({"vm": "g", "program": "sudo", "args": ["-n", "systemctl", "reboot"],
               "timeout_secs": 30}),
        Duration::from_secs(60),
    );
    // Until the guest is ready again, the VM never leaves `running`.
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        let v = cli.call("vm.show", json!({"vm": "g"})).unwrap();
        assert_eq!(v["state"], "running", "{v:#}");
        let r = cli.call_with_timeout(
            "vm.wait_ready",
            json!({"vm": "g", "timeout_secs": 5}),
            Duration::from_secs(30),
        );
        // A check can still succeed in the old boot, just before it goes
        // down; then the boot id is unchanged or cannot be read yet.
        if r.is_ok() && try_boot_id(&mut cli).is_some_and(|id| id != before.0) {
            break;
        }
        assert!(Instant::now() < deadline, "the guest did not come back");
    }
    let after = pid(&mut cli);
    eprintln!(
        "guest-reboot {{\"whpx\": {whpx}, \"pid_before\": {}, \"pid_after\": {after}}}",
        before.1
    );
    if whpx {
        assert_ne!(after, before.1, "QEMU was not launched again under WHPX");
    } else {
        assert_eq!(after, before.1, "QEMU was replaced although it can reset");
    }
    assert!(cli.call("vm.show", json!({"vm": "g"})).unwrap()["last_error"].is_null());
    cli.call("vm.force_stop", json!({"vm": "g"})).unwrap();
    wait_state(&mut cli, "g", "stopped", Duration::from_secs(30));
}

/// Whether `password` is the guest account's password: compares it with
/// the account's hash in `/etc/shadow` (perl is part of every Debian).
fn password_matches(cli: &mut Client, vm: &str, password: &str) -> bool {
    let r = exec(
        cli,
        json!({"vm": vm, "program": "sudo", "args": ["perl", "-e",
            "my $h = (getpwnam($ARGV[0]))[1]; exit(crypt($ARGV[1], $h) eq $h ? 0 : 1)",
            "avm", password]}),
    );
    r["exit_code"] == 0
}

#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR, AVM_TEST_IMAGE, AVM_TEST_GUEST_TOOLS and ssh-keygen"]
fn a_guest_password_is_set_for_console_logins() {
    let qemu = env_path("AVM_TEST_QEMU_DIR");
    let avmd = TestAvmd::start("gpw", Some(&qemu));
    let mut cli = avmd.client(ClientKind::Cli);
    build_offline(&mut cli, "deb");
    cli.call(
        "vm.create_from_template",
        json!({"name": "g", "template": "deb"}),
    )
    .unwrap();
    cli.call("vm.start", json!({"vm": "g"})).unwrap();

    // Right after the start: avmd waits for the guest, then sets it.
    let secret = "Pa ss:w0rd'$x";
    let started = Instant::now();
    let set = cli
        .call_with_timeout(
            "guest.set_password",
            json!({"vm": "g", "password": secret, "wait_secs": 300}),
            Duration::from_secs(420),
        )
        .unwrap();
    eprintln!(
        "set-password {{\"seconds\": {:.1}}}",
        started.elapsed().as_secs_f64()
    );
    assert_eq!(
        (set["vm_name"].as_str(), set["user"].as_str()),
        (Some("g"), Some("avm"))
    );
    assert!(!set.to_string().contains("w0rd"));
    // The account had no usable password before; now it has this one.
    assert!(password_matches(&mut cli, "g", secret));
    assert!(!password_matches(&mut cli, "g", "something else"));
    let status = exec(
        &mut cli,
        json!({"vm": "g", "program": "sudo", "args": ["passwd", "-S", "avm"]}),
    );
    assert!(
        String::from_utf8(b64(&status["stdout"]))
            .unwrap()
            .starts_with("avm P ")
    );

    // A second password replaces it; a bad one is refused before the guest.
    cli.call(
        "guest.set_password",
        json!({"vm": "g", "password": "avmtest1"}),
    )
    .unwrap();
    assert!(password_matches(&mut cli, "g", "avmtest1"));
    assert!(!password_matches(&mut cli, "g", secret));
    let e = cli.call("guest.set_password", json!({"vm": "g", "password": "a\nb"}));
    assert_eq!(rpc_code(e), codes::INVALID_PARAMS);

    // The audit log names the account and never the password.
    let events = cli.call("audit.list", json!({"limit": 10})).unwrap();
    let text = events.to_string();
    assert!(
        text.contains("guest.set_password") && text.contains("account \\\"avm\\\""),
        "{text}"
    );
    assert!(
        !text.contains("w0rd") && !text.contains("avmtest1"),
        "{text}"
    );

    cli.call("vm.force_stop", json!({"vm": "g"})).unwrap();
    wait_state(&mut cli, "g", "stopped", Duration::from_secs(60));
    cli.call("vm.delete", json!({"vm": "g"})).unwrap();
}
