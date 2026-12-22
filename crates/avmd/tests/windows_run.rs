// SPDX-License-Identifier: Apache-2.0

//! Test runs on a Windows 11 template through `avmd` with real QEMU (Phase 3
//! slice 7): the `examples/wordcount` suite, the checks of slice 4 with
//! PowerShell steps, and a cancel.
//!
//! A Windows template takes 20 min to 2 h to build, so this test uses an
//! existing one: `AVM_TEST_WINDOWS_DATA_DIR` is a scratch data directory
//! holding a ready Windows 11 template (`AVM_TEST_WINDOWS_TEMPLATE`, default
//! `win11`). The test's runs and their VMs are created there and removed
//! again. Never point it at real data. Also needs `AVM_TEST_QEMU_DIR` and
//! the OpenSSH client.

mod common;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use avm_domain::ClientKind;
use avm_ipc::Client;
use common::TestAvmd;
use serde_json::{Value, json};

fn env_path(name: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(name).unwrap_or_else(|| panic!("{name} must be set")))
}

fn template() -> String {
    std::env::var("AVM_TEST_WINDOWS_TEMPLATE").unwrap_or_else(|_| "win11".into())
}

fn example_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/wordcount")
        .canonicalize()
        .unwrap()
}

/// The example suite with only its Windows target.
fn windows_suite() -> String {
    let yaml = std::fs::read_to_string(example_dir().join("suite.yaml")).unwrap();
    let yaml = yaml.replace("\r\n", "\n");
    let linux = "  - template: deb\n    name: debian\n";
    assert!(yaml.contains(linux));
    yaml.replace(linux, "")
        .replace("template: win11", &format!("template: {}", template()))
}

fn run(cli: &mut Client, params: Value) -> Value {
    cli.call_streaming("test.run", params, Duration::from_secs(40 * 60), &mut |n| {
        if n.params["event"] != "output" {
            eprintln!("event {}", n.params);
        }
    })
    .unwrap()
}

fn no_run_vms(cli: &mut Client) {
    let vms = cli.call("vm.list", json!({"all": true})).unwrap();
    assert!(
        vms.as_array()
            .unwrap()
            .iter()
            .all(|v| v["run_id"].is_null()),
        "a run VM was left: {vms:#}"
    );
}

/// Step results by name.
fn results(run: &Value) -> Vec<(String, String)> {
    run["targets"][0]["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                s["name"].as_str().unwrap_or("").to_owned(),
                s["result"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR, AVM_TEST_WINDOWS_DATA_DIR with a Windows template, and the OpenSSH client"]
fn runs_suites_on_a_windows_template() {
    let qemu = env_path("AVM_TEST_QEMU_DIR");
    let data = env_path("AVM_TEST_WINDOWS_DATA_DIR");
    let avmd = TestAvmd::start_with_data("wrn", &qemu, &data);
    let mut cli = avmd.client(ClientKind::Cli);
    let mut run_ids = Vec::new();

    // 1. The wordcount suite: upload, PowerShell build, file check, artifact.
    let started = Instant::now();
    let r = run(
        &mut cli,
        json!({"yaml": windows_suite(), "base_dir": example_dir(), "wait": true}),
    );
    eprintln!(
        "windows-test-run {{\"seconds\": {:.1}}}",
        started.elapsed().as_secs_f64()
    );
    run_ids.push(r["id"].as_str().unwrap().to_owned());
    assert_eq!(r["state"], "passed", "{r:#}");
    assert_eq!(r["targets"][0]["name"], "windows-11");
    // The Linux-only setup step does not apply to a Windows target.
    let names: Vec<_> = results(&r).into_iter().map(|(n, _)| n).collect();
    assert_eq!(names, ["build and run (Windows)"], "{r:#}");
    let dir = PathBuf::from(r["dir"].as_str().unwrap());
    let artifacts = dir.join("artifacts").join("0-windows-11").join("0-out");
    assert_eq!(
        std::fs::read(artifacts.join("result.txt")).unwrap(),
        std::fs::read(example_dir().join("data").join("expected.txt")).unwrap()
    );
    assert!(artifacts.join("wordcount.exe").is_file());
    let report: Value =
        serde_json::from_str(&std::fs::read_to_string(r["report"].as_str().unwrap()).unwrap())
            .unwrap();
    let env = &report["targets"][0]["environment"];
    assert_eq!(env["guest_os"], "windows11", "{report:#}");
    assert_eq!(
        env["accelerator"],
        if cfg!(windows) { "whpx" } else { "kvm" }
    );
    let junit = std::fs::read_to_string(r["junit"].as_str().unwrap()).unwrap();
    assert!(junit.contains("build and run (Windows)"), "{junit}");
    no_run_vms(&mut cli);

    // 2. The checks of slice 4 with PowerShell steps (the default shell of a
    // Windows target) and programs.
    let checks = format!(
        r#"schema: 1
name: windows-checks
targets: [{{template: {t}}}]
steps:
  - name: output checks pass
    script: |
      Write-Output 'hello 42'
      [Console]::Error.WriteLine('warn: üñí')
    expect:
      stdout: {{contains: [hello], not_contains: [bye], matches: ['hello \d+']}}
      stderr: {{contains: ['warn: üñí']}}
  - name: program and file check
    run: [cmd.exe, /d, /c, echo made> made.txt]
    expect: {{files: [made.txt, 'C:\Windows\System32\cmd.exe']}}
  - name: native program output is UTF-8
    run: [cmd.exe, /d, /c, echo cmd üñí]
    expect: {{stdout: {{contains: [cmd üñí]}}}}
  - name: exit codes
    run: [cmd.exe, /d, /c, exit 7]
    expect: {{exit_code: [0, 7]}}
  - name: env and cwd
    cwd: 'C:\Windows'
    env: {{AVM_X: 'a b'}}
    script: '"$env:AVM_X|$((Get-Location).Path)"'
    expect: {{stdout: {{contains: ['a b|C:\Windows']}}}}
  - name: output check fails
    script: Write-Output nope
    expect: {{stdout: {{contains: [yes]}}}}
    continue_on_failure: true
  - name: file check fails
    run: [cmd.exe, /d, /c, exit 0]
    expect: {{files: [missing.txt]}}
    continue_on_failure: true
  - name: step timeout
    script: Start-Sleep 600
    timeout_secs: 10
    continue_on_failure: true
  - name: exit code fails
    script: exit 3
  - name: not reached
    run: [cmd.exe, /d, /c, exit 0]
"#,
        t = template()
    );
    let started = Instant::now();
    let r = run(&mut cli, json!({"yaml": checks, "wait": true}));
    eprintln!(
        "windows-checks {{\"seconds\": {:.1}}}",
        started.elapsed().as_secs_f64()
    );
    run_ids.push(r["id"].as_str().unwrap().to_owned());
    assert_eq!(r["state"], "failed", "{r:#}");
    let got = results(&r);
    let want = [
        ("output checks pass", "pass"),
        ("program and file check", "pass"),
        ("native program output is UTF-8", "pass"),
        ("exit codes", "pass"),
        ("env and cwd", "pass"),
        ("output check fails", "fail"),
        ("file check fails", "fail"),
        ("step timeout", "fail"),
        ("exit code fails", "fail"),
        ("not reached", "skipped"),
    ];
    let want: Vec<_> = want
        .iter()
        .map(|(n, r)| ((*n).to_owned(), (*r).to_owned()))
        .collect();
    assert_eq!(got, want, "{r:#}");
    let steps = &r["targets"][0]["steps"];
    let timeout = steps[7].to_string();
    assert!(timeout.contains("timed out"), "{timeout}");
    assert!(
        steps[7]["seconds"].as_f64().unwrap() < 60.0,
        "{:#}",
        steps[7]
    );
    assert_eq!(steps[8]["exit_code"], 3);
    no_run_vms(&mut cli);

    // 3. A cancel during a step leaves no VM and no overlay.
    let disks = data.join("disks");
    let before = std::fs::read_dir(&disks).unwrap().count();
    let slow = format!(
        "schema: 1\nname: windows-slow\ntargets: [{{template: {}}}]\n\
         steps:\n  - script: Start-Sleep 600\n",
        template()
    );
    let id = cli.call("test.run", json!({"yaml": slow})).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    run_ids.push(id.clone());
    let deadline = Instant::now() + Duration::from_secs(10 * 60);
    // Wait until the guest is ready; the step starts right after.
    loop {
        let r = cli.call("test.show", json!({"run": id})).unwrap();
        let ready = r["targets"][0]["vm_id"].as_str().is_some_and(|vm| {
            cli.call("vm.show", json!({"vm": vm}))
                .is_ok_and(|v| v["guest"]["readiness"]["ready"] == true)
        });
        if ready {
            break;
        }
        assert!(Instant::now() < deadline, "the run did not start: {r:#}");
        std::thread::sleep(Duration::from_millis(500));
    }
    std::thread::sleep(Duration::from_secs(8));
    let cancelled = Instant::now();
    cli.call("test.cancel", json!({"run": id})).unwrap();
    let r = loop {
        let r = cli.call("test.show", json!({"run": id})).unwrap();
        if r["state"] != "running" && r["state"] != "queued" {
            break r;
        }
        assert!(
            cancelled.elapsed() < Duration::from_secs(180),
            "the cancel took too long"
        );
        std::thread::sleep(Duration::from_millis(250));
    };
    eprintln!(
        "windows-cancel {{\"seconds\": {:.1}}}",
        cancelled.elapsed().as_secs_f64()
    );
    assert_eq!(r["state"], "cancelled", "{r:#}");
    assert_eq!(r["targets"][0]["steps"][0]["result"], "cancelled");
    no_run_vms(&mut cli);
    assert_eq!(std::fs::read_dir(&disks).unwrap().count(), before);

    // Leave the scratch data directory as it was.
    for id in run_ids {
        cli.call("test.delete_run", json!({"run": id})).unwrap();
    }
}
