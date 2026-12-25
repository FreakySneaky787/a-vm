// SPDX-License-Identifier: Apache-2.0

//! Templates made from a template with a setup script (ADR-0038), with real
//! QEMU. Needs `AVM_TEST_QEMU_DIR`, `AVM_TEST_IMAGE` (the Debian cloud
//! image, only read), `AVM_TEST_GUEST_TOOLS` with the pinned agent package,
//! and the host's OpenSSH. No guest reaches the network. The Windows one is
//! in `windows_guest.rs`.

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use avm_domain::ClientKind;
use avm_ipc::Client;
use common::TestAvmd;
use serde_json::{Value, json};

fn env_path(name: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(name).unwrap_or_else(|| panic!("{name} is not set")))
}

/// An `avmd` with the template `deb`.
fn start(tag: &str) -> (TestAvmd, Client) {
    let qemu = env_path("AVM_TEST_QEMU_DIR");
    let avmd = TestAvmd::start_with_guest_tools(tag, &qemu, &env_path("AVM_TEST_GUEST_TOOLS"));
    avmd.without_disk_floor();
    let mut cli = avmd.client(ClientKind::Cli);
    let image = env_path("AVM_TEST_IMAGE");
    let t = build(
        &mut cli,
        json!({"name": "deb", "image": image, "firmware": "bios", "offline": true}),
    );
    assert_eq!(t["state"], "ready", "{t:#}");
    (avmd, cli)
}

/// Builds a template and returns it, ready or failed.
fn build(cli: &mut Client, request: Value) -> Value {
    let started = Instant::now();
    let created = cli.call("template.create", request).unwrap();
    let deadline = started + Duration::from_secs(10 * 60);
    let mut last = String::new();
    loop {
        let t = cli
            .call("template.show", json!({"template": created["id"]}))
            .unwrap();
        if t["state"] != "building" {
            eprintln!(
                "build {{\"name\": {}, \"state\": {}, \"seconds\": {:.1}}}",
                t["name"],
                t["state"],
                started.elapsed().as_secs_f64()
            );
            return t;
        }
        let progress = t["progress"].as_str().unwrap_or_default();
        if progress != last {
            eprintln!("  {progress}");
            progress.clone_into(&mut last);
        }
        assert!(Instant::now() < deadline, "the build took too long: {t:#}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Builds `name` from `from` with `script`, without a network.
fn layer(avmd: &TestAvmd, cli: &mut Client, name: &str, from: &str, script: &str) -> Value {
    let setup = script_file(avmd, name, script);
    build(
        cli,
        json!({"name": name, "from": from, "setup": setup, "offline": true}),
    )
}

fn script_file(avmd: &TestAvmd, name: &str, script: &str) -> PathBuf {
    let setup = avmd.data_dir().parent().unwrap().join(format!("{name}.sh"));
    std::fs::write(&setup, script).unwrap();
    setup
}

/// Seals the running guest of `vm` as a template build does, but leaves it
/// on and runs `then` at the end. Returns the exit code and what it printed.
fn seal(cli: &mut Client, vm: &str, then: &str) -> (i64, String) {
    let (_, args) = avm_guest::linux_seal_command("sealed", "avm", "ssh-ed25519 none");
    let script = args.iter().find(|a| a.contains("authorized_keys")).unwrap();
    let off = "systemctl poweroff --no-block || poweroff";
    assert!(script.contains(off));
    let script = script.replace(off, then);
    let mut argv = args.clone();
    *argv.iter_mut().find(|a| a.contains(off)).unwrap() = script;
    let r = cli
        .call_with_timeout(
            "guest.exec",
            json!({"vm": vm, "program": "sudo", "args": argv}),
            Duration::from_secs(60),
        )
        .unwrap();
    let text = |v: &Value| {
        let bytes = avm_guest::encoding::base64_decode(v["base64"].as_str().unwrap()).unwrap();
        String::from_utf8(bytes).unwrap()
    };
    let printed = text(&r["stdout"]) + &text(&r["stderr"]);
    (r["exit_code"].as_i64().unwrap(), printed)
}

/// Starts a VM and waits until its guest answers.
fn start_vm(cli: &mut Client, vm: &str) {
    cli.call("vm.start", json!({"vm": vm})).unwrap();
    let ready = cli
        .call_with_timeout(
            "vm.wait_ready",
            json!({"vm": vm, "timeout_secs": 180}),
            Duration::from_secs(200),
        )
        .unwrap();
    eprintln!(
        "ready {{\"vm\": {vm:?}, \"seconds\": {}}}",
        ready["seconds"]
    );
}

/// Turns a guest off with its power button.
fn stop(cli: &mut Client, vm: &str) {
    cli.call_with_timeout(
        "vm.shutdown",
        json!({"vm": vm, "timeout_secs": 60, "force_after_timeout": true}),
        Duration::from_secs(90),
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(90);
    while cli.call("vm.show", json!({"vm": vm})).unwrap()["state"] != "stopped" {
        assert!(Instant::now() < deadline, "{vm} does not stop");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// What `script` prints in the guest of `vm`, trimmed.
fn sh(cli: &mut Client, vm: &str, script: &str) -> String {
    let r = cli
        .call_with_timeout(
            "guest.exec",
            json!({"vm": vm, "shell": "sh", "program": script}),
            Duration::from_secs(120),
        )
        .unwrap();
    let text = |v: &Value| {
        let bytes = avm_guest::encoding::base64_decode(v["base64"].as_str().unwrap()).unwrap();
        String::from_utf8(bytes).unwrap()
    };
    assert_eq!(r["exit_code"], 0, "{script}: {}", text(&r["stderr"]));
    text(&r["stdout"]).trim().to_owned()
}

fn sha512(path: &Path) -> String {
    avm_qemu::sha512_file(path).unwrap()
}

/// A character that means something to a shell, a command line or PowerShell
/// arrives as it is.
const ODD: &str = r#"it's "q" \ $HOME `id` * ü"#;

#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR, AVM_TEST_IMAGE, AVM_TEST_GUEST_TOOLS and ssh"]
fn layers_hold_what_their_scripts_did_and_nothing_of_the_build() {
    let (avmd, mut cli) = start("lyr");
    let deb = cli
        .call("template.show", json!({"template": "deb"}))
        .unwrap();
    let base = PathBuf::from(deb["disk_path"].as_str().unwrap());
    let before = sha512(&base);

    // A tool for everybody, one in the home, and a key of the user's own.
    let one = layer(
        &avmd,
        &mut cli,
        "one",
        "deb",
        &format!(
            "set -e\r\n\
             sudo tee /usr/local/bin/tool-one >/dev/null <<'EOF'\r\n\
             #!/bin/sh\r\n\
             echo tool one\r\n\
             EOF\r\n\
             sudo chmod 755 /usr/local/bin/tool-one\r\n\
             mkdir -p ~/tools\r\n\
             cat > ~/tools/odd <<'EOF'\r\n\
             {ODD}\r\n\
             EOF\r\n\
             echo 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOwn own-key' >> ~/.ssh/authorized_keys\r\n\
             hostname > ~/tools/built-by\r\n\
             cat /etc/machine-id >> ~/tools/built-by\r\n\
             cat /etc/ssh/ssh_host_*.pub >> ~/tools/built-by\r\n\
             sudo systemctl disable fstrim.timer\r\n\
             for i in $(seq 3000); do echo \"line $i\"; done\r\n\
             echo done\r\n"
        ),
    );
    assert_eq!(one["state"], "ready", "{one:#}");
    assert_eq!(one["parent"], "deb");
    assert_eq!(one["size_bytes"], 20u64 << 30);
    let layer_bytes = std::fs::metadata(one["disk_path"].as_str().unwrap())
        .unwrap()
        .len();
    eprintln!("layer {{\"bytes\": {layer_bytes}}}");
    assert!(layer_bytes < 1 << 30, "only the differences: {layer_bytes}");

    // A second one uses what the first has, in bash.
    let setup = script_file(
        &avmd,
        "two",
        "[[ $(tool-one) == 'tool one' ]] && tool-one > ~/two\n",
    );
    let two = build(
        &mut cli,
        json!({"name": "two", "from": "one", "setup": setup, "shell": "bash", "offline": true,
               "vcpus": 1}),
    );
    assert_eq!(two["state"], "ready", "{two:#}");
    assert_eq!(sha512(&base), before, "the first template's disk changed");
    assert_eq!(
        Some(sha512(Path::new(one["disk_path"].as_str().unwrap())).as_str()),
        one["disk_sha512"].as_str(),
        "the parent's disk changed"
    );

    for vm in ["g1", "g2"] {
        cli.call(
            "vm.create_from_template",
            json!({"name": vm, "template": "two"}),
        )
        .unwrap();
    }
    std::thread::scope(|s| {
        for vm in ["g1", "g2"] {
            let mut cli = avmd.client(ClientKind::Cli);
            s.spawn(move || start_vm(&mut cli, vm));
        }
    });
    let mut identities = Vec::new();
    for vm in ["g1", "g2"] {
        assert_eq!(
            sh(&mut cli, vm, "tool-one; cat ~/two"),
            "tool one\ntool one"
        );
        assert_eq!(sh(&mut cli, vm, "cat ~/tools/odd"), ODD);
        assert_eq!(sh(&mut cli, vm, "hostname"), vm);
        assert_eq!(sh(&mut cli, vm, "nproc"), "1");
        // What the script turned off stays off: this is no first start.
        let timer = sh(&mut cli, vm, "systemctl is-enabled fstrim.timer || true");
        assert_eq!(timer, "disabled");
        // The disk grew with the template's.
        let gib = sh(&mut cli, vm, "df --output=size -BG / | tail -n 1");
        let gib: u32 = gib.trim_end_matches('G').parse().unwrap();
        assert!(gib >= 18, "{gib} GiB");

        // The user's key stays, the builds' keys are gone.
        let keys = sh(
            &mut cli,
            vm,
            "cat ~/.ssh/authorized_keys; sudo cat /root/.ssh/authorized_keys 2>/dev/null || true",
        );
        assert!(keys.contains("own-key"), "{keys}");
        assert!(!keys.contains("avm-build-"), "{keys}");
        let locked = sh(&mut cli, vm, "sudo passwd -S avm");
        assert!(locked.starts_with("avm L "), "{locked}");

        // Nothing of the machine the script ran in is still in use.
        let id = sh(&mut cli, vm, "cat /etc/machine-id");
        let host_keys = sh(&mut cli, vm, "cat /etc/ssh/ssh_host_*.pub | cut -d' ' -f2");
        let built_by = sh(&mut cli, vm, "cat ~/tools/built-by");
        assert!(built_by.starts_with("avm-build-"), "{built_by}");
        assert_eq!(id.len(), 32, "{id}");
        assert!(!built_by.contains(&id), "{id}\n{built_by}");
        for key in host_keys.lines() {
            assert!(!built_by.contains(key), "{key}\n{built_by}");
        }
        identities.push((id, host_keys));
    }
    assert_ne!(identities[0].0, identities[1].0);
    for key in identities[0].1.lines() {
        assert!(!identities[1].1.contains(key), "{key}");
    }
    cli.call("vm.force_stop", json!({"vm": "g2"})).unwrap();

    // A clone and a test run work as with any template.
    sh(&mut cli, "g1", "echo mine > ~/mine && sync");
    stop(&mut cli, "g1");
    cli.call_with_timeout(
        "vm.clone",
        json!({"vm": "g1", "name": "c1"}),
        Duration::from_secs(120),
    )
    .unwrap();
    start_vm(&mut cli, "c1");
    assert_eq!(sh(&mut cli, "c1", "tool-one; cat ~/mine"), "tool one\nmine");

    let suite = "schema: 1\nname: layered\ntargets:\n  - template: two\nsteps:\n  \
                 - name: tool\n    run: [tool-one]\n    expect:\n      stdout:\n        \
                 contains: [tool one]\n";
    let run = cli
        .call_streaming(
            "test.run",
            json!({"yaml": suite, "base_dir": avmd.data_dir(), "wait": true}),
            Duration::from_secs(300),
            &mut |_| {},
        )
        .unwrap();
    assert_eq!(run["state"], "passed", "{run:#}");
    assert_eq!(sha512(&base), before, "the first template's disk changed");

    // From the top down only.
    let err = cli
        .call("template.delete", json!({"template": "one"}))
        .unwrap_err()
        .to_string();
    assert!(err.contains("\"two\""), "{err}");
    for vm in ["g1", "g2", "c1"] {
        let _ = cli.call("vm.force_stop", json!({"vm": vm}));
        cli.call("vm.delete", json!({"vm": vm})).unwrap();
    }
    for t in ["two", "one", "deb"] {
        cli.call("template.delete", json!({"template": t})).unwrap();
    }
}

#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR, AVM_TEST_IMAGE, AVM_TEST_GUEST_TOOLS and ssh"]
fn a_vm_set_up_by_hand_becomes_a_template_and_stays_as_it_is() {
    let (avmd, mut cli) = start("lyv");
    let vm = cli
        .call(
            "vm.create_from_template",
            json!({"name": "work", "template": "deb", "disk_size_bytes": 8u64 << 30}),
        )
        .unwrap();
    start_vm(&mut cli, "work");
    cli.call_with_timeout(
        "guest.set_password",
        json!({"vm": "work", "password": "avmtest1"}),
        Duration::from_secs(60),
    )
    .unwrap();
    sh(
        &mut cli,
        "work",
        "echo 'by hand' > ~/made && sudo systemctl disable fstrim.timer",
    );
    // File by file: A-VM's own host key ends without a line break.
    let identity = "cat /etc/machine-id; \
                    for f in /etc/ssh/ssh_host_*.pub; do cut -d' ' -f2 $f; done; \
                    grep . ~/.ssh/authorized_keys | cut -d' ' -f2";
    let of_work = sh(&mut cli, "work", identity);
    stop(&mut cli, "work");
    cli.call_with_timeout(
        "snapshot.create",
        json!({"vm": "work", "name": "before"}),
        Duration::from_secs(60),
    )
    .unwrap();
    let disk = Path::new(vm["config"]["system_disk"]["path"].as_str().unwrap());
    let before = sha512(disk);

    let made = build(&mut cli, json!({"name": "mine", "from_vm": "work"}));
    assert_eq!(made["state"], "ready", "{made:#}");
    assert_eq!(made["parent"], "deb");
    assert_eq!(made["size_bytes"], 8u64 << 30);
    assert_eq!(sha512(disk), before, "the VM's disk changed");

    // The VM goes on as it was, next to one from the template.
    cli.call(
        "vm.create_from_template",
        json!({"name": "next", "template": "mine"}),
    )
    .unwrap();
    std::thread::scope(|s| {
        for vm in ["work", "next"] {
            let mut cli = avmd.client(ClientKind::Cli);
            s.spawn(move || start_vm(&mut cli, vm));
        }
    });
    assert_eq!(sh(&mut cli, "work", identity), of_work);

    // Without cloud-init, nobody would get into the VMs of the template.
    let off = "/etc/cloud/cloud-init.disabled";
    sh(&mut cli, "work", &format!("sudo touch {off}"));
    let (code, printed) = seal(&mut cli, "work", "true");
    assert_ne!(code, 0, "{printed}");
    assert!(printed.contains("cloud-init is turned off"), "{printed}");
    assert!(!printed.contains("sealed"), "{printed}");
    assert_eq!(sh(&mut cli, "work", identity), of_work);
    sh(&mut cli, "work", &format!("sudo rm {off}"));
    let locked = |cli: &mut Client, vm| sh(cli, vm, "sudo passwd -S avm | cut -d' ' -f2");
    assert_eq!(locked(&mut cli, "work"), "P");

    assert_eq!(
        sh(&mut cli, "next", "cat ~/made; hostname"),
        "by hand\nnext"
    );
    let timer = "systemctl is-enabled fstrim.timer || true";
    assert_eq!(sh(&mut cli, "next", timer), "disabled");
    // Nothing that lets somebody in, and no identity, came along.
    assert_eq!(locked(&mut cli, "next"), "L");
    let of_next = sh(&mut cli, "next", identity);
    assert_eq!(of_next.lines().next().unwrap().len(), 32, "{of_next}");
    // The machine id, a host key and one key for A-VM. Debian makes more
    // host keys, but only at a system's very first start.
    assert_eq!(of_next.lines().count(), 3, "{of_next}");
    for line in of_next.lines() {
        assert!(!of_work.contains(line), "{line}\n{of_work}");
    }

    // The password's hash stays in no file, a backup included.
    let hashes = "cat /etc/shadow* | grep -c '^avm:[$]' || true";
    assert_eq!(
        sh(&mut cli, "work", &format!("sudo sh -c \"{hashes}\"")),
        "1"
    );
    let (code, printed) = seal(&mut cli, "work", hashes);
    assert_eq!((code, printed.as_str()), (0, "sealed\n0\n"));

    for vm in ["work", "next"] {
        cli.call("vm.force_stop", json!({"vm": vm})).unwrap();
        cli.call("vm.delete", json!({"vm": vm})).unwrap();
    }
    for t in ["mine", "deb"] {
        cli.call("template.delete", json!({"template": t})).unwrap();
    }
}

#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR, AVM_TEST_IMAGE, AVM_TEST_GUEST_TOOLS and ssh"]
fn a_layer_that_cannot_be_made_says_why() {
    let (avmd, mut cli) = start("lyf");
    let error = |t: &Value| {
        assert_eq!(t["state"], "failed", "{t:#}");
        let dir = Path::new(t["disk_path"].as_str().unwrap())
            .parent()
            .unwrap();
        assert!(!dir.join("base.qcow2").exists());
        assert!(!dir.join("build_key").exists());
        assert!(!dir.join("build-seed").exists());
        let error = t["error"].as_str().unwrap().to_owned();
        eprintln!("error: {error}");
        error
    };

    // Without a network the package manager cannot help.
    let t = layer(
        &avmd,
        &mut cli,
        "fails",
        "deb",
        "echo looking for it\nsudo apt-get install -y no-such-package\n",
    );
    let why = error(&t);
    assert!(why.contains("exit code 100"), "{why}");
    assert!(why.contains("no-such-package"), "{why}");

    // A script that restarts the guest loses its session.
    let t = layer(
        &avmd,
        &mut cli,
        "restarts",
        "deb",
        "sudo systemctl reboot\nsleep 60\n",
    );
    let why = error(&t);
    assert!(why.contains("must not restart"), "{why}");

    // Stopped in the middle.
    let setup = script_file(&avmd, "sleeps", "echo sleeping\nsleep 600\n");
    let created = cli
        .call(
            "template.create",
            json!({"name": "sleeps", "from": "deb", "setup": setup}),
        )
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        let t = cli
            .call("template.show", json!({"template": created["id"]}))
            .unwrap();
        if t["progress"].as_str().unwrap().ends_with(": sleeping") {
            break;
        }
        assert!(Instant::now() < deadline, "{t:#}");
        std::thread::sleep(Duration::from_millis(200));
    }
    let started = Instant::now();
    cli.call_with_timeout(
        "template.delete",
        json!({"template": "sleeps", "stop_build": true}),
        Duration::from_secs(60),
    )
    .unwrap();
    eprintln!(
        "stop {{\"seconds\": {:.1}}}",
        started.elapsed().as_secs_f64()
    );
    assert!(started.elapsed() < Duration::from_secs(20));
    assert!(!Path::new(created["disk_path"].as_str().unwrap()).exists());
}
