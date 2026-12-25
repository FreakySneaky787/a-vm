// SPDX-License-Identifier: Apache-2.0

//! Test runs with several VMs per target (ADR-0041), with real QEMU. Needs
//! `AVM_TEST_QEMU_DIR`, `AVM_TEST_IMAGE` (the Debian cloud image, only
//! read), `AVM_TEST_GUEST_TOOLS` with the pinned agent package, and the
//! host's OpenSSH. The Windows one needs `AVM_TEST_WINDOWS_DATA_DIR`, as in
//! `windows_run.rs`.

mod common;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use avm_domain::ClientKind;
use avm_ipc::Client;
use common::TestAvmd;
use serde_json::{Value, json};

fn env_path(name: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(name).unwrap_or_else(|| panic!("{name} is not set")))
}

/// Runs a suite to its end and says how long it took.
fn run(cli: &mut Client, what: &str, params: Value) -> Value {
    let started = Instant::now();
    let limit = Duration::from_secs(40 * 60);
    let done = cli
        .call_streaming("test.run", params, limit, &mut |n| {
            if n.params["event"] != "output" {
                eprintln!("event {}", n.params);
            }
        })
        .unwrap();
    eprintln!(
        "helpers-run {{\"what\": {what:?}, \"state\": {}, \"seconds\": {:.1}}}",
        done["state"],
        started.elapsed().as_secs_f64()
    );
    done
}

fn yaml(text: &str) -> Value {
    json!({"yaml": text, "wait": true})
}

/// The VMs left of test runs.
fn run_vms(cli: &mut Client) -> Vec<Value> {
    let all = cli.call("vm.list", json!({"all": true})).unwrap();
    let all = all.as_array().unwrap().iter();
    all.filter(|v| !v["run_id"].is_null()).cloned().collect()
}

/// The log of a step, from the run's directory.
fn log(run: &Value, target: usize, step: &str) -> String {
    let report = std::fs::read_to_string(run["report"].as_str().unwrap()).unwrap();
    let report: Value = serde_json::from_str(&report).unwrap();
    let steps = report["targets"][target]["steps"].as_array().unwrap();
    let step = steps.iter().find(|s| s["name"] == step).unwrap();
    let dir = PathBuf::from(run["dir"].as_str().unwrap());
    std::fs::read_to_string(dir.join(step["stdout_log"].as_str().unwrap())).unwrap()
}

#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR, AVM_TEST_IMAGE, AVM_TEST_GUEST_TOOLS and the OpenSSH client"]
fn linux_vms_of_a_target_find_each_other() {
    let qemu = env_path("AVM_TEST_QEMU_DIR");
    let avmd = TestAvmd::start_with_guest_tools("hlp", &qemu, &env_path("AVM_TEST_GUEST_TOOLS"));
    avmd.without_disk_floor();
    let mut cli = avmd.client(ClientKind::Cli);
    let image = env_path("AVM_TEST_IMAGE");
    let t = cli
        .call(
            "template.create",
            json!({"name": "deb", "image": image, "firmware": "bios", "offline": true}),
        )
        .unwrap();
    loop {
        let t = cli
            .call("template.show", json!({"template": t["id"]}))
            .unwrap();
        match t["state"].as_str().unwrap() {
            "building" => std::thread::sleep(Duration::from_millis(300)),
            "ready" => break,
            _ => panic!("{t:#}"),
        }
    }

    // 0. The power goes as soon as the guest is ready: its keys and the
    // project are only seconds old, and nobody wrote the disk by hand.
    let example = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/client-server")
        .canonicalize()
        .unwrap();
    let early = format!(
        "schema: 4\nname: early\nproject: {{path: {:?}, dest: notes}}\n\
         targets: [{{template: deb, name: one}}, {{template: deb, name: two}}]\nsteps:\n  \
         - {{power: cut}}\n  - {{power: restore, timeout_secs: 120}}\n  \
         - {{run: [python3, -m, py_compile, client.py, server.py]}}\n",
        example.display().to_string()
    );
    let done = run(&mut cli, "early", yaml(&early));
    assert_eq!(done["state"], "passed", "{done:#}");

    // 1. The example: a client, a server, and the server's file.
    let done = run(
        &mut cli,
        "example",
        json!({"file": example.join("suite.yaml"), "wait": true}),
    );
    assert_eq!(done["state"], "passed", "{done:#}");
    let artifacts = PathBuf::from(done["dir"].as_str().unwrap()).join("artifacts/0-debian");
    assert_eq!(
        std::fs::read_to_string(artifacts.join("0-server-notes.txt")).unwrap(),
        "buy milk\n"
    );
    assert_eq!(run_vms(&mut cli), Vec::<Value>::new());

    // 2. Two targets at the same time. Their networks have the same
    // addresses and never meet; the way out is the first card's; a lot of
    // data arrives as it was sent.
    let two = r#"
schema: 4
name: apart
targets: [{template: deb, name: one}, {template: deb, name: two}]
helpers: [{name: server, template: deb}]
setup:
  - name: serve
    on: server
    script: |
      mkdir -p www && cd www
      hostname > who
      head -c 209715200 /dev/urandom > big
      sha256sum big > sum
      sudo systemd-run --unit=www --working-directory="$PWD" python3 -m http.server 8000
steps:
  - name: names
    run: [getent, ahostsv4, target, server]
  - name: get
    script: |
      python3 - <<'EOF'
      import hashlib, socket, time, urllib.request
      def get(path):
          for _ in range(60):
              try:
                  return urllib.request.urlopen("http://server:8000/" + path, timeout=60).read()
              except OSError as error:
                  last = error
                  time.sleep(0.5)
          raise last
      who = get("who").decode().strip()
      assert who == socket.gethostname() + "-server", who
      start = time.monotonic()
      big = get("big")
      seconds = time.monotonic() - start
      assert hashlib.sha256(big).hexdigest() == get("sum").decode().split()[0]
      print(f"{len(big) / seconds / 1e6:.0f} MB/s")
      EOF
  - name: the way back
    on: server
    run: [ping, -c, "3", -i, "0.2", target]
  - name: the way out
    script: |
      ip -4 route show default
      ip -4 route get 10.213.77.11
    expect:
      stdout: {matches: ['(?s)default via 10\.0\.2\.2 dev (\S+) .*10\.213\.77\.11 dev (\S+) src 10\.213\.77\.10']}
"#;
    let done = run(&mut cli, "two targets", yaml(two));
    assert_eq!(done["state"], "passed", "{done:#}");
    for target in 0..2 {
        let names = log(&done, target, "names");
        assert!(names.contains("10.213.77.10") && names.contains("10.213.77.11"));
        eprintln!("transfer: {}", log(&done, target, "get").trim());
    }
    assert_eq!(run_vms(&mut cli), Vec::<Value>::new());

    // 3. A connection that is slow and loses packets, and what a power
    // failure takes.
    let faults = r#"
schema: 4
name: faults
targets: [{template: deb, name: one}]
helpers: [{name: server, template: deb}]
steps:
  - {name: slow, on: server, network: {delay_ms: 150}}
  - {name: ping slow, run: [ping, -c, "4", server], expect: {stdout: {matches: ['4 received', 'min/avg/max/mdev = 3\d\d']}}}
  - {name: bad, on: server, network: {loss_percent: 40}}
  - {name: ping bad, script: 'ping -c 100 -i 0.02 -W 1 server || true', expect: {stdout: {matches: [' [2-5]\d received']}}}
  - {name: good, on: server, network: restore}
  - {name: ping good, run: [ping, -c, "4", server], expect: {stdout: {matches: ['4 received', 'min/avg/max/mdev = \d\.']}}}
  - name: write
    script: |
      echo safe > safe
      sync
      cat /proc/sys/kernel/random/boot_id
      echo lost > lost
  - {name: plug, power: cut}
  - {name: back, power: restore}
  - name: look
    script: |
      cat /proc/sys/kernel/random/boot_id
      cat safe
      echo "unsynced: $(cat lost 2>/dev/null)"
      ping -c 1 server >/dev/null && echo connected
    expect: {stdout: {contains: [safe, connected]}}
"#;
    let done = run(&mut cli, "faults", yaml(faults));
    assert_eq!(done["state"], "passed", "{done:#}");
    let (before, after) = (log(&done, 0, "write"), log(&done, 0, "look"));
    assert_ne!(before.lines().next(), after.lines().next(), "no new boot");
    eprintln!("after the power failure: {after}");
    assert_eq!(run_vms(&mut cli), Vec::<Value>::new());

    // 4. A failed target stays with its helper. Both are the user's then,
    // and start without the network that only the run had.
    let fails = "schema: 4
name: fails
targets: [{template: deb, name: one}]
helpers: [{name: server, template: deb}]
steps: [{name: no, on: server, run: ['false']}]
";
    let mut keep = yaml(fails);
    keep["preserve"] = json!(true);
    let done = run(&mut cli, "kept", keep);
    assert_eq!(done["state"], "failed", "{done:#}");
    let target = &done["targets"][0];
    let kept = [&target["vm_id"], &target["helpers"][0]["vm_id"]];
    for vm in kept {
        let started = Instant::now();
        cli.call("vm.start", json!({"vm": vm})).unwrap();
        let ready = cli
            .call_streaming(
                "vm.wait_ready",
                json!({"vm": vm, "timeout_secs": 180}),
                Duration::from_secs(200),
                &mut |_| {},
            )
            .unwrap();
        eprintln!(
            "a kept VM is ready after {:.1} s: {ready}",
            started.elapsed().as_secs_f64()
        );
        cli.call("vm.force_stop", json!({"vm": vm})).unwrap();
        cli.call("vm.delete", json!({"vm": vm})).unwrap();
    }

    // 5. A run that is cancelled in the middle leaves nothing behind.
    let waits = fails.replace("run: ['false']", "run: [sleep, '600']");
    let id = cli.call("test.run", json!({"yaml": waits})).unwrap()["id"].clone();
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        let r = cli.call("test.show", json!({"run": id})).unwrap();
        if r["targets"][0]["state"] == "running" {
            break;
        }
        assert!(Instant::now() < deadline, "{r:#}");
        std::thread::sleep(Duration::from_millis(300));
    }
    cli.call("test.cancel", json!({"run": id})).unwrap();
    let done = cli
        .call_streaming(
            "test.watch",
            json!({"run": id}),
            Duration::from_secs(120),
            &mut |_| {},
        )
        .unwrap();
    assert_eq!(done["state"], "cancelled", "{done:#}");
    assert_eq!(run_vms(&mut cli), Vec::<Value>::new());
}

#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR, AVM_TEST_WINDOWS_DATA_DIR with a Windows template, and the OpenSSH client"]
fn windows_vms_of_a_target_find_each_other() {
    let qemu = env_path("AVM_TEST_QEMU_DIR");
    let data = env_path("AVM_TEST_WINDOWS_DATA_DIR");
    let avmd = TestAvmd::start_with_data("hwn", &qemu, &data);
    let mut cli = avmd.client(ClientKind::Cli);
    let template = std::env::var("AVM_TEST_WINDOWS_TEMPLATE").unwrap_or_else(|_| "win11".into());
    let suite = r#"
schema: 4
name: windows-pair
targets: [{template: TEMPLATE, name: windows, memory_mib: 4096, vcpus: 2}]
helpers: [{name: server, template: TEMPLATE, memory_mib: 4096, vcpus: 2}]
setup:
  - name: serve
    on: server
    script: |
      Set-Content -Path serve.ps1 -Value @'
      $listener = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Any, 8000)
      $listener.Start()
      while ($true) {
          $client = $listener.AcceptTcpClient()
          $text = [Text.Encoding]::ASCII.GetBytes("hello from $env:COMPUTERNAME")
          $client.GetStream().Write($text, 0, $text.Length)
          $client.Close()
      }
      '@
      $run = New-ScheduledTaskAction -Execute powershell.exe -Argument "-NoProfile -ExecutionPolicy Bypass -File $PWD\serve.ps1"
      Register-ScheduledTask -TaskName serve -User SYSTEM -Action $run | Out-Null
      Start-ScheduledTask -TaskName serve
  - name: who
    on: server
    script: $env:COMPUTERNAME
steps:
  - name: ask
    script: |
      for ($i = 0; ; $i++) {
          try { $client = [Net.Sockets.TcpClient]::new('server', 8000); break }
          catch { if ($i -ge 60) { throw }; Start-Sleep -Milliseconds 500 }
      }
      [IO.StreamReader]::new($client.GetStream()).ReadToEnd()
    expect: {stdout: {contains: [hello from]}}
  - name: the way back
    on: server
    run: [ping, -n, "2", target]
    expect: {stdout: {contains: ['10.213.77.10']}}
  - {name: plug, on: server, power: cut}
  - {name: back, on: server, power: restore}
  - name: the way back again
    on: server
    run: [ping, -n, "2", target]
    expect: {stdout: {contains: ['10.213.77.10']}}
"#
    .replace("TEMPLATE", &template);
    let done = run(&mut cli, "windows", yaml(&suite));
    let id = done["id"].clone();
    let left = run_vms(&mut cli);
    let logs = std::panic::catch_unwind(|| (log(&done, 0, "ask"), log(&done, 0, "who")));
    cli.call("test.delete_run", json!({"run": id})).unwrap();
    assert_eq!(done["state"], "passed", "{done:#}");
    assert_eq!(left, Vec::<Value>::new());
    let (answer, who) = logs.unwrap();
    assert_eq!(answer.trim(), format!("hello from {}", who.trim()));
}
