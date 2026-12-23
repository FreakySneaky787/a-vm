// SPDX-License-Identifier: Apache-2.0

//! Commands and file transfers in a Windows guest through a real `avmd`
//! (Phase 2 slice 7, ADR-0021).
//!
//! Building a Windows template takes about 40 min, so this test uses one
//! that exists: `AVM_TEST_WINDOWS_DATA_DIR` is an A-VM data directory with
//! a ready Windows template named `AVM_TEST_WINDOWS_TEMPLATE` (default
//! `win11`), built with `avm template create --iso`. Never point it at real
//! data: the tests create the VMs `wt7`, `wt8` and `wt8c` there and delete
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
