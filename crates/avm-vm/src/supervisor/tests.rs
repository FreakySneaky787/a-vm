// SPDX-License-Identifier: Apache-2.0

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::mpsc::channel;

use avm_domain::{GuestOs, HostOs, HostSupport, VmConfig};

use super::*;

#[derive(Default)]
struct FakeState {
    events: VecDeque<MachineEvent>,
    exited: Option<String>,
    status: String,
    calls: Vec<&'static str>,
    keys: Vec<String>,
    /// What the mouse and the keyboard did, by [`InputEvent`]'s fields.
    input: Vec<String>,
    /// The machine refuses this key.
    bad_key: Option<String>,
    /// What a screenshot shows.
    screen: Vec<u8>,
    /// How many screenshots were taken.
    shots: u32,
    /// Waiting for an event takes this long when there is none, as on the
    /// socket of a real machine.
    quiet_for: Option<Duration>,
    /// Like a boot loader, this key opens an editor: the screen changes.
    editor_key: Option<String>,
}

type Shared = Arc<Mutex<FakeState>>;

struct FakeMachine(Shared);

impl FakeMachine {
    fn state(&self) -> std::sync::MutexGuard<'_, FakeState> {
        self.0.lock().unwrap()
    }
}

impl Machine for FakeMachine {
    fn pid(&self) -> Option<u32> {
        Some(4242)
    }
    fn next_event(&mut self, timeout: Duration) -> Option<MachineEvent> {
        let (event, quiet) = {
            let mut s = self.state();
            (s.events.pop_front(), s.quiet_for)
        };
        if event.is_none() {
            std::thread::sleep(quiet.unwrap_or(timeout.min(Duration::from_millis(5))));
        }
        event
    }
    fn status(&mut self) -> Result<String, String> {
        Ok(self.state().status.clone())
    }
    fn pause(&mut self) -> Result<(), String> {
        let mut s = self.state();
        s.calls.push("pause");
        s.status = "paused".into();
        Ok(())
    }
    fn resume(&mut self) -> Result<(), String> {
        let mut s = self.state();
        s.calls.push("resume");
        s.status = "running".into();
        Ok(())
    }
    fn powerdown(&mut self) -> Result<(), String> {
        self.state().calls.push("powerdown");
        Ok(())
    }
    fn send_key(&mut self, qcode: &str) -> Result<(), String> {
        let mut s = self.state();
        if s.editor_key.as_deref() == Some(qcode) {
            s.screen = b"editor".to_vec();
        }
        s.keys.push(qcode.to_owned());
        Ok(())
    }
    fn input(&mut self, events: &[InputEvent]) -> Result<(), String> {
        let mut s = self.state();
        for e in events {
            let text = match e {
                InputEvent::Key { qcode, .. } if s.bad_key.as_ref() == Some(qcode) => {
                    return Err("no such key".into());
                }
                InputEvent::Key { qcode, down } => format!("{qcode} {down}"),
                InputEvent::Button { button, down } => format!("{button} {down}"),
                InputEvent::Pointer { x, y } => format!("{x},{y}"),
                InputEvent::Pause(_) => panic!("the supervisor makes the pauses"),
            };
            s.input.push(text);
        }
        Ok(())
    }
    fn screendump(&mut self, path: &std::path::Path) -> Result<(), String> {
        let screen = {
            let mut s = self.state();
            s.shots += 1;
            s.screen.clone()
        };
        std::fs::write(path, screen).map_err(|e| e.to_string())
    }
    fn exited(&mut self) -> Option<String> {
        self.state().exited.clone()
    }
    fn kill(&mut self) -> Result<String, String> {
        let mut s = self.state();
        s.calls.push("kill");
        s.exited = Some("killed".into());
        Ok("killed".into())
    }
    fn cut_power(&mut self) -> Result<String, String> {
        let mut s = self.state();
        s.calls.push("cut");
        s.exited = Some("killed".into());
        Ok("killed".into())
    }
    fn log_tail(&self) -> String {
        "qemu: something broke".into()
    }
}

#[derive(Default)]
struct FakeBackend {
    machines: Mutex<Vec<Shared>>,
    fail: Option<String>,
    relaunch: bool,
    appended: Mutex<Vec<bool>>,
}

impl FakeBackend {
    fn machine(&self, i: usize) -> Shared {
        Arc::clone(&self.machines.lock().unwrap()[i])
    }
    fn launches(&self) -> usize {
        self.machines.lock().unwrap().len()
    }
}

impl Backend for FakeBackend {
    fn host(&self) -> Result<HostSupport, String> {
        Ok(HostSupport::from_platform(
            HostOs::Linux,
            avm_domain::Accelerator::Kvm,
            true,
        ))
    }
    fn launch(&self, request: &LaunchRequest) -> Result<Box<dyn Machine>, String> {
        self.appended.lock().unwrap().push(request.append_serial);
        if let Some(e) = &self.fail {
            return Err(e.clone());
        }
        let shared = Arc::new(Mutex::new(FakeState {
            status: "running".into(),
            ..FakeState::default()
        }));
        self.machines.lock().unwrap().push(Arc::clone(&shared));
        Ok(Box::new(FakeMachine(shared)))
    }
    fn reboot_relaunches(&self) -> bool {
        self.relaunch
    }
    fn log_files(&self, _vm_dir: &std::path::Path) -> Vec<crate::LogFile> {
        Vec::new()
    }
}

struct Harness {
    backend: Arc<FakeBackend>,
    updates: Arc<Mutex<Vec<Update>>>,
    commands: Sender<Command>,
    thread: Option<JoinHandle<()>>,
}

fn request() -> LaunchRequest {
    LaunchRequest {
        vm_id: "0123456789abcdef0123456789abcdef".into(),
        config: VmConfig::with_defaults("t", GuestOs::Linux),
        vm_dir: PathBuf::from("vm"),
        run_dir: PathBuf::from("run"),
        ssh_forward_port: None,
        qga_socket: None,
        restrict_network: false,
        test_port: None,
        setup_volume: None,
        boot_keys: false,
        boot_menu_enter: false,
        shell_serial: false,
        append_serial: false,
    }
}

fn launch(backend: FakeBackend) -> (Harness, Result<(), String>) {
    launch_request(backend, request())
}

fn launch_request(backend: FakeBackend, request: LaunchRequest) -> (Harness, Result<(), String>) {
    let backend = Arc::new(backend);
    let updates = Arc::new(Mutex::new(Vec::new()));
    let sink: Sink = {
        let updates = Arc::clone(&updates);
        Arc::new(move |u| updates.lock().unwrap().push(u))
    };
    let (tx, rx) = channel();
    let (thread, result) = start(backend.clone(), request, sink, rx);
    (
        Harness {
            backend,
            updates,
            commands: tx,
            thread,
        },
        result,
    )
}

impl Harness {
    fn states(&self) -> Vec<VmState> {
        self.updates
            .lock()
            .unwrap()
            .iter()
            .map(|u| u.state)
            .collect()
    }
    fn last(&self) -> Update {
        self.updates.lock().unwrap().last().cloned().unwrap()
    }
    fn send(&self, make: impl FnOnce(Reply) -> Command) -> Result<VmState, String> {
        request_cmd(&self.commands, make)
    }
    fn machine(&self) -> Shared {
        self.backend.machine(self.backend.launches() - 1)
    }
    /// Waits until the supervisor thread has ended.
    fn join(mut self) -> Vec<Update> {
        self.thread.take().unwrap().join().unwrap();
        self.updates.lock().unwrap().clone()
    }
    fn wait_for(&self, state: VmState) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !self.states().contains(&state) {
            assert!(Instant::now() < deadline, "no {state}: {:?}", self.states());
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

fn request_cmd(
    commands: &Sender<Command>,
    make: impl FnOnce(Reply) -> Command,
) -> Result<VmState, String> {
    super::request(commands, make, Duration::from_secs(5))
}

fn shutdown(timeout_ms: u64, force_after: bool) -> impl FnOnce(Reply) -> Command {
    move |reply| Command::Shutdown {
        timeout: Duration::from_millis(timeout_ms),
        force_after,
        reply,
    }
}

#[test]
fn pause_resume_and_force_stop() {
    let (h, started) = launch(FakeBackend::default());
    started.unwrap();
    assert_eq!(h.states(), [VmState::Running]);
    assert_eq!(h.last().pid, Some(4242));

    assert_eq!(h.send(Command::Pause), Ok(VmState::Paused));
    // Refused by the state machine, answered without touching the machine.
    assert!(h.send(Command::Pause).unwrap_err().contains("paused"));
    assert!(
        h.send(shutdown(1000, false))
            .unwrap_err()
            .contains("resume")
    );
    assert_eq!(h.send(Command::Resume), Ok(VmState::Running));
    assert_eq!(h.send(Command::ForceStop), Ok(VmState::Stopped));
    let machine = h.machine();
    let commands = h.commands.clone();
    let updates = h.join();
    assert_eq!(
        machine.lock().unwrap().calls,
        ["pause", "resume", "kill"],
        "the refused commands never reached the machine"
    );
    let states: Vec<_> = updates.iter().map(|u| u.state).collect();
    assert_eq!(
        states,
        [
            VmState::Running,
            VmState::Paused,
            VmState::Running,
            VmState::Stopped
        ]
    );
    let last = updates.last().unwrap();
    assert!(last.last && last.pid.is_none());
    assert_eq!(last.reason.as_deref(), Some("force-stopped"));
    // The supervisor is gone; later commands fail instead of hanging.
    assert!(request_cmd(&commands, Command::Pause).is_err());
}

#[test]
fn guest_power_off_ends_in_stopped() {
    let (h, started) = launch(FakeBackend::default());
    started.unwrap();
    assert_eq!(h.send(shutdown(60_000, false)), Ok(VmState::ShuttingDown));
    {
        let m = h.machine();
        let mut m = m.lock().unwrap();
        m.events.push_back(MachineEvent::Shutdown {
            guest: true,
            reboot: false,
            reason: "guest-shutdown".into(),
        });
        m.events.push_back(MachineEvent::Stopped);
    }
    h.wait_for(VmState::ShuttingDown);
    // QEMU exits only after the event was processed.
    std::thread::sleep(Duration::from_millis(50));
    h.machine().lock().unwrap().exited = Some("exit code: 0".into());
    let updates = h.join();
    let last = updates.last().unwrap();
    assert_eq!(last.state, VmState::Stopped);
    assert_eq!(last.reason.as_deref(), Some("the guest powered off"));
    assert!(
        !updates.iter().any(|u| u.state == VmState::Paused),
        "the STOP during power-off is not a pause: {updates:?}"
    );
}

#[test]
fn guest_initiated_power_off_without_a_request() {
    let (h, started) = launch(FakeBackend::default());
    started.unwrap();
    h.machine()
        .lock()
        .unwrap()
        .events
        .push_back(MachineEvent::Shutdown {
            guest: true,
            reboot: false,
            reason: "guest-shutdown".into(),
        });
    h.wait_for(VmState::ShuttingDown);
    h.machine().lock().unwrap().exited = Some("exit code: 0".into());
    let updates = h.join();
    assert_eq!(updates.last().unwrap().state, VmState::Stopped);
}

#[test]
fn unexpected_exit_is_a_crash_with_the_log_tail() {
    let (h, started) = launch(FakeBackend::default());
    started.unwrap();
    h.machine().lock().unwrap().exited = Some("exit code: 1".into());
    let updates = h.join();
    let last = updates.last().unwrap();
    assert_eq!(last.state, VmState::Crashed);
    let reason = last.reason.as_deref().unwrap();
    assert!(reason.contains("exit code: 1"), "{reason}");
    assert!(reason.contains("something broke"), "{reason}");
}

#[test]
fn failed_launch_reports_stopped_and_the_error() {
    let (h, started) = launch(FakeBackend {
        fail: Some("no accelerator".into()),
        ..FakeBackend::default()
    });
    assert_eq!(started, Err("no accelerator".into()));
    let updates = h.join();
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].state, VmState::Stopped);
    assert!(updates[0].last);
    assert!(
        updates[0]
            .reason
            .as_deref()
            .unwrap()
            .contains("no accelerator")
    );
}

#[test]
fn shutdown_timeout_returns_to_running_or_forces_off() {
    let (h, started) = launch(FakeBackend::default());
    started.unwrap();
    assert_eq!(h.send(shutdown(100, false)), Ok(VmState::ShuttingDown));
    let deadline = Instant::now() + Duration::from_secs(5);
    while h.states().last() != Some(&VmState::Running) || h.states().len() < 3 {
        assert!(Instant::now() < deadline, "{:?}", h.states());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(h.last().reason.unwrap().contains("did not power off"));

    assert_eq!(h.send(shutdown(100, true)), Ok(VmState::ShuttingDown));
    let machine = h.machine();
    let updates = h.join();
    let last = updates.last().unwrap();
    assert_eq!(last.state, VmState::Stopped);
    assert!(last.reason.as_deref().unwrap().contains("forced off"));
    assert!(machine.lock().unwrap().calls.contains(&"kill"));
}

#[test]
fn guest_reboot_relaunches_when_the_backend_exits_on_reboot() {
    let (h, started) = launch(FakeBackend {
        relaunch: true,
        ..FakeBackend::default()
    });
    started.unwrap();
    {
        let m = h.machine();
        let mut m = m.lock().unwrap();
        m.events.push_back(MachineEvent::Shutdown {
            guest: true,
            reboot: true,
            reason: "guest-reset".into(),
        });
    }
    std::thread::sleep(Duration::from_millis(50));
    h.backend.machine(0).lock().unwrap().exited = Some("exit code: 0".into());
    let deadline = Instant::now() + Duration::from_secs(5);
    while h.backend.launches() < 2 || h.states().len() < 2 {
        assert!(Instant::now() < deadline, "{:?}", h.states());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(h.last().state, VmState::Running);
    assert_eq!(h.last().reason.as_deref(), Some("the guest rebooted"));
    assert_eq!(h.send(Command::ForceStop), Ok(VmState::Stopped));
    let updates = h.join();
    assert!(!updates.iter().any(|u| u.state == VmState::Crashed));
}

#[test]
fn in_place_reset_keeps_the_machine() {
    let (h, started) = launch(FakeBackend::default());
    started.unwrap();
    {
        let m = h.machine();
        let mut m = m.lock().unwrap();
        m.events.push_back(MachineEvent::Shutdown {
            guest: true,
            reboot: true,
            reason: "guest-reset".into(),
        });
        m.events.push_back(MachineEvent::Reset);
    }
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(h.states(), [VmState::Running]);
    assert_eq!(h.backend.launches(), 1);
    assert_eq!(h.send(Command::ForceStop), Ok(VmState::Stopped));
    h.join();
}

#[test]
fn cut_power_ends_the_machine_without_a_word() {
    let (h, started) = launch(FakeBackend::default());
    started.unwrap();
    assert_eq!(h.send(Command::CutPower), Ok(VmState::Stopped));
    assert_eq!(h.machine().lock().unwrap().calls, ["cut"]);
    let updates = h.join();
    let last = updates.last().unwrap();
    // Asked for, so it is no crash.
    assert_eq!(last.state, VmState::Stopped);
    assert_eq!(last.reason.as_deref(), Some("its power was cut"));
}

#[test]
fn unrequested_stop_is_reported_as_paused_with_the_reason() {
    let (h, started) = launch(FakeBackend::default());
    started.unwrap();
    {
        let m = h.machine();
        let mut m = m.lock().unwrap();
        m.status = "internal-error".into();
        m.events.push_back(MachineEvent::Stopped);
    }
    h.wait_for(VmState::Paused);
    assert_eq!(
        h.last().reason.as_deref(),
        Some("guest stopped: internal-error")
    );
    assert_eq!(h.send(Command::ForceStop), Ok(VmState::Stopped));
    h.join();
}

#[test]
fn a_dropped_owner_stops_the_machine() {
    let (h, started) = launch(FakeBackend::default());
    started.unwrap();
    let machine = h.machine();
    let Harness {
        commands,
        thread,
        updates,
        ..
    } = h;
    drop(commands);
    thread.unwrap().join().unwrap();
    assert!(machine.lock().unwrap().calls.contains(&"kill"));
    assert_eq!(
        updates.lock().unwrap().last().unwrap().state,
        VmState::Stopped
    );
}

fn scratch_run_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("avm-vm-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Waits for the first screenshot. A screen drawn before it would be the
/// first picture, which only counts as a menu after `FIRST_SCREEN_GRACE`.
fn wait_for_first_shot(h: &Harness) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while h.machine().lock().unwrap().shots == 0 {
        assert!(Instant::now() < deadline, "no screenshot taken");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn boot_menu_done(h: &Harness) -> bool {
    let (tx, rx) = channel();
    h.commands.send(Command::BootMenuDone(tx)).unwrap();
    rx.recv_timeout(Duration::from_secs(5)).unwrap()
}

#[test]
fn boot_menu_enter_presses_ret_on_a_still_screen() {
    let run_dir = scratch_run_dir("menu");
    let mut req = request();
    req.run_dir = run_dir.clone();
    req.boot_menu_enter = true;
    let (h, started) = launch_request(FakeBackend::default(), req);
    started.unwrap();
    wait_for_first_shot(&h);
    h.machine().lock().unwrap().screen = b"menu".to_vec();
    let deadline = Instant::now() + Duration::from_secs(10);
    while h.machine().lock().unwrap().keys.is_empty() {
        assert!(Instant::now() < deadline, "no key pressed");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(h.machine().lock().unwrap().keys, ["ret"]);
    assert!(!boot_menu_done(&h));
    // The menu reacts: the screen changes, and the handling ends.
    h.machine().lock().unwrap().screen = b"booting".to_vec();
    while !boot_menu_done(&h) {
        assert!(Instant::now() < deadline, "the boot menu never ended");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(h.machine().lock().unwrap().keys, ["ret"]);
    assert_eq!(h.send(Command::ForceStop), Ok(VmState::Stopped));
    h.join();
    let _ = std::fs::remove_dir_all(run_dir);
}

fn boots(h: &Harness) -> u32 {
    let (tx, rx) = channel();
    h.commands.send(Command::Boots(tx)).unwrap();
    rx.recv_timeout(Duration::from_secs(5)).unwrap()
}

#[test]
fn a_reset_counts_as_a_boot() {
    let run_dir = scratch_run_dir("reset");
    let mut req = request();
    req.run_dir = run_dir.clone();
    req.boot_menu_enter = true;
    let (h, started) = launch_request(FakeBackend::default(), req);
    started.unwrap();
    assert_eq!(boots(&h), 1);
    // The menu is passed: a picture, then a still one, a press, a change.
    for screen in [&b"bios"[..], b"menu", b"menu"] {
        h.machine().lock().unwrap().screen = screen.to_vec();
        std::thread::sleep(Duration::from_millis(2100));
    }
    h.machine().lock().unwrap().screen = b"booted".to_vec();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !boot_menu_done(&h) {
        assert!(Instant::now() < deadline, "the boot menu never ended");
        std::thread::sleep(Duration::from_millis(100));
    }
    h.machine()
        .lock()
        .unwrap()
        .events
        .push_back(MachineEvent::Reset);
    while boots(&h) != 2 {
        assert!(Instant::now() < deadline, "the reset was not counted");
        std::thread::sleep(Duration::from_millis(50));
    }
    // The boot menu is handled again after the reboot.
    assert!(!boot_menu_done(&h));
    assert_eq!(h.send(Command::ForceStop), Ok(VmState::Stopped));
    h.join();
    let _ = std::fs::remove_dir_all(run_dir);
}

#[test]
fn a_relaunch_counts_as_a_boot() {
    let (h, started) = launch(FakeBackend {
        relaunch: true,
        ..FakeBackend::default()
    });
    started.unwrap();
    assert_eq!(boots(&h), 1);
    {
        let m = h.machine();
        let mut m = m.lock().unwrap();
        m.events.push_back(MachineEvent::Shutdown {
            guest: true,
            reboot: true,
            reason: "guest-reset".into(),
        });
    }
    // The reboot event first, then the exit (as QEMU under WHPX does).
    std::thread::sleep(Duration::from_millis(50));
    h.backend.machine(0).lock().unwrap().exited = Some("exit code: 0".into());
    let deadline = Instant::now() + Duration::from_secs(10);
    while h.backend.launches() < 2 {
        assert!(Instant::now() < deadline, "no relaunch");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(boots(&h), 2);
    // The serial log goes on, as after a reset in place.
    assert_eq!(*h.backend.appended.lock().unwrap(), [false, true]);
    assert_eq!(h.send(Command::ForceStop), Ok(VmState::Stopped));
    h.join();
}

#[test]
fn the_kernel_edit_is_typed_at_the_menu() {
    let run_dir = scratch_run_dir("edit");
    let mut req = request();
    req.run_dir = run_dir.clone();
    req.boot_menu_enter = true;
    req.config.live_iso = Some(avm_domain::LiveIso {
        template_id: "t".into(),
        iso_sha256: "a".repeat(64),
        boot_menu_enter: true,
        ready_text: None,
        login_user: Some("user".into()),
        kernel_edit: Some(avm_domain::KernelEdit::Isolinux),
    });
    let (h, started) = launch_request(FakeBackend::default(), req);
    started.unwrap();
    wait_for_first_shot(&h);
    {
        let machine = h.machine();
        let mut m = machine.lock().unwrap();
        m.editor_key = Some("tab".into());
        m.screen = b"menu".to_vec();
    }
    let deadline = Instant::now() + 3 * crate::bootmenu::FIRST_SCREEN_GRACE;
    while !h
        .machine()
        .lock()
        .unwrap()
        .keys
        .last()
        .is_some_and(|k| k == "ret")
    {
        assert!(Instant::now() < deadline, "no edit typed");
        std::thread::sleep(Duration::from_millis(100));
    }
    let keys = h.machine().lock().unwrap().keys.clone();
    // The screen changed from the first picture to the menu: a possible
    // countdown was stopped first.
    let keys: Vec<String> = keys
        .into_iter()
        .skip_while(|k| k == crate::bootmenu::COUNTDOWN_STOP_KEY)
        .collect();
    let mut expected = vec!["tab".to_owned(), "end".to_owned()];
    expected.extend(crate::keytext::keys_for(crate::bootmenu::SERIAL_GETTY_ARG).unwrap());
    expected.push("ret".into());
    assert_eq!(keys, expected);
    assert!(boot_menu_done(&h));
    assert_eq!(h.send(Command::ForceStop), Ok(VmState::Stopped));
    h.join();
    let _ = std::fs::remove_dir_all(run_dir);
}

#[test]
fn boot_menu_done_is_true_without_boot_menu_enter() {
    let (h, started) = launch(FakeBackend::default());
    started.unwrap();
    assert!(boot_menu_done(&h));
    assert_eq!(h.send(Command::ForceStop), Ok(VmState::Stopped));
    h.join();
}

#[test]
fn send_key_and_screendump_commands_reach_the_machine() {
    let run_dir = scratch_run_dir("shot");
    let (h, started) = launch(FakeBackend::default());
    started.unwrap();
    h.machine().lock().unwrap().screen = b"png".to_vec();
    assert_eq!(
        h.send(|reply| Command::SendKey {
            qcode: "esc".into(),
            reply
        }),
        Ok(VmState::Running)
    );
    let shot = run_dir.join("shot.png");
    assert_eq!(
        h.send(|reply| Command::Screendump {
            path: shot.clone(),
            reply
        }),
        Ok(VmState::Running)
    );
    assert_eq!(std::fs::read(&shot).unwrap(), b"png");
    assert_eq!(h.machine().lock().unwrap().keys, ["esc"]);
    // Allowed while paused, too.
    assert_eq!(h.send(Command::Pause), Ok(VmState::Paused));
    assert_eq!(
        h.send(|reply| Command::SendKey {
            qcode: "ret".into(),
            reply
        }),
        Ok(VmState::Paused)
    );
    assert_eq!(h.send(Command::ForceStop), Ok(VmState::Stopped));
    h.join();
    let _ = std::fs::remove_dir_all(run_dir);
}

fn key(qcode: &str, down: bool) -> InputEvent {
    InputEvent::Key {
        qcode: qcode.into(),
        down,
    }
}

fn button(down: bool) -> InputEvent {
    InputEvent::Button {
        button: "left",
        down,
    }
}

#[test]
fn input_reaches_the_machine_in_order_and_with_its_pauses() {
    let (h, started) = launch(FakeBackend::default());
    started.unwrap();
    let before = Instant::now();
    let events = vec![
        InputEvent::Pointer { x: 5, y: 32767 },
        InputEvent::Pause(Duration::from_millis(120)),
        key("ctrl", true),
        button(true),
        InputEvent::Pause(Duration::from_millis(120)),
        button(false),
        key("ctrl", false),
    ];
    assert_eq!(
        h.send(|reply| Command::Input { events, reply }),
        Ok(VmState::Running)
    );
    assert!(before.elapsed() >= Duration::from_millis(240));
    assert_eq!(
        h.machine().lock().unwrap().input,
        [
            "5,32767",
            "ctrl true",
            "left true",
            "left false",
            "ctrl false"
        ]
    );
    assert_eq!(h.send(Command::ForceStop), Ok(VmState::Stopped));
    h.join();
}

#[test]
fn one_input_after_another_does_not_wait_for_events() {
    let (h, started) = launch(FakeBackend::default());
    started.unwrap();
    h.machine().lock().unwrap().quiet_for = Some(Duration::from_millis(200));
    let tap = || {
        h.send(|reply| Command::Input {
            events: vec![key("a", true), key("a", false)],
            reply,
        })
    };
    tap().unwrap();
    let before = Instant::now();
    for _ in 0..10 {
        tap().unwrap();
    }
    // Two seconds with a wait after each.
    let took = before.elapsed();
    assert!(took < Duration::from_millis(1000), "{took:?}");
    assert_eq!(h.send(Command::ForceStop), Ok(VmState::Stopped));
    h.join();
}

#[test]
fn a_machine_that_ends_is_noticed_during_a_long_input() {
    let (h, started) = launch(FakeBackend::default());
    started.unwrap();
    h.machine().lock().unwrap().exited = Some("exit code 1".into());
    let before = Instant::now();
    loop {
        let (reply, answer) = channel();
        let events = vec![key("a", true), InputEvent::Pause(Duration::from_millis(50))];
        // The supervisor has ended when nobody takes or answers it.
        if h.commands.send(Command::Input { events, reply }).is_err()
            || !matches!(answer.recv(), Ok(Ok(_)))
        {
            break;
        }
        assert!(before.elapsed() < Duration::from_secs(5), "never noticed");
    }
    h.join();
}

#[test]
fn a_power_off_behind_other_events_is_no_crash() {
    let (h, started) = launch(FakeBackend::default());
    started.unwrap();
    {
        // As after a second of inputs: the machine is gone already, and what
        // it said last is still to be read.
        let machine = h.machine();
        let mut m = machine.lock().unwrap();
        m.events.push_back(MachineEvent::Other("RTC_CHANGE".into()));
        m.events
            .push_back(MachineEvent::Other("VSERPORT_CHANGE".into()));
        m.events.push_back(MachineEvent::Shutdown {
            guest: true,
            reboot: false,
            reason: "guest-shutdown".into(),
        });
        m.exited = Some("exit code 0".into());
    }
    let updates = Arc::clone(&h.updates);
    h.join();
    let last = updates.lock().unwrap().last().cloned().unwrap();
    assert_eq!(last.state, VmState::Stopped, "{last:?}");
}

#[test]
fn nothing_stays_pressed_when_the_input_fails() {
    let (h, started) = launch(FakeBackend::default());
    started.unwrap();
    h.machine().lock().unwrap().bad_key = Some("x".into());
    let events = vec![
        key("shift", true),
        button(true),
        InputEvent::Pause(Duration::from_millis(1)),
        key("x", true),
        InputEvent::Pause(Duration::from_millis(1)),
        key("y", true),
    ];
    let e = h
        .send(|reply| Command::Input { events, reply })
        .unwrap_err();
    assert!(e.contains("no such key"), "{e}");
    assert_eq!(
        h.machine().lock().unwrap().input,
        ["shift true", "left true", "left false", "shift false"]
    );
    // So long a list would keep the supervisor from everything else.
    let events = vec![InputEvent::Pause(MAX_INPUT_TIME + Duration::from_millis(1))];
    let e = h
        .send(|reply| Command::Input { events, reply })
        .unwrap_err();
    assert!(e.contains("too long"), "{e}");
    assert_eq!(h.send(Command::ForceStop), Ok(VmState::Stopped));
    h.join();
}

/// A VM that ends while someone asks for its boots has not rebooted.
#[test]
fn an_ended_vm_does_not_answer_with_a_boot_count() {
    let (commands, queued) = channel();
    let (tx, rx) = channel();
    commands.send(Command::Boots(tx)).unwrap();
    fail_queued(&queued);
    assert!(rx.recv().is_err());
}
