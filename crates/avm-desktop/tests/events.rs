// SPDX-License-Identifier: Apache-2.0

//! The events connection against a stand-in `avmd`.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use avm_desktop::events::{EventSink, Link, Timing, pump};
use avm_ipc::RunDir;
use common::{FakeAvmd, scratch};
use serde_json::{Value, json};

#[derive(Debug, PartialEq)]
enum Seen {
    Link(Link),
    Vm(Value),
}

struct Collect(Sender<Seen>);

impl EventSink for Collect {
    fn link(&self, link: &Link) {
        let _ = self.0.send(Seen::Link(link.clone()));
    }
    fn vm_event(&self, params: Value) {
        let _ = self.0.send(Seen::Vm(params));
    }
}

fn next(rx: &Receiver<Seen>) -> Seen {
    rx.recv_timeout(Duration::from_secs(5))
        .expect("no event within 5 s")
}

/// Runs `pump` on its own thread, without a startup grace; the returned
/// flag stops it.
fn spawn(
    run_dir: &RunDir,
    retry: Duration,
) -> (Receiver<Seen>, Arc<AtomicBool>, std::thread::JoinHandle<()>) {
    spawn_with_grace(run_dir, retry, Duration::ZERO)
}

fn spawn_with_grace(
    run_dir: &RunDir,
    retry: Duration,
    grace: Duration,
) -> (Receiver<Seen>, Arc<AtomicBool>, std::thread::JoinHandle<()>) {
    let (tx, rx) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let (dir, flag) = (run_dir.clone(), stop.clone());
    let timing = Timing { retry, grace };
    let handle = std::thread::spawn(move || pump(dir, Collect(tx), flag, timing));
    (rx, stop, handle)
}

fn stop(flag: &AtomicBool, handle: std::thread::JoinHandle<()>) {
    flag.store(true, Ordering::SeqCst);
    let deadline = Instant::now() + Duration::from_secs(2);
    while !handle.is_finished() {
        assert!(Instant::now() < deadline, "pump did not stop within 2 s");
        std::thread::sleep(Duration::from_millis(20));
    }
    handle.join().unwrap();
}

#[test]
fn pump_reports_connected_and_forwards_vm_events() {
    let root = scratch("ec");
    let run_dir = RunDir::new(root.join("run")).unwrap();
    let fake = FakeAvmd::start(&run_dir, 1);
    let event =
        json!({"id": "a1", "name": "web", "state": "running", "previous": "starting", "at_ms": 1});
    fake.notify_after_subscribe(event.clone());
    let (rx, flag, handle) = spawn(&run_dir, Duration::from_millis(50));
    assert_eq!(next(&rx), Seen::Link(Link::Connected { older_avmd: None }));
    assert_eq!(next(&rx), Seen::Vm(event));
    stop(&flag, handle);
}

#[test]
fn pump_reports_disconnected_without_starting_avmd() {
    let root = scratch("ed");
    let run_dir = RunDir::new(root.join("run")).unwrap();
    let (rx, flag, handle) = spawn(&run_dir, Duration::from_millis(50));
    match next(&rx) {
        Seen::Link(Link::Disconnected { message }) => assert!(!message.is_empty()),
        other => panic!("expected a lost link, got {other:?}"),
    }
    stop(&flag, handle);
    assert!(!run_dir.socket().exists(), "something started avmd");
}

/// At the window's start, the window itself is starting avmd: a link that
/// comes up within the grace was never lost (no reload of the views).
#[test]
fn pump_does_not_report_a_lost_link_while_avmd_starts() {
    let root = scratch("eg");
    let run_dir = RunDir::new(root.join("run")).unwrap();
    let (rx, flag, handle) =
        spawn_with_grace(&run_dir, Duration::from_secs(60), Duration::from_secs(3));
    std::thread::sleep(Duration::from_millis(400));
    let _fake = FakeAvmd::start(&run_dir, 1);
    assert_eq!(next(&rx), Seen::Link(Link::Connected { older_avmd: None }));
    stop(&flag, handle);
}

#[test]
fn pump_reports_a_lost_link_after_the_grace() {
    let root = scratch("eh");
    let run_dir = RunDir::new(root.join("run")).unwrap();
    let started = Instant::now();
    let (rx, flag, handle) = spawn_with_grace(
        &run_dir,
        Duration::from_secs(60),
        Duration::from_millis(300),
    );
    assert!(matches!(next(&rx), Seen::Link(Link::Disconnected { .. })));
    assert!(started.elapsed() >= Duration::from_millis(300));
    stop(&flag, handle);
}

#[test]
fn pump_reconnects_after_avmd_went_away() {
    let root = scratch("er");
    let run_dir = RunDir::new(root.join("run")).unwrap();
    let first = FakeAvmd::start(&run_dir, 1);
    let (rx, flag, handle) = spawn(&run_dir, Duration::from_millis(50));
    assert_eq!(next(&rx), Seen::Link(Link::Connected { older_avmd: None }));
    first.kill();
    assert!(matches!(next(&rx), Seen::Link(Link::Disconnected { .. })));
    // Long enough for a retry that finds nobody. The link stays lost, with
    // another reason.
    std::thread::sleep(Duration::from_millis(300));
    let _second = FakeAvmd::start(&run_dir, 2);
    let back = loop {
        match next(&rx) {
            Seen::Link(Link::Disconnected { .. }) => {}
            other => break other,
        }
    };
    assert_eq!(back, Seen::Link(Link::Connected { older_avmd: None }));
    stop(&flag, handle);
}

#[test]
fn pump_reports_a_lost_link_once() {
    let root = scratch("eo");
    let run_dir = RunDir::new(root.join("run")).unwrap();
    let (rx, flag, handle) = spawn(&run_dir, Duration::from_millis(20));
    std::thread::sleep(Duration::from_millis(300));
    stop(&flag, handle);
    let seen: Vec<Seen> = rx.try_iter().collect();
    assert_eq!(seen.len(), 1, "{seen:?}");
}

#[test]
fn pump_stops_when_asked() {
    let root = scratch("es");
    let run_dir = RunDir::new(root.join("run")).unwrap();
    let _fake = FakeAvmd::start(&run_dir, 1);
    let (rx, flag, handle) = spawn(&run_dir, Duration::from_secs(60));
    assert_eq!(next(&rx), Seen::Link(Link::Connected { older_avmd: None }));
    stop(&flag, handle);
}
