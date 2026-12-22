// SPDX-License-Identifier: Apache-2.0

//! The bridge against a real `avmd` running in this test process, and
//! against a minimal stand-in server for the reconnect case: a real `avmd`
//! never exits for idleness while a client (the bridge) is connected.

mod common;

use std::path::Path;
use std::time::{Duration, Instant};

use avm_desktop::bridge::{Bridge, BridgeError};
use avm_domain::ClientKind;
use avm_ipc::{Client, RunDir};
use avm_qemu::{RuntimeSearch, RuntimeSource};
use avm_storage::DataLayout;
use common::{FakeAvmd, no_start, scratch};
use serde_json::json;

/// Starts a real `avmd` on `root/run` with its data in `root/data` and no
/// QEMU, and waits until it accepts connections.
fn start_avmd(root: &Path) -> RunDir {
    let run_dir = RunDir::new(root.join("run")).unwrap();
    let config = avmd::Config {
        run_dir: run_dir.clone(),
        idle_timeout: Duration::from_secs(3600),
        data: DataLayout::new(root.join("data")).unwrap(),
        runtime: RuntimeSearch {
            explicit: Some((root.join("no-qemu"), RuntimeSource::Environment)),
            managed_root: None,
            path_var: None,
        },
        novnc_dir: None,
        guest_tools_dir: Some(root.join("no-guest-tools")),
    };
    std::thread::spawn(move || avmd::run(&config));
    let deadline = Instant::now() + Duration::from_secs(20);
    while Client::connect(&run_dir, ClientKind::Cli).is_err() {
        assert!(Instant::now() < deadline, "avmd did not come up");
        std::thread::sleep(Duration::from_millis(50));
    }
    run_dir
}

#[test]
fn version_and_doctor_are_forwarded() {
    let root = scratch("vd");
    let run_dir = start_avmd(&root);
    let bridge = Bridge::new(run_dir, no_start(&root));

    let version = bridge.call("version", json!({})).unwrap();
    assert_eq!(version["server"], "avmd", "{version}");
    assert!(
        version["protocol"].as_str().unwrap().starts_with("1."),
        "{version}"
    );

    let doctor = bridge.call("doctor", json!({})).unwrap();
    let checks = doctor["checks"].as_array().expect("checks");
    assert!(checks.iter().any(|c| c["name"] == "host"), "{doctor}");
}

#[test]
fn unlisted_method_is_refused_without_connecting() {
    let root = scratch("ul");
    let bridge = Bridge::new(RunDir::new(root.join("run")).unwrap(), no_start(&root));
    assert_eq!(
        bridge.call("guest.exec", json!({})),
        Err(BridgeError::NotAllowed {
            method: "guest.exec".into()
        })
    );
    // Nothing tried to start avmd: its log would be there.
    assert!(!root.join("run").join("avmd.log").exists());
}

#[test]
fn start_failure_is_reported_as_start_error() {
    let root = scratch("sf");
    let options = no_start(&root);
    let missing = options.avmd.display().to_string();
    let bridge = Bridge::new(RunDir::new(root.join("run")).unwrap(), options);
    match bridge.call("version", json!({})) {
        Err(BridgeError::Start { message }) => {
            assert!(message.contains(&missing), "{message}")
        }
        other => panic!("expected a start error, got {other:?}"),
    }
}

#[test]
fn reconnects_after_avmd_went_away() {
    let root = scratch("rc");
    let run_dir = RunDir::new(root.join("run")).unwrap();
    let first = FakeAvmd::start(&run_dir, 1111);
    let bridge = Bridge::new(run_dir.clone(), no_start(&root));
    assert_eq!(bridge.call("version", json!({})).unwrap()["pid"], 1111);

    first.kill();
    let _second = FakeAvmd::start(&run_dir, 2222);

    // The first call after the loss may report it; the next one reconnects.
    let pid = match bridge.call("version", json!({})) {
        Ok(v) => v["pid"].clone(),
        Err(BridgeError::Connection { .. }) => {
            bridge.call("version", json!({})).unwrap()["pid"].clone()
        }
        Err(e) => panic!("unexpected error: {e:?}"),
    };
    assert_eq!(pid, 2222);
}

#[test]
fn call_existing_never_starts_avmd() {
    let root = scratch("ce");
    let run_dir = RunDir::new(root.join("run")).unwrap();
    let bridge = Bridge::new(run_dir.clone(), no_start(&root));
    assert!(
        matches!(
            bridge.call_existing("version", json!({})),
            Err(BridgeError::Connection { .. })
        ),
        "a refresh must not start avmd"
    );
    // Nothing tried to start avmd: its log would be there.
    assert!(!run_dir.log().exists());

    let _avmd = FakeAvmd::start(&run_dir, 3333);
    assert_eq!(
        bridge.call_existing("version", json!({})).unwrap()["pid"],
        3333
    );
}

#[test]
fn a_long_call_does_not_hold_up_other_calls() {
    let root = scratch("lc");
    let run_dir = RunDir::new(root.join("run")).unwrap();
    let _avmd = FakeAvmd::start(&run_dir, 4444);
    let bridge = std::sync::Arc::new(Bridge::new(run_dir, no_start(&root)));
    // The shared connection exists before the long call starts.
    bridge.call("version", json!({})).unwrap();

    let long = {
        let bridge = bridge.clone();
        std::thread::spawn(move || bridge.call("media.add", json!({"path": "x.iso"})))
    };
    std::thread::sleep(Duration::from_millis(200));
    let started = Instant::now();
    assert_eq!(bridge.call("version", json!({})).unwrap()["pid"], 4444);
    assert!(
        started.elapsed() < Duration::from_millis(1000),
        "version waited {:?} behind media.add",
        started.elapsed()
    );
    assert_eq!(long.join().unwrap().unwrap()["id"], "m1");
}

#[test]
fn a_stream_hands_on_notifications_until_the_result() {
    let root = scratch("st");
    let run_dir = RunDir::new(root.join("run")).unwrap();
    let _fake = FakeAvmd::start(&run_dir, 4242);
    let bridge = Bridge::new(run_dir, no_start(&root));

    let never = std::sync::atomic::AtomicBool::new(false);
    let mut seen = Vec::new();
    let result = bridge
        .stream("test.watch", json!({"run": "r1"}), &never, &mut |m, p| {
            seen.push((m.to_owned(), p["n"].clone()))
        })
        .unwrap();
    assert_eq!(result["state"], "passed");
    assert_eq!(
        seen,
        vec![
            ("test.event".to_owned(), json!(0)),
            ("test.event".to_owned(), json!(1)),
            ("test.event".to_owned(), json!(2))
        ]
    );

    // Cancelled after the first event: nothing more is handed on, and the
    // connection is closed at the next notification instead of waiting for
    // avmd's answer.
    let cancelled = std::sync::atomic::AtomicBool::new(false);
    let mut count = 0;
    let stopped = bridge.stream(
        "test.watch",
        json!({"run": "r1"}),
        &cancelled,
        &mut |_, _| {
            count += 1;
            cancelled.store(true, std::sync::atomic::Ordering::SeqCst);
        },
    );
    assert_eq!(count, 1);
    assert!(
        matches!(stopped, Err(BridgeError::Connection { .. })),
        "{stopped:?}"
    );

    // Only stream methods stream.
    let refused = bridge
        .stream("vm.list", json!({}), &never, &mut |_, _| {})
        .unwrap_err();
    assert_eq!(
        refused,
        BridgeError::NotAllowed {
            method: "vm.list".into()
        }
    );
}
