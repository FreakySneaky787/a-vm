// SPDX-License-Identifier: Apache-2.0

//! Test runs through `avmd` with real QEMU (Phase 3 slice 3, ADR-0024):
//! the `examples/wordcount` suite on a Debian template, then a failing
//! suite. Needs `AVM_TEST_QEMU_DIR`, `AVM_TEST_IMAGE` (the Debian cloud
//! image, only read), the OpenSSH client and guest network access (the
//! suite installs gcc).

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

fn example_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/wordcount")
        .canonicalize()
        .unwrap()
}

/// The example suite with only its Linux target.
fn linux_suite() -> String {
    let yaml = std::fs::read_to_string(example_dir().join("suite.yaml")).unwrap();
    let windows = "  - template: win11\n    name: windows-11\n";
    let yaml = yaml.replace("\r\n", "\n");
    assert!(yaml.contains(windows));
    yaml.replace(windows, "")
}

/// Runs a suite with `wait` and returns the finished run and the events.
fn run(cli: &mut Client, params: Value) -> (Value, Vec<Value>) {
    let mut events = Vec::new();
    let run = cli
        .call_streaming("test.run", params, Duration::from_secs(40 * 60), &mut |n| {
            assert_eq!(n.method, "test.event");
            if n.params["event"] != "output" {
                eprintln!("event {}", n.params);
            }
            events.push(n.params);
        })
        .unwrap();
    (run, events)
}

/// Builds the Debian template `deb`.
fn build_template(cli: &mut Client) {
    let image = env_path("AVM_TEST_IMAGE");
    let created = cli
        .call(
            "template.create",
            json!({"name": "deb", "image": image, "firmware": "bios"}),
        )
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30 * 60);
    loop {
        let t = cli
            .call("template.show", json!({"template": created["id"]}))
            .unwrap();
        if t["state"] != "building" {
            assert_eq!(t["state"], "ready", "{t:#}");
            break;
        }
        assert!(Instant::now() < deadline, "the build took too long");
        std::thread::sleep(Duration::from_secs(1));
    }
}

#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR, AVM_TEST_IMAGE, the OpenSSH client and guest network access"]
fn runs_the_wordcount_suite_on_a_debian_template() {
    let qemu = env_path("AVM_TEST_QEMU_DIR");
    let avmd = TestAvmd::start("run", Some(&qemu));
    avmd.without_disk_floor();
    let mut cli = avmd.client(ClientKind::Cli);
    build_template(&mut cli);

    let started = Instant::now();
    let (r, events) = run(
        &mut cli,
        json!({"yaml": linux_suite(), "base_dir": example_dir(), "wait": true}),
    );
    eprintln!(
        "test-run {{\"seconds\": {:.1}}}",
        started.elapsed().as_secs_f64()
    );
    assert_eq!(r["state"], "passed", "{r:#}");
    let t = &r["targets"][0];
    assert_eq!(
        (t["name"].as_str(), t["state"].as_str()),
        (Some("debian"), Some("passed"))
    );
    let results: Vec<_> = t["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["result"].as_str().unwrap())
        .collect();
    assert_eq!(results, ["pass", "pass"]);
    // The build's output was streamed and logged; the artifact is here.
    let output: Vec<u8> = events
        .iter()
        .filter(|e| e["event"] == "output" && e["stream"] == "stdout")
        .flat_map(|e| avm_guest::encoding::base64_decode(e["base64"].as_str().unwrap()).unwrap())
        .collect();
    assert!(String::from_utf8_lossy(&output).contains("wordcount: ok"));
    let dir = PathBuf::from(r["dir"].as_str().unwrap());
    let logs = std::fs::read_dir(dir.join("logs").join("0-debian"))
        .unwrap()
        .count();
    assert_eq!(logs, 4, "stdout and stderr of two steps");
    let result = dir
        .join("artifacts")
        .join("0-debian")
        .join("0-out")
        .join("result.txt");
    assert!(result.is_file(), "{}", result.display());
    // The reports (slice 6): what ran where, and JUnit for CI.
    let report: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(r["report"].as_str().expect("report")).unwrap(),
    )
    .unwrap();
    let env = &report["targets"][0]["environment"];
    assert_eq!(
        env["accelerator"],
        if cfg!(windows) { "whpx" } else { "kvm" }
    );
    assert!(env["qemu_version"].as_str().is_some(), "{report:#}");
    let junit = r["junit"].as_str().expect("junit");
    if let Some(python) = std::env::var_os("AVM_TEST_PYTHON") {
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../scripts/check-junit.py");
        let out = std::process::Command::new(python)
            .arg(script)
            .arg(junit)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    // The run's VM is gone.
    assert_eq!(
        cli.call("vm.list", json!({"all": true})).unwrap(),
        json!([])
    );

    // A failing step fails the run; its VM is deleted all the same.
    let failing = "schema: 1\nname: failing\ntargets: [{template: deb}]\n\
                   steps:\n  - script: 'echo before; exit 3'\n  - run: ['true']\n";
    let (r, _) = run(&mut cli, json!({"yaml": failing, "wait": true}));
    assert_eq!(r["state"], "failed", "{r:#}");
    let steps = &r["targets"][0]["steps"];
    assert_eq!(steps[0]["exit_code"], 3);
    assert_eq!(steps[1]["result"], "skipped");
    assert_eq!(
        cli.call("vm.list", json!({"all": true})).unwrap(),
        json!([])
    );

    // A file that a step wrote, once with the path it has for the step and
    // once with the one it has for A-VM.
    let missed = "schema: 1\nname: missed\ntargets: [{template: deb}]\nproject: {path: .}\n\
                  steps:\n  - script: 'echo hi > out.txt'\n\
                  artifacts: [{path: out.txt}, {path: project/out.txt}]\n";
    let suite = json!({"yaml": missed, "base_dir": example_dir()});
    let check = cli.call("test.validate", suite.clone()).unwrap();
    assert_eq!(check["valid"], true, "{check:#}");
    assert_eq!(check["notes"].as_array().unwrap().len(), 1, "{check:#}");
    assert_eq!(check["notes"][0]["path"], "artifacts[0].path");
    let mut suite = suite;
    suite["wait"] = json!(true);
    let (r, _) = run(&mut cli, suite);
    assert_eq!(r["state"], "error", "{r:#}");
    let error = r["targets"][0]["error"].as_str().unwrap();
    assert!(error.contains("No such file"), "{error}");
    assert!(error.contains("\"project/out.txt\""), "{error}");
    let report = std::fs::read_to_string(r["report"].as_str().unwrap()).unwrap();
    let report: serde_json::Value = serde_json::from_str(&report).unwrap();
    let file = "artifacts/0-deb/1-out.txt";
    assert_eq!(report["targets"][0]["artifacts"], json!([file]));
    let file = PathBuf::from(r["dir"].as_str().unwrap()).join(file);
    assert_eq!(std::fs::read_to_string(file).unwrap(), "hi\n");

    let runs = cli.call("test.runs", json!({})).unwrap();
    assert_eq!(runs.as_array().unwrap().len(), 3);
}

/// The same files in new VMs: what A-VM records about two such runs must be
/// the same, or no step is ever called flaky (ADR-0040).
#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR, AVM_TEST_IMAGE and the OpenSSH client"]
fn a_step_that_passes_only_sometimes_is_flaky() {
    let qemu = env_path("AVM_TEST_QEMU_DIR");
    let avmd = TestAvmd::start("rfl", Some(&qemu));
    avmd.without_disk_floor();
    let mut cli = avmd.client(ClientKind::Cli);
    build_template(&mut cli);

    // What is below `.git` is sent, but it is not what is tested. So the
    // test can make a step fail that A-VM must take for the same one.
    let project = avmd.data_dir().join("project");
    std::fs::create_dir_all(project.join(".git")).unwrap();
    std::fs::write(project.join("main.c"), "int main;").unwrap();
    let suite = "schema: 1\nname: sometimes\ntargets: [{template: deb}]\nproject: {path: .}\n\
                 steps:\n  - run: [grep, good, .git/HEAD]\n  - run: ['true']\n";
    let mut go = |head: &str| {
        std::fs::write(project.join(".git/HEAD"), head).unwrap();
        let params = json!({"yaml": suite, "base_dir": project, "wait": true});
        run(&mut cli, params).0
    };
    let states = [go("good"), go("bad"), go("good")].map(|r| r["state"].clone());
    assert_eq!(states, ["passed", "failed", "passed"]);
    std::fs::write(project.join("main.c"), "int mian;").unwrap();
    let last = {
        let params = json!({"yaml": suite, "base_dir": project, "wait": true});
        run(&mut cli, params).0
    };

    let history = cli
        .call("test.history", json!({"run": last["id"]}))
        .unwrap();
    let step = &history["steps"][0];
    assert_eq!(step["results"], json!(["pass", "pass", "fail", "pass"]));
    assert_eq!(
        step["flaky"],
        json!({"passed": 2, "not_passed": 1}),
        "{history:#}"
    );
    let html = std::fs::read_to_string(last["html"].as_str().expect("html")).unwrap();
    assert!(html.contains("flaky: passed 2 of 3 runs"), "{html}");
}

#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR, AVM_TEST_IMAGE and the OpenSSH client"]
fn a_cancelled_run_leaves_no_vm_or_overlay() {
    let qemu = env_path("AVM_TEST_QEMU_DIR");
    let avmd = TestAvmd::start("rcn", Some(&qemu));
    avmd.without_disk_floor();
    let mut cli = avmd.client(ClientKind::Cli);
    build_template(&mut cli);
    let disks = avmd.dir.root().join("data").join("disks");
    let before = std::fs::read_dir(&disks).unwrap().count();

    let yaml = "schema: 1\nname: slow\ntargets: [{template: deb}]\n\
                preserve_on_failure: true\n\
                steps:\n  - run: [sleep, '600']\n  - run: ['true']\n";
    let run = cli.call("test.run", json!({"yaml": yaml})).unwrap();
    let id = run["id"].as_str().unwrap().to_owned();
    // Wait until the step runs inside the guest.
    let deadline = Instant::now() + Duration::from_secs(10 * 60);
    let vm = loop {
        let r = cli.call("test.show", json!({"run": id})).unwrap();
        let t = &r["targets"][0];
        if t["state"] == "running" {
            break t["vm_id"].as_str().unwrap().to_owned();
        }
        assert!(Instant::now() < deadline, "the run did not start: {r:#}");
        std::thread::sleep(Duration::from_millis(500));
    };
    // The run's VM is not the client's to touch.
    let err = cli.call("vm.force_stop", json!({"vm": vm}));
    assert!(err.is_err());
    std::thread::sleep(Duration::from_secs(2));
    let cancelled = Instant::now();
    cli.call("test.cancel", json!({"run": id})).unwrap();
    let r = loop {
        let r = cli.call("test.show", json!({"run": id})).unwrap();
        if r["state"] != "running" {
            break r;
        }
        assert!(
            cancelled.elapsed() < Duration::from_secs(120),
            "the cancel took too long"
        );
        std::thread::sleep(Duration::from_millis(250));
    };
    eprintln!(
        "test-cancel {{\"seconds\": {:.1}}}",
        cancelled.elapsed().as_secs_f64()
    );
    assert_eq!(r["state"], "cancelled", "{r:#}");
    let t = &r["targets"][0];
    assert_eq!(t["state"], "cancelled");
    assert_eq!(
        t["vm_preserved"], false,
        "preserve does not apply to a cancel"
    );
    assert_eq!(t["steps"][0]["result"], "cancelled");
    // No VM, no overlay, no QEMU (the VM could only be deleted once stopped).
    assert_eq!(
        cli.call("vm.list", json!({"all": true})).unwrap(),
        json!([])
    );
    assert_eq!(std::fs::read_dir(&disks).unwrap().count(), before);
    assert!(cli.call("vm.show", json!({"vm": vm})).is_err());
}

#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR, AVM_TEST_IMAGE and the OpenSSH client"]
fn two_targets_run_in_parallel_under_the_ceilings() {
    let qemu = env_path("AVM_TEST_QEMU_DIR");
    let avmd = TestAvmd::start("rpl", Some(&qemu));
    avmd.without_disk_floor();
    let mut cli = avmd.client(ClientKind::Cli);
    build_template(&mut cli);
    cli.call(
        "settings.set",
        json!({"key": "max_concurrent_runs", "value": 2}),
    )
    .unwrap();
    let yaml = "schema: 1\nname: pair\n\
                targets: [{template: deb, name: a}, {template: deb, name: b}]\n\
                steps:\n  - run: [sleep, '20']\n";
    let started = Instant::now();
    let id = cli.call("test.run", json!({"yaml": yaml})).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let run = loop {
        let r = cli.call("test.show", json!({"run": id})).unwrap();
        if !matches!(r["state"].as_str(), Some("queued" | "running")) {
            break r;
        }
        assert!(
            started.elapsed() < Duration::from_secs(15 * 60),
            "the run took too long"
        );
        std::thread::sleep(Duration::from_millis(500));
    };
    eprintln!(
        "test-parallel {{\"seconds\": {:.1}}}",
        started.elapsed().as_secs_f64()
    );
    assert_eq!(run["state"], "passed", "{run:#}");
    let span = |t: &serde_json::Value| {
        (
            t["started_ms"].as_i64().unwrap(),
            t["finished_ms"].as_i64().unwrap(),
        )
    };
    let (a, b) = (span(&run["targets"][0]), span(&run["targets"][1]));
    assert!(a.0 < b.1 && b.0 < a.1, "the targets overlap: {a:?} {b:?}");
    assert_eq!(
        cli.call("vm.list", json!({"all": true})).unwrap(),
        json!([])
    );
}

#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR, AVM_TEST_IMAGE and the OpenSSH client"]
fn a_persistent_run_keeps_the_vm_and_its_changes() {
    let qemu = env_path("AVM_TEST_QEMU_DIR");
    let avmd = TestAvmd::start("rps", Some(&qemu));
    avmd.without_disk_floor();
    let mut cli = avmd.client(ClientKind::Cli);
    build_template(&mut cli);
    cli.call(
        "vm.create_from_template",
        json!({"name": "mine", "template": "deb"}),
    )
    .unwrap();
    cli.call("vm.start", json!({"vm": "mine"})).unwrap();
    cli.call_with_timeout(
        "vm.wait_ready",
        json!({"vm": "mine", "timeout_secs": 300}),
        Duration::from_secs(320),
    )
    .unwrap();
    let pid = cli.call("vm.show", json!({"vm": "mine"})).unwrap()["pid"].clone();
    let yaml = "schema: 1\nname: touch\ntargets: [{template: any}]\n\
                steps:\n  - run: [sh, -c, 'echo persisted > /tmp/avm-persistent']\n    \
                expect: {files: [/tmp/avm-persistent]}\n";
    let (r, _) = run(&mut cli, json!({"yaml": yaml, "vm": "mine", "wait": true}));
    assert_eq!(r["state"], "passed", "{r:#}");
    assert_eq!(r["mode"], "persistent");
    // Still running, the same QEMU, and the step's file is there.
    let vm = cli.call("vm.show", json!({"vm": "mine"})).unwrap();
    assert_eq!(vm["state"], "running");
    assert_eq!(vm["pid"], pid);
    let out = cli
        .call_with_timeout(
            "guest.exec",
            json!({"vm": "mine", "program": "cat", "args": ["/tmp/avm-persistent"]}),
            Duration::from_secs(120),
        )
        .unwrap();
    assert_eq!(out["exit_code"], 0, "{out:#}");
    cli.call("vm.force_stop", json!({"vm": "mine"})).unwrap();
}

/// An installer restarts its system, and the steps after it go on.
#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR, AVM_TEST_IMAGE and the OpenSSH client"]
fn steps_wait_through_a_restart_of_the_guest() {
    let qemu = env_path("AVM_TEST_QEMU_DIR");
    let avmd = TestAvmd::start("rrb", Some(&qemu));
    avmd.without_disk_floor();
    let mut cli = avmd.client(ClientKind::Cli);
    build_template(&mut cli);
    let yaml = r#"schema: 4
name: restart
targets: [{template: deb}]
steps:
  - {name: before, script: "cp /proc/sys/kernel/random/boot_id before.txt && sync"}
  - {name: restart, run: [sudo, systemctl, reboot]}
  - {name: look, screenshot: after, when_still: true, timeout_secs: 120}
  - {name: again, serial_matches: "(?s)Linux version.*Linux version.*login:", timeout_secs: 180}
  - {name: after, script: "! cmp -s before.txt /proc/sys/kernel/random/boot_id"}
"#;
    let (r, _) = run(&mut cli, json!({"yaml": yaml, "wait": true}));
    assert_eq!(r["state"], "passed", "{r:#}");
}
