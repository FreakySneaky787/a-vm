// SPDX-License-Identifier: Apache-2.0

//! Commands and file transfers in a Windows guest through a real `avmd`
//! (Phase 2 slice 7, ADR-0021).
//!
//! Building a Windows template takes about 40 min, so this test uses one
//! that exists: `AVM_TEST_WINDOWS_DATA_DIR` is an A-VM data directory with
//! a ready Windows template named `AVM_TEST_WINDOWS_TEMPLATE` (default
//! `win11`), built with `avm template create --iso`. Never point it at real
//! data: the tests create VMs there whose names start with `wt`, and delete
//! them at the end. They share the directory, so run one at a time.
//! Also needs `AVM_TEST_QEMU_DIR` and the host's OpenSSH client.

mod common;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use avm_domain::ClientKind;
use avm_ipc::Client;
use common::TestAvmd;
use serde_json::{Value, json};

const VM: &str = "wt7";

fn env_path(name: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(name).unwrap_or_else(|| panic!("{name} is not set")))
}

fn b64(v: &Value) -> Vec<u8> {
    avm_guest::encoding::base64_decode(v["base64"].as_str().unwrap()).unwrap()
}

fn text(v: &Value) -> String {
    String::from_utf8_lossy(&b64(v)).into_owned()
}

fn exec(cli: &mut Client, mut params: Value) -> Value {
    params["vm"] = json!(VM);
    cli.call_with_timeout("guest.exec", params, Duration::from_secs(180))
        .unwrap()
}

/// Whether a `PING.EXE` runs in the guest.
fn pings(cli: &mut Client) -> bool {
    let r = exec(
        cli,
        json!({"program": "tasklist", "args": ["/fi", "imagename eq PING.EXE", "/nh"]}),
    );
    text(&r["stdout"]).contains("PING.EXE")
}

/// Every file and directory below `root`, with file contents.
fn tree(root: &std::path::Path) -> Vec<(String, Option<Vec<u8>>)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if path.is_dir() {
                out.push((rel, None));
                stack.push(path);
            } else {
                out.push((rel, Some(std::fs::read(&path).unwrap())));
            }
        }
    }
    out.sort();
    out
}

/// Removes the test VM, also one left by an earlier failed run.
fn remove_vm(cli: &mut Client) {
    let _ = cli.call("vm.force_stop", json!({"vm": VM}));
    let _ = cli.call("vm.delete", json!({"vm": VM}));
}

#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR, AVM_TEST_WINDOWS_DATA_DIR with a ready Windows template, and ssh"]
fn runs_commands_and_moves_files_in_a_windows_guest() {
    let qemu = env_path("AVM_TEST_QEMU_DIR");
    let data = env_path("AVM_TEST_WINDOWS_DATA_DIR");
    let template =
        std::env::var("AVM_TEST_WINDOWS_TEMPLATE").unwrap_or_else(|_| "win11".to_owned());
    let avmd = TestAvmd::start_with_data("wg7", &qemu, &data);
    let mut cli = avmd.client(ClientKind::Cli);
    remove_vm(&mut cli);
    cli.call(
        "vm.create_from_template",
        json!({"name": VM, "template": template}),
    )
    .unwrap();
    cli.call("vm.start", json!({"vm": VM})).unwrap();
    let started = Instant::now();
    cli.call_with_timeout(
        "vm.wait_ready",
        json!({"vm": VM, "timeout_secs": 600}),
        Duration::from_secs(660),
    )
    .unwrap();
    eprintln!(
        "windows-ready {{\"seconds\": {:.1}}}",
        started.elapsed().as_secs_f64()
    );

    // The account's password, for console logins: Windows accepts it.
    let secret = "Pa ss'w0rd$(x)";
    let started = Instant::now();
    let set = cli
        .call_with_timeout(
            "guest.set_password",
            json!({"vm": VM, "password": secret}),
            Duration::from_secs(120),
        )
        .unwrap();
    eprintln!(
        "windows-set-password {{\"seconds\": {:.1}}}",
        started.elapsed().as_secs_f64()
    );
    let user = set["user"].as_str().unwrap().to_owned();
    let valid = |cli: &mut Client, password: &str| {
        let script = format!(
            "Add-Type -AssemblyName System.DirectoryServices.AccountManagement; \
             $c = New-Object System.DirectoryServices.AccountManagement.PrincipalContext('Machine'); \
             if ($c.ValidateCredentials('{user}', [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{}')))) {{ exit 0 }} else {{ exit 1 }}",
            avm_guest::encoding::base64_encode(password.as_bytes())
        );
        exec(cli, json!({"shell": "powershell", "program": script}))["exit_code"] == 0
    };
    assert!(valid(&mut cli, secret));
    assert!(!valid(&mut cli, "something else"));

    // A program with arguments, directory, environment and exit code.
    let started = Instant::now();
    let r = exec(
        &mut cli,
        json!({"program": "cmd.exe", "args": ["/d", "/c", "echo %X%& cd& echo err 1>&2& exit 5"],
               "cwd": "C:\\Windows", "env": {"X": "a b"}}),
    );
    eprintln!(
        "windows-exec-roundtrip {{\"seconds\": {:.2}}}",
        started.elapsed().as_secs_f64()
    );
    assert_eq!(r["outcome"], "exited");
    assert_eq!(r["exit_code"], 5);
    assert_eq!(text(&r["stdout"]), "a b\r\nC:\\Windows\r\n");
    assert_eq!(text(&r["stderr"]), "err \r\n");
    let r = exec(&mut cli, json!({"program": "cmd.exe", "cwd": "C:\\nope"}));
    assert_eq!(r["exit_code"], 126);
    let r = exec(&mut cli, json!({"program": "no-such-program.exe"}));
    assert_eq!(r["exit_code"], 127);
    // A relative path starts in the command's folder, as in a Linux guest.
    let make = "$d = 'my work\\out'; New-Item -ItemType Directory -Force $d | Out-Null; \
                Copy-Item $env:SystemRoot\\System32\\whoami.exe $d\\tool.exe; \
                Copy-Item $env:SystemRoot\\System32\\whoami.exe at-home.exe";
    exec(&mut cli, json!({"shell": "powershell", "program": make}));
    for (program, cwd, code) in [
        ("out/tool.exe", "my work", 0),
        (".\\out\\tool.exe", "my work", 0),
        ("out/tool", "my work", 0),
        ("my work/out/tool.exe", "", 0),
        // As before: one that is only in the home folder is found there.
        ("./at-home.exe", "my work", 0),
        ("out/none.exe", "my work", 127),
    ] {
        let mut command = json!({"program": program});
        if !cwd.is_empty() {
            command["cwd"] = json!(cwd);
        }
        let r = exec(&mut cli, command);
        assert_eq!(r["exit_code"], code, "{program}: {}", text(&r["stderr"]));
    }

    // A PowerShell script, with its error stream.
    let r = exec(
        &mut cli,
        json!({"shell": "powershell",
               "program": "$PSVersionTable.PSVersion.Major; [Console]::Error.WriteLine('oops'); exit 7"}),
    );
    assert_eq!(r["exit_code"], 7);
    assert_eq!(text(&r["stdout"]).trim(), "5");
    assert!(text(&r["stderr"]).contains("oops"));
    // Errors stop it (GitHub Actions' rule): nothing after them runs.
    let r = exec(
        &mut cli,
        json!({"shell": "powershell",
               "program": "Write-Error 'oops'; 'after'; exit 7"}),
    );
    assert_eq!(r["exit_code"], 1);
    assert!(!text(&r["stdout"]).contains("after"));
    assert!(text(&r["stderr"]).contains("oops"));
    // A script that ends after a native program ends with its exit code.
    let r = exec(
        &mut cli,
        json!({"shell": "powershell", "program": "cmd /c exit 9"}),
    );
    assert_eq!(r["exit_code"], 9);

    // A bash script in a guest without Git Bash fails with the message
    // (bash_without_git_bash_fails_with_the_message).
    let r = exec(&mut cli, json!({"shell": "bash", "program": "echo hi"}));
    assert_eq!(r["exit_code"], 127, "{r:#}");
    assert!(
        text(&r["stderr"]).contains(avm_guest::WINDOWS_NO_GIT_BASH),
        "{}",
        text(&r["stderr"])
    );

    // Files: a tree with awkward names, empty entries and 64 MiB of
    // random data goes up (without `target`) and comes back unchanged.
    let host = std::env::temp_dir().join(format!("avm-wg7-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&host);
    let src = host.join("src");
    std::fs::create_dir_all(src.join("sub/empty")).unwrap();
    std::fs::create_dir_all(src.join("target")).unwrap();
    std::fs::write(src.join("target/skip.o"), b"x").unwrap();
    std::fs::write(src.join("Grüße €.txt"), "ü".as_bytes()).unwrap();
    std::fs::write(src.join("it's $x.txt"), b"q").unwrap();
    std::fs::write(src.join("empty.txt"), b"").unwrap();
    std::fs::write(
        src.join("argv.ps1"),
        b"foreach ($a in $args) { '[' + $a + ']' }\r\n",
    )
    .unwrap();
    let mut big = vec![0u8; 64 << 20];
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    for chunk in big.chunks_mut(8) {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        chunk.copy_from_slice(&x.to_le_bytes()[..chunk.len()]);
    }
    std::fs::write(src.join("sub/big.bin"), &big).unwrap();
    let started = Instant::now();
    let up = cli
        .call_with_timeout(
            "guest.upload",
            json!({"vm": VM, "source": src, "dest": "C:\\Users\\avm\\wg7\\src", "exclude": ["target"]}),
            Duration::from_secs(600),
        )
        .unwrap();
    eprintln!(
        "windows-upload-64mib {{\"seconds\": {:.1}}}",
        started.elapsed().as_secs_f64()
    );
    assert_eq!(
        (up["files"].as_u64(), up["excluded"].as_u64()),
        (Some(5), Some(1))
    );

    // Arguments arrive as given (the uploaded script prints them).
    let words = [
        "a b",
        "he said \"hi\"",
        "C:\\dir\\",
        "",
        "x\\\"y",
        "ü€",
        "%PATH%",
    ];
    let mut args = vec![
        "-NoProfile".to_owned(),
        "-ExecutionPolicy".to_owned(),
        "Bypass".to_owned(),
        "-File".to_owned(),
        "wg7\\src\\argv.ps1".to_owned(),
    ];
    args.extend(words.iter().map(|w| (*w).to_owned()));
    let r = exec(&mut cli, json!({"program": "powershell.exe", "args": args}));
    assert_eq!(r["exit_code"], 0, "{}", text(&r["stderr"]));
    let printed: Vec<String> = text(&r["stdout"]).lines().map(str::to_owned).collect();
    // The console code page may mangle non-ASCII output; compare the rest.
    for (word, line) in words.iter().zip(&printed) {
        if word.is_ascii() {
            assert_eq!(line, &format!("[{word}]"));
        }
    }
    assert_eq!(printed.len(), words.len(), "{printed:?}");

    let started = Instant::now();
    let back = host.join("back");
    let down = cli
        .call_with_timeout(
            "guest.download",
            json!({"vm": VM, "source": "wg7/src", "dest": back}),
            Duration::from_secs(600),
        )
        .unwrap();
    eprintln!(
        "windows-download-64mib {{\"seconds\": {:.1}}}",
        started.elapsed().as_secs_f64()
    );
    assert_eq!(down["files"].as_u64(), Some(5));
    std::fs::remove_dir_all(src.join("target")).unwrap();
    assert!(tree(&src) == tree(&back), "the copy differs");
    // A non-empty target is refused, a missing guest path is reported.
    assert!(
        cli.call(
            "guest.download",
            json!({"vm": VM, "source": "wg7/src", "dest": back})
        )
        .is_err()
    );
    let e = cli
        .call(
            "guest.download",
            json!({"vm": VM, "source": "wg7/nope", "dest": host.join("nope")}),
        )
        .unwrap_err();
    assert!(e.to_string().contains("No such file"), "{e}");
    assert!(!host.join("nope").exists());
    std::fs::remove_dir_all(&host).unwrap();

    // A timeout ends the command's whole process tree in the guest.
    let started = Instant::now();
    let r = exec(
        &mut cli,
        json!({"program": "cmd.exe", "args": ["/d", "/c", "ping -n 300 127.0.0.1 >nul & echo never"],
               "timeout_secs": 5}),
    );
    assert_eq!(r["outcome"], "timed_out");
    assert!(started.elapsed() < Duration::from_secs(20));
    std::thread::sleep(Duration::from_secs(1));
    assert!(!pings(&mut cli), "a ping survived the timeout");

    // Cancelled from a second connection.
    let mut other = avmd.client(ClientKind::Cli);
    let (tx, rx) = std::sync::mpsc::channel();
    let runner = std::thread::spawn(move || {
        other
            .call_streaming(
                "guest.exec",
                json!({"vm": VM, "program": "ping", "args": ["-n", "300", "127.0.0.1"], "stream": true}),
                Duration::from_secs(120),
                &mut |n| {
                    if n.method == "guest.exec_started" {
                        let _ = tx.send(n.params["exec_id"].as_str().unwrap().to_owned());
                    }
                },
            )
            .unwrap()
    });
    let exec_id = rx.recv_timeout(Duration::from_secs(60)).unwrap();
    std::thread::sleep(Duration::from_secs(4));
    cli.call("guest.cancel", json!({"exec_id": exec_id}))
        .unwrap();
    let r = runner.join().unwrap();
    assert_eq!(r["outcome"], "cancelled");
    std::thread::sleep(Duration::from_secs(1));
    assert!(!pings(&mut cli), "a ping survived the cancel");

    // 20 MiB of output, streamed.
    let total = 20u64 << 20;
    let mut streamed = 0u64;
    let r = cli
        .call_streaming(
            "guest.exec",
            json!({"vm": VM, "shell": "powershell", "stream": true, "program":
                "$b = New-Object byte[] 1048576; $o = [Console]::OpenStandardOutput(); \
                 for ($i = 0; $i -lt 20; $i++) { $o.Write($b, 0, $b.Length) }; $o.Flush()"}),
            Duration::from_secs(300),
            &mut |n| {
                if n.method == "guest.output" {
                    streamed +=
                        avm_guest::encoding::base64_decode(n.params["base64"].as_str().unwrap())
                            .unwrap()
                            .len() as u64;
                }
            },
        )
        .unwrap();
    assert_eq!(r["exit_code"], 0);
    assert_eq!(streamed, total);

    // The audit log never has arguments or scripts.
    let events = cli.call("audit.list", json!({"limit": 50})).unwrap();
    for e in events.as_array().unwrap() {
        let d = e["detail"].as_str().unwrap_or_default();
        assert!(
            !d.contains("a b") && !d.contains("oops") && !d.contains("ping -n"),
            "{d}"
        );
    }
    let _ = exec(
        &mut cli,
        json!({"program": "cmd.exe", "args": ["/d", "/c", "rd /s /q wg7"]}),
    );
    remove_vm(&mut cli);
}

/// A command in `vm`'s PowerShell; its output, trimmed.
fn powershell(cli: &mut Client, vm: &str, script: &str) -> String {
    let r = cli
        .call_with_timeout(
            "guest.exec",
            json!({"vm": vm, "shell": "powershell", "program": script}),
            Duration::from_secs(180),
        )
        .unwrap();
    assert_eq!(r["exit_code"], 0, "{script}: {}", text(&r["stderr"]));
    text(&r["stdout"]).trim().to_owned()
}

fn start_ready(cli: &mut Client, vm: &str) {
    cli.call("vm.start", json!({"vm": vm})).unwrap();
    let ready = cli
        .call_with_timeout(
            "vm.wait_ready",
            json!({"vm": vm, "timeout_secs": 600}),
            Duration::from_secs(660),
        )
        .unwrap();
    eprintln!("{vm}-ready {{\"seconds\": {}}}", ready["seconds"]);
}

/// Shuts Windows down from inside (its ACPI button is not reliable), so
/// that what was written is on the disk.
fn stop(cli: &mut Client, vm: &str) {
    powershell(cli, vm, "shutdown.exe /s /t 1");
    let deadline = Instant::now() + Duration::from_secs(240);
    while cli.call("vm.show", json!({"vm": vm})).unwrap()["state"] != "stopped" {
        assert!(Instant::now() < deadline, "{vm} does not stop");
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// Snapshots and a clone of a Windows VM (ADR-0035).
#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR, AVM_TEST_WINDOWS_DATA_DIR with a ready Windows template, and ssh"]
fn a_windows_vm_goes_back_and_its_clone_is_ready() {
    let qemu = env_path("AVM_TEST_QEMU_DIR");
    let data = env_path("AVM_TEST_WINDOWS_DATA_DIR");
    let template =
        std::env::var("AVM_TEST_WINDOWS_TEMPLATE").unwrap_or_else(|_| "win11".to_owned());
    let avmd = TestAvmd::start_with_data("wg8", &qemu, &data);
    let mut cli = avmd.client(ClientKind::Cli);
    let remove = |cli: &mut Client| {
        for vm in ["wt8c", "wt8"] {
            let _ = cli.call("vm.force_stop", json!({"vm": vm}));
            let _ = cli.call("vm.delete", json!({"vm": vm}));
        }
    };
    remove(&mut cli);
    cli.call(
        "vm.create_from_template",
        json!({"name": "wt8", "template": template}),
    )
    .unwrap();
    start_ready(&mut cli, "wt8");
    powershell(&mut cli, "wt8", "Set-Content keep.txt first");
    stop(&mut cli, "wt8");
    cli.call("snapshot.create", json!({"vm": "wt8", "name": "before"}))
        .unwrap();

    start_ready(&mut cli, "wt8");
    powershell(&mut cli, "wt8", "Remove-Item keep.txt");
    stop(&mut cli, "wt8");
    cli.call(
        "snapshot.restore",
        json!({"vm": "wt8", "snapshot": "before", "snapshot_first": true}),
    )
    .unwrap();

    let started = Instant::now();
    let copy = cli
        .call_with_timeout(
            "vm.clone",
            json!({"vm": "wt8", "name": "wt8c"}),
            Duration::from_secs(600),
        )
        .unwrap();
    let path = copy["disks"][0]["path"].as_str().unwrap();
    eprintln!(
        "windows-clone {{\"seconds\": {:.1}, \"bytes\": {}}}",
        started.elapsed().as_secs_f64(),
        std::fs::metadata(path).unwrap().len()
    );

    // Both at once; the file is back in the one and came along to the other.
    start_ready(&mut cli, "wt8");
    start_ready(&mut cli, "wt8c");
    assert_eq!(powershell(&mut cli, "wt8", "Get-Content keep.txt"), "first");
    powershell(&mut cli, "wt8c", "Set-Content keep.txt changed");
    assert_eq!(powershell(&mut cli, "wt8", "Get-Content keep.txt"), "first");
    assert_eq!(
        powershell(&mut cli, "wt8c", "Get-Content keep.txt"),
        "changed"
    );
    remove(&mut cli);
}

/// A template made from the Windows template with a setup script (ADR-0038):
/// two VMs of it have what the script did. The script restarts nothing and
/// loads nothing.
/// Builds a template and returns it, ready.
fn build(cli: &mut Client, request: Value) -> Value {
    let started = Instant::now();
    let created = cli.call("template.create", request).unwrap();
    let mut last = String::new();
    let made = loop {
        let t = cli
            .call("template.show", json!({"template": created["id"]}))
            .unwrap();
        if t["state"] != "building" {
            break t;
        }
        let progress = t["progress"].as_str().unwrap_or_default();
        if progress != last {
            eprintln!("  {:.0} s: {progress}", started.elapsed().as_secs_f64());
            progress.clone_into(&mut last);
        }
        assert!(started.elapsed() < Duration::from_secs(30 * 60), "{t:#}");
        std::thread::sleep(Duration::from_millis(500));
    };
    assert_eq!(made["state"], "ready", "{made:#}");
    eprintln!(
        "windows-build {{\"name\": {}, \"seconds\": {:.1}, \"bytes\": {}}}",
        made["name"],
        started.elapsed().as_secs_f64(),
        std::fs::metadata(made["disk_path"].as_str().unwrap())
            .unwrap()
            .len()
    );
    made
}

/// Whether Windows accepts `password` for the guest account of `vm`.
fn accepts(cli: &mut Client, vm: &str, password: &str) -> bool {
    // Not in the script's text: Windows would write it into its event log.
    let script = "Add-Type -AssemblyName System.DirectoryServices.AccountManagement; \
         $c = New-Object System.DirectoryServices.AccountManagement.PrincipalContext('Machine'); \
         $c.ValidateCredentials($env:USERNAME, $env:PASSWORD)";
    let params = json!({"vm": vm, "program": script, "shell": "powershell",
        "env": {"PASSWORD": password}});
    let done = cli.call_with_timeout("guest.exec", params, Duration::from_secs(180));
    text(&done.unwrap()["stdout"]).trim() == "True"
}

#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR, AVM_TEST_WINDOWS_DATA_DIR with a ready Windows template, and ssh"]
fn a_windows_template_is_made_from_a_vm() {
    const SECRET: &str = "Pa55-of-the-user";
    let qemu = env_path("AVM_TEST_QEMU_DIR");
    let data = env_path("AVM_TEST_WINDOWS_DATA_DIR");
    let template =
        std::env::var("AVM_TEST_WINDOWS_TEMPLATE").unwrap_or_else(|_| "win11".to_owned());
    let avmd = TestAvmd::start_with_data("wga", &qemu, &data);
    let mut cli = avmd.client(ClientKind::Cli);
    let remove = |cli: &mut Client| {
        for vm in ["wta", "wta-next"] {
            let _ = cli.call("vm.force_stop", json!({"vm": vm}));
            let _ = cli.call("vm.delete", json!({"vm": vm}));
        }
        let _ = cli.call_with_timeout(
            "template.delete",
            json!({"template": "wta-made", "stop_build": true}),
            Duration::from_secs(120),
        );
    };
    remove(&mut cli);

    // Set up by hand, with a password that only its user knows.
    let vm = cli
        .call(
            "vm.create_from_template",
            json!({"name": "wta", "template": template}),
        )
        .unwrap();
    start_ready(&mut cli, "wta");
    cli.call_with_timeout(
        "guest.set_password",
        json!({"vm": "wta", "password": SECRET}),
        Duration::from_secs(120),
    )
    .unwrap();
    assert!(accepts(&mut cli, "wta", SECRET));
    powershell(&mut cli, "wta", "Set-Content C:\\made.txt 'by hand'");
    stop(&mut cli, "wta");
    let disk = vm["config"]["system_disk"]["path"].as_str().unwrap();
    let written = std::fs::metadata(disk).unwrap().modified().unwrap();

    let made = build(&mut cli, json!({"name": "wta-made", "from_vm": "wta"}));
    assert_eq!(made["parent"].as_str(), Some(template.as_str()));
    assert_eq!(
        std::fs::metadata(disk).unwrap().modified().unwrap(),
        written,
        "the VM's disk was written"
    );

    cli.call(
        "vm.create_from_template",
        json!({"name": "wta-next", "template": "wta-made"}),
    )
    .unwrap();
    start_ready(&mut cli, "wta-next");
    let text = powershell(&mut cli, "wta-next", "Get-Content C:\\made.txt");
    assert_eq!(text, "by hand");
    assert!(
        !accepts(&mut cli, "wta-next", SECRET),
        "the password stayed"
    );
    remove(&mut cli);
}

#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR, AVM_TEST_WINDOWS_DATA_DIR with a ready Windows template, and ssh"]
fn a_windows_template_is_made_from_a_template() {
    let qemu = env_path("AVM_TEST_QEMU_DIR");
    let data = env_path("AVM_TEST_WINDOWS_DATA_DIR");
    let template =
        std::env::var("AVM_TEST_WINDOWS_TEMPLATE").unwrap_or_else(|_| "win11".to_owned());
    let avmd = TestAvmd::start_with_data("wg9", &qemu, &data);
    let mut cli = avmd.client(ClientKind::Cli);
    let remove = |cli: &mut Client| {
        let _ = cli.call("vm.force_stop", json!({"vm": "wt9"}));
        let _ = cli.call("vm.delete", json!({"vm": "wt9"}));
        let _ = cli.call_with_timeout(
            "template.delete",
            json!({"template": "wt9-tools", "stop_build": true}),
            Duration::from_secs(120),
        );
    };
    remove(&mut cli);
    let parent = cli
        .call("template.show", json!({"template": template}))
        .unwrap();
    let base = PathBuf::from(parent["disk_path"].as_str().unwrap());
    let written = std::fs::metadata(&base).unwrap().modified().unwrap();

    let setup = std::env::temp_dir().join(format!("avm-wt9-{}.ps1", std::process::id()));
    std::fs::write(
        &setup,
        "New-Item -ItemType Directory C:\\tools | Out-Null\r\n\
         Set-Content C:\\tools\\one.cmd '@echo tool one'\r\n\
         $path = [Environment]::GetEnvironmentVariable('Path', 'Machine')\r\n\
         [Environment]::SetEnvironmentVariable('Path', \"$path;C:\\tools\", 'Machine')\r\n\
         Write-Output 'tools are there'\r\n",
    )
    .unwrap();
    let made = build(
        &mut cli,
        json!({"name": "wt9-tools", "from": template, "setup": setup}),
    );
    let _ = std::fs::remove_file(&setup);
    assert_eq!(made["parent"].as_str(), Some(template.as_str()));
    assert_eq!(
        std::fs::metadata(&base).unwrap().modified().unwrap(),
        written,
        "the parent's disk was written"
    );

    cli.call(
        "vm.create_from_template",
        json!({"name": "wt9", "template": "wt9-tools"}),
    )
    .unwrap();
    start_ready(&mut cli, "wt9");
    assert_eq!(powershell(&mut cli, "wt9", "one.cmd"), "tool one");
    // Turned off cleanly: Windows knows of no crash.
    let crashes = powershell(
        &mut cli,
        "wt9",
        "@(Get-WinEvent -FilterHashtable @{LogName='System'; Id=41,6008} \
         -ErrorAction SilentlyContinue | Where-Object TimeCreated -gt (Get-Date).AddHours(-1)).Count",
    );
    assert_eq!(crashes, "0");
    remove(&mut cli);
}

/// A window over the whole screen that writes down what the mouse and the
/// keyboard do in it.
const PROBE: &str = r#"
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
$log = Join-Path $env:USERPROFILE 'probe.log'
function Note($text) { [IO.File]::AppendAllText($log, "$text`n") }
$form = New-Object Windows.Forms.Form
$form.FormBorderStyle = 'None'
$form.WindowState = 'Maximized'
$form.TopMost = $true
$form.Add_MouseDown({ Note "down $($_.Button) $($_.X) $($_.Y) $([Windows.Forms.Control]::ModifierKeys)" })
$form.Add_MouseUp({ Note "up $($_.Button) $($_.X) $($_.Y)" })
$form.Add_MouseDoubleClick({ Note "double $($_.Button)" })
$form.Add_MouseWheel({ Note "wheel $($_.Delta)" })
$form.Add_KeyPress({ Note "char $([int]$_.KeyChar)" })
$form.Add_Shown({ $form.Activate(); Note "ready $($form.Width)x$($form.Height)" })
[Windows.Forms.Application]::Run($form)
"#;

/// The mouse and the keyboard of a Windows desktop, from outside: the login
/// with a password, a program started with the Run dialog, and every event
/// as a program in the guest sees it (ADR-0043).
#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR, AVM_TEST_WINDOWS_DATA_DIR with a ready Windows template, and ssh"]
fn mouse_and_keyboard_reach_a_windows_desktop() {
    let avmd = TestAvmd::start_with_data(
        "wgs",
        &env_path("AVM_TEST_QEMU_DIR"),
        &env_path("AVM_TEST_WINDOWS_DATA_DIR"),
    );
    let template =
        std::env::var("AVM_TEST_WINDOWS_TEMPLATE").unwrap_or_else(|_| "win11".to_owned());
    let mut cli = avmd.client(ClientKind::Cli);
    remove_vm(&mut cli);
    cli.call(
        "vm.create_from_template",
        json!({"name": VM, "template": template}),
    )
    .unwrap();
    cli.call("vm.start", json!({"vm": VM})).unwrap();
    let password = "Scr33n-Pw!";
    cli.call_with_timeout(
        "guest.set_password",
        json!({"vm": VM, "password": password, "wait_secs": 600}),
        Duration::from_secs(660),
    )
    .unwrap();
    let probe = std::env::temp_dir().join(format!("avm-probe-{}.ps1", std::process::id()));
    std::fs::write(&probe, PROBE).unwrap();
    let sent = cli.call_with_timeout(
        "guest.upload",
        json!({"vm": VM, "source": probe, "dest": "probe.ps1"}),
        Duration::from_secs(120),
    );
    let _ = std::fs::remove_file(&probe);
    sent.unwrap();
    // Keeps the pictures, to look at them by hand.
    let keep = std::env::var_os("AVM_TEST_KEEP_SCREENS").map(PathBuf::from);
    let input = |cli: &mut Client, name: &str, actions: Value| {
        let started = Instant::now();
        let done = cli
            .call_with_timeout(
                "vm.input",
                json!({"vm": VM, "actions": actions}),
                Duration::from_secs(120),
            )
            .unwrap();
        let screen = &done["screen"];
        let png = avm_guest::encoding::base64_decode(screen["png_base64"].as_str().unwrap());
        let png = png.unwrap();
        eprintln!(
            "windows-input {name} {{\"seconds\": {:.1}, \"still\": {}, \"png_bytes\": {}}}",
            started.elapsed().as_secs_f64(),
            screen["still"],
            png.len()
        );
        if let Some(dir) = &keep {
            std::fs::write(dir.join(format!("{name}.png")), &png).unwrap();
        }
        (screen["width"].clone(), screen["height"].clone())
    };
    let wait_for = |cli: &mut Client, what: &str, script: &str| -> String {
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            let r = exec(cli, json!({"shell": "powershell", "program": script}));
            if r["exit_code"] == 0 {
                return text(&r["stdout"]);
            }
            assert!(Instant::now() < deadline, "no {what}");
            std::thread::sleep(Duration::from_secs(2));
        }
    };

    // The lock screen, the password, the desktop.
    input(
        &mut cli,
        "login",
        json!([{"keys": ["spc"]}, {"wait": 2000}, {"type": password}, {"keys": ["ret"]}]),
    );
    wait_for(
        &mut cli,
        "desktop",
        "if (-not (Get-Process explorer -ErrorAction SilentlyContinue)) { exit 1 }",
    );
    std::thread::sleep(Duration::from_secs(5));
    input(
        &mut cli,
        "run",
        json!([
            {"keys": ["meta_l-r"]},
            {"wait": 2000},
            {"type": "powershell -ExecutionPolicy Bypass -WindowStyle Hidden -File probe.ps1\n"},
        ]),
    );
    let read = "$log = Join-Path $env:USERPROFILE 'probe.log'; \
                if (-not (Test-Path $log)) { exit 1 }; Get-Content $log";
    wait_for(&mut cli, "window of the probe", read);

    let all: String = (' '..='~').chain(['\t', '\n']).collect();
    let (width, height) = input(
        &mut cli,
        "probe",
        json!([
            {"click": [0, 0]},
            {"click": {"at": [301, 202], "button": "right"}},
            {"wait": 700},
            {"click": {"at": [50, 60], "count": 2}},
            {"wait": 700},
            {"click": {"at": [70, 80], "hold": ["ctrl", "shift"]}},
            {"wait": 700},
            {"drag": {"from": [100, 100], "to": [640, 333]}},
            {"scroll": {"at": [400, 300], "down": 3}},
            {"scroll": {"at": [400, 300], "up": 1}},
            {"type": all},
        ]),
    );
    let log = wait_for(&mut cli, "log of the probe", read);
    // Windows adds up turns of the wheel that a busy program has not fetched.
    let lines: Vec<&str> = log
        .lines()
        .flat_map(|l| match l {
            "wheel -240" => vec!["wheel -120"; 2],
            "wheel -360" => vec!["wheel -120"; 3],
            l => vec![l],
        })
        .collect();
    let mut expected: Vec<String> = [
        &format!("ready {width}x{height}"),
        "down Left 0 0 None",
        "up Left 0 0",
        "down Right 301 202 None",
        "up Right 301 202",
        "down Left 50 60 None",
        "up Left 50 60",
        "down Left 50 60 None",
        "double Left",
        "up Left 50 60",
        "down Left 70 80 Shift, Control",
        "up Left 70 80",
        "down Left 100 100 None",
        "up Left 640 333",
        "wheel -120",
        "wheel -120",
        "wheel -120",
        "wheel 120",
    ]
    .iter()
    .map(|l| (*l).to_owned())
    .collect();
    // Enter arrives as a carriage return.
    expected.extend(all.chars().map(|c| {
        let c = if c == '\n' { '\r' } else { c };
        format!("char {}", u32::from(c))
    }));
    assert_eq!(lines, expected);
    let corner = json!([width, height]);
    let e = cli
        .call(
            "vm.input",
            json!({"vm": VM, "actions": [{"click": corner}]}),
        )
        .unwrap_err();
    assert!(e.to_string().contains("outside"), "{e}");
    remove_vm(&mut cli);
}

/// A lock screen with nothing in the way, or Windows' message about a wrong
/// password: the state that `guest.login` has to deal with.
fn lock(agent: &mut Client, vm: &str) {
    let args = ["user32.dll,LockWorkStation"];
    agent
        .call_with_timeout(
            "guest.open",
            json!({"vm": vm, "program": "rundll32.exe", "args": args, "screen": false}),
            Duration::from_secs(60),
        )
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let script = "@(Get-Process LogonUI -ErrorAction SilentlyContinue).Count";
    while powershell(agent, vm, script) == "0" {
        assert!(Instant::now() < deadline, "the desktop does not lock");
    }
}

/// Whether `$env:NEEDLE` is in a script that Windows PowerShell wrote into
/// the guest's event log, as it is or as base64 in it.
const IN_THE_EVENT_LOG: &str = r#"
function Holds([string]$text, [int]$deep) {
  if ($text.Contains($env:NEEDLE)) { return $true }
  if ($deep -eq 0) { return $false }
  foreach ($m in [regex]::Matches($text, '[A-Za-z0-9+/]{8,}={0,2}')) {
    try { $inner = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($m.Value)) } catch { continue }
    if (Holds $inner ($deep - 1)) { return $true }
  }
  return $false
}
$which = @{ LogName = 'Microsoft-Windows-PowerShell/Operational'; Id = 4103, 4104 }
$texts = Get-WinEvent -FilterHashtable $which -ErrorAction SilentlyContinue | ForEach-Object Message | Select-Object -Unique
@($texts | Where-Object { Holds $_ 3 }).Count -gt 0
"#;

/// `guest.login` and `guest.open` (ADR-0043): the desktop of a VM that an
/// agent made, of one that became the user's, and programs on it.
#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR, AVM_TEST_WINDOWS_DATA_DIR with a ready Windows template, and ssh"]
fn a_desktop_opens_and_programs_run_on_it() {
    const VM: &str = "wtd";
    let avmd = TestAvmd::start_with_data(
        "wgd",
        &env_path("AVM_TEST_QEMU_DIR"),
        &env_path("AVM_TEST_WINDOWS_DATA_DIR"),
    );
    let template =
        std::env::var("AVM_TEST_WINDOWS_TEMPLATE").unwrap_or_else(|_| "win11".to_owned());
    let mut user = avmd.client(ClientKind::Cli);
    let mut agent = avmd.client(ClientKind::Mcp);
    let remove = |user: &mut Client| {
        let _ = user.call("vm.force_stop", json!({"vm": VM}));
        let _ = user.call("vm.delete", json!({"vm": VM}));
    };
    remove(&mut user);
    let new = json!({"name": VM, "template": template});
    agent.call("vm.create_from_template", new).unwrap();
    start_ready(&mut agent, VM);

    // Keeps the pictures, to look at them by hand.
    let keep = std::env::var_os("AVM_TEST_KEEP_SCREENS").map(PathBuf::from);
    let shown = |name: &str, done: &Value, started: Instant| -> usize {
        let png = avm_guest::encoding::base64_decode(
            done["screen"]["png_base64"]
                .as_str()
                .unwrap_or_else(|| panic!("{name}: no picture: {}", done["screen_error"])),
        )
        .unwrap();
        eprintln!(
            "windows-desktop {name} {{\"seconds\": {:.1}, \"opened\": {}, \"png_bytes\": {}}}",
            started.elapsed().as_secs_f64(),
            done["opened"],
            png.len()
        );
        if let Some(dir) = &keep {
            std::fs::write(dir.join(format!("{name}.png")), &png).unwrap();
        }
        png.len()
    };
    let login = |cli: &mut Client, name: &str, password: Option<&str>| {
        let mut params = json!({"vm": VM});
        if let Some(password) = password {
            params["password"] = json!(password);
        }
        let started = Instant::now();
        let done = cli.call_with_timeout("guest.login", params, Duration::from_secs(200));
        done.map(|done| {
            let bytes = shown(name, &done, started);
            (done["opened"].as_bool().unwrap(), bytes)
        })
    };
    let open = |cli: &mut Client, name: &str, mut params: Value| {
        params["vm"] = json!(VM);
        let started = Instant::now();
        let done = cli.call_with_timeout("guest.open", params, Duration::from_secs(120));
        done.inspect(|done| {
            shown(name, done, started);
        })
    };
    let typed = |cli: &mut Client, actions: Value| {
        let params = json!({"vm": VM, "actions": actions, "screen": false});
        cli.call_with_timeout("vm.input", params, Duration::from_secs(120))
            .unwrap();
    };

    // The agent's own VM needs no password, right after its first start
    // too. A VM from an older template may have logged in by itself.
    login(&mut agent, "first", None).unwrap();
    let (opened, bytes) = login(&mut agent, "again", None).unwrap();
    assert!(!opened, "it is open");
    eprintln!("{VM}-first-picture {bytes}");

    // A program with a window: text typed into it arrives in its file.
    powershell(
        &mut agent,
        VM,
        "New-Item -ItemType Directory work | Out-Null; Set-Content work\\notes.txt '' -NoNewline; \
         Set-Content work\\tool.cmd '@(set TOKEN & cd & echo %1) > said.txt'",
    );
    let done = open(
        &mut agent,
        "notepad",
        json!({"program": "notepad.exe", "args": ["notes.txt"], "cwd": "work"}),
    )
    .unwrap();
    assert_eq!(done["asks"], false);
    assert!(done["pid"].is_u64(), "{done}");
    typed(
        &mut agent,
        json!([{"type": "Hello from A-VM (1)!"}, {"keys": ["ctrl-s"]}, {"wait": 1500}]),
    );
    let read = "Get-Content work\\notes.txt -Raw";
    assert_eq!(powershell(&mut agent, VM, read), "Hello from A-VM (1)!");

    // A program of the working directory, its environment and an argument
    // with a blank; and it goes on after the call.
    let tool = json!({"program": "tool.cmd", "args": ["a b"], "cwd": "work",
        "env": {"TOKEN": "s3cret'\" %PATH%"}});
    open(&mut agent, "tool", tool).unwrap();
    let said = powershell(
        &mut agent,
        VM,
        "for ($i = 0; $i -lt 50 -and -not (Test-Path work\\said.txt); $i++) { \
         Start-Sleep -Milliseconds 200 }; Start-Sleep 1; Get-Content work\\said.txt",
    );
    let said: Vec<&str> = said.lines().map(str::trim_end).collect();
    assert_eq!(said[0], "TOKEN=s3cret'\" %PATH%");
    assert!(said[1].ends_with("\\work"), "{said:?}");
    assert_eq!(said[2], "\"a b\"");

    // What cannot start says why.
    let e = open(&mut agent, "none", json!({"program": "no-such.exe"})).unwrap_err();
    assert!(e.to_string().contains("cannot find the file"), "{e}");
    let nowhere = json!({"program": "notepad.exe", "cwd": "no\\where"});
    let e = open(&mut agent, "nowhere", nowhere).unwrap_err();
    assert!(e.to_string().contains("no such directory"), "{e}");
    // A program that wants administrator rights: Windows asks first.
    let done = open(&mut agent, "asks", json!({"program": "regedit.exe"})).unwrap();
    assert_eq!(done["asks"], true, "{done}");
    typed(&mut agent, json!([{"keys": ["esc"]}, {"wait": 1500}]));
    // With a yes it starts after all, although the call is over.
    let done = open(&mut agent, "yes", json!({"program": "regedit.exe"})).unwrap();
    assert_eq!(done["asks"], true, "{done}");
    typed(&mut agent, json!([{"keys": ["alt-y"]}]));
    let started = "for ($i = 0; $i -lt 50; $i++) { \
         if (Get-Process regedit -ErrorAction SilentlyContinue) { 'started'; break }; \
         Start-Sleep -Milliseconds 200 }; Stop-Process -Name regedit -Force";
    assert_eq!(powershell(&mut agent, VM, started), "started");
    // Nothing of A-VM's own is left in the guest.
    let left = powershell(
        &mut agent,
        VM,
        "@(Get-ScheduledTask avm-open-* -ErrorAction SilentlyContinue).Count + \
         @(Get-ChildItem $env:TEMP -Filter avm-open-*).Count",
    );
    assert_eq!(left, "0");

    // A locked desktop, and one with Windows' message about a wrong
    // password in the way.
    lock(&mut agent, VM);
    let e = open(&mut agent, "locked", json!({"program": "notepad.exe"})).unwrap_err();
    assert!(e.to_string().contains("no desktop is open"), "{e}");
    assert!(login(&mut agent, "unlock", None).unwrap().0);
    lock(&mut agent, VM);
    typed(
        &mut agent,
        json!([{"keys": ["ctrl"]}, {"wait": 2500}, {"type": "not the password\n"}, {"wait": 2500}]),
    );
    assert!(login(&mut agent, "message", None).unwrap().0);

    // The user sets a password: from now on the VM is the user's.
    let password = "Us3r-Pw!";
    user.call_with_timeout(
        "guest.set_password",
        json!({"vm": VM, "password": password}),
        Duration::from_secs(120),
    )
    .unwrap();
    lock(&mut agent, VM);
    let e = login(&mut agent, "refused", None).unwrap_err().to_string();
    assert!(e.contains("ask the user"), "{e}");
    let e = login(&mut agent, "wrong", Some("Wr0ng-Pw!")).unwrap_err();
    assert!(e.to_string().contains("wrong password"), "{e}");
    assert!(accepts(&mut user, VM, password), "it is still the user's");
    // Windows would ask for a new password after 42 days.
    let script = "(Get-LocalUser $env:USERNAME).PasswordExpires -eq $null";
    assert_eq!(powershell(&mut user, VM, script), "True");
    assert!(login(&mut agent, "given", Some(password)).unwrap().0);

    // Windows keeps the text of scripts that look suspicious to it.
    let run = |cli: &mut Client, script: &str, needle: &str| {
        let params = json!({"vm": VM, "program": script, "shell": "powershell",
            "env": {"NEEDLE": needle}});
        let done = cli.call_with_timeout("guest.exec", params, Duration::from_secs(120));
        text(&done.unwrap()["stdout"]).trim().to_owned()
    };
    let logged = |cli: &mut Client, needle: &str| run(cli, IN_THE_EVENT_LOG, needle);
    run(&mut user, "Add-Type 'public class ByHand4711 {}'", "");
    assert_eq!(logged(&mut user, "ByHand4711"), "True", "the check works");
    for secret in [password, "Wr0ng-Pw!", "s3cret'\" %PATH%"] {
        assert_eq!(logged(&mut user, secret), "False", "{secret}");
    }

    // After a restart the desktop waits for somebody, and its pictures stay
    // small: the background is plain.
    stop(&mut user, VM);
    start_ready(&mut user, VM);
    let (opened, bytes) = login(&mut user, "restarted", Some(password)).unwrap();
    assert!(opened, "nothing logs in by itself");
    assert!(bytes < 200_000, "a picture of {bytes} bytes");

    // The audit log: who and what, and no secret.
    let audit = user.call("audit.list", json!({"limit": 200})).unwrap();
    let audit = audit.to_string();
    assert!(audit.contains("guest.login") && audit.contains("notepad.exe"));
    for secret in [password, "Wr0ng-Pw!", "s3cret", "notes.txt"] {
        assert!(!audit.contains(secret), "{secret} is in the audit log");
    }
    remove(&mut user);
}
