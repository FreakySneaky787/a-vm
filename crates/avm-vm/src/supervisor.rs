// SPDX-License-Identifier: Apache-2.0

//! The per-VM supervisor thread (ADR-0016).
//!
//! The thread launches the machine, so the machine's process is a child of
//! that thread for its whole life. It then loops: apply queued client
//! commands, wait briefly for a backend event, check whether the process
//! ended, and check the deadlines. Every state change goes to the [`Sink`]
//! before the command that caused it is answered, so a client that reads
//! the state after its answer sees the new state.
//!
//! How a run ends:
//! - force-stop requested: `stopped`
//! - the process ended after a power-off event: `stopped`; after a guest
//!   reboot on a backend that ends the process on reboot, a new launch
//! - the process ended without one: `crashed`, with the exit status and the
//!   end of the backend's log

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use avm_domain::{LifecycleOp, VmState};

use crate::machine::{Backend, InputEvent, LaunchRequest, Machine, MachineEvent};

/// How long the loop waits for an event before it checks everything else.
const POLL: Duration = Duration::from_millis(100);
/// How long the loop waits for the next [`Command::Input`] after one. A long
/// text comes as many of them, and a wait for events after each would take
/// longer than the typing.
const NEXT_INPUT: Duration = Duration::from_millis(20);
/// For this long at most the inputs go on before the loop looks at
/// everything else.
const INPUTS_IN_A_ROW: Duration = Duration::from_secs(1);
/// After the control connection broke, the process must end within this.
const EXIT_AFTER_CONTROL_LOST: Duration = Duration::from_secs(10);
/// Most guest reboots within one minute that are handled by launching
/// again; more is a boot loop, and the VM is reported crashed.
const MAX_QUICK_RELAUNCHES: usize = 5;
/// The longest a [`Command::Input`] may take by its pauses: the supervisor
/// does nothing else meanwhile.
pub const MAX_INPUT_TIME: Duration = Duration::from_millis(500);

/// The answer to a [`Command`]: the state the VM is in afterwards.
pub type Reply = Sender<Result<VmState, String>>;

/// A client request for a running VM.
#[derive(Debug)]
pub enum Command {
    Pause(Reply),
    Resume(Reply),
    /// Presses the ACPI power button. If the guest has not powered off after
    /// `timeout`, the machine is killed when `force_after` is set; otherwise
    /// the VM returns to `running`.
    Shutdown {
        timeout: Duration,
        force_after: bool,
        reply: Reply,
    },
    ForceStop(Reply),
    /// Ends the machine as a power failure does.
    CutPower(Reply),
    /// Presses and releases one key (a QEMU `QKeyCode` name). Changes no
    /// state; answers with the current one.
    SendKey {
        qcode: String,
        reply: Reply,
    },
    /// Uses the mouse and the keyboard. The supervisor makes the pauses, at
    /// most [`MAX_INPUT_TIME`] in all. Whatever is still pressed at the end,
    /// or when it fails, is let go. Changes no state.
    Input {
        events: Vec<InputEvent>,
        reply: Reply,
    },
    /// Writes the screen to `path` as PNG. Changes no state.
    Screendump {
        path: PathBuf,
        reply: Reply,
    },
    /// Answers whether the boot-menu handling has ended (`true` if it never
    /// ran).
    BootMenuDone(Sender<bool>),
    /// Answers with the second serial line of a VM with a serial console
    /// login (`None` without one).
    SerialLine(Sender<Option<Arc<crate::serialline::SerialLine>>>),
    /// Answers how many boots this run has had: 1 at the start, one more
    /// for every guest reboot (a reset in place or a relaunch).
    Boots(Sender<u32>),
}

impl Command {
    /// The lifecycle operation, for the state machine; `None` for commands
    /// that change no state.
    fn op(&self) -> Option<LifecycleOp> {
        match self {
            Command::Pause(_) => Some(LifecycleOp::Pause),
            Command::Resume(_) => Some(LifecycleOp::Resume),
            Command::Shutdown { .. } => Some(LifecycleOp::Shutdown),
            Command::ForceStop(_) | Command::CutPower(_) => Some(LifecycleOp::ForceStop),
            Command::SendKey { .. }
            | Command::Input { .. }
            | Command::Screendump { .. }
            | Command::BootMenuDone(_)
            | Command::SerialLine(_)
            | Command::Boots(_) => None,
        }
    }

    /// Tells the sender the command cannot be carried out.
    fn refuse(self, why: String) {
        match self {
            Command::Pause(r)
            | Command::Resume(r)
            | Command::ForceStop(r)
            | Command::CutPower(r) => {
                let _ = r.send(Err(why));
            }
            Command::Shutdown { reply, .. }
            | Command::SendKey { reply, .. }
            | Command::Input { reply, .. }
            | Command::Screendump { reply, .. } => {
                let _ = reply.send(Err(why));
            }
            // Nothing runs any more, so no menu is being handled.
            Command::BootMenuDone(r) => {
                let _ = r.send(true);
            }
            Command::SerialLine(r) => {
                let _ = r.send(None);
            }
            // No answer: any number would read as a reboot.
            Command::Boots(_) => {}
        }
    }
}

/// A state change of one VM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Update {
    pub state: VmState,
    /// Why, in a short sentence, when it is not obvious (errors, guest
    /// actions, timeouts).
    pub reason: Option<String>,
    /// Process id of the machine while it runs.
    pub pid: Option<u32>,
    /// The supervisor ends after this update; the VM is no longer active.
    pub last: bool,
}

/// Receives every state change, on the supervisor thread. It may block
/// briefly (it persists the state), but must never wait for this VM's
/// supervisor, or the two deadlock.
pub type Sink = Arc<dyn Fn(Update) + Send + Sync>;

/// Starts `request` on a new supervisor thread and returns once the
/// machine runs or failed to start. Commands are read from `commands`; the
/// caller may queue them before the machine runs. If the launch fails, the
/// sink has already received the final `stopped` update.
pub fn start(
    backend: Arc<dyn Backend>,
    request: LaunchRequest,
    sink: Sink,
    commands: Receiver<Command>,
) -> (Option<JoinHandle<()>>, Result<(), String>) {
    let (launched_tx, launched_rx) = std::sync::mpsc::channel();
    let name = format!("vm-{}", &request.vm_id[..request.vm_id.len().min(8)]);
    let spawned = std::thread::Builder::new().name(name).spawn({
        let sink = Arc::clone(&sink);
        move || run(backend, request, sink, commands, launched_tx)
    });
    let thread = match spawned {
        Ok(thread) => thread,
        Err(e) => {
            let why = format!("cannot start a supervisor thread: {e}");
            sink(Update {
                state: VmState::Stopped,
                reason: Some(why.clone()),
                pid: None,
                last: true,
            });
            return (None, Err(why));
        }
    };
    let result = launched_rx
        .recv()
        .unwrap_or_else(|_| Err("the supervisor ended before the VM started".into()));
    (Some(thread), result)
}

/// Sends `make(reply)` to a supervisor and waits for its answer.
pub fn request(
    commands: &Sender<Command>,
    make: impl FnOnce(Reply) -> Command,
    timeout: Duration,
) -> Result<VmState, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    commands
        .send(make(tx))
        .map_err(|_| "the VM is not running".to_owned())?;
    match rx.recv_timeout(timeout) {
        Ok(result) => result,
        Err(RecvTimeoutError::Timeout) => Err(format!("no answer from the VM within {timeout:?}")),
        Err(RecvTimeoutError::Disconnected) => Err("the VM is not running".into()),
    }
}

struct PendingShutdown {
    deadline: Instant,
    timeout: Duration,
    force_after: bool,
}

/// How the loop ends.
struct End {
    state: VmState,
    reason: Option<String>,
    /// Answered after the final update (force-stop).
    reply: Option<Reply>,
}

impl End {
    fn stopped(reason: impl Into<String>) -> Self {
        End {
            state: VmState::Stopped,
            reason: Some(reason.into()),
            reply: None,
        }
    }

    fn crashed(reason: impl Into<String>) -> Self {
        End {
            state: VmState::Crashed,
            reason: Some(reason.into()),
            reply: None,
        }
    }
}

struct Run {
    backend: Arc<dyn Backend>,
    request: LaunchRequest,
    sink: Sink,
    machine: Box<dyn Machine>,
    state: VmState,
    shutdown: Option<PendingShutdown>,
    /// A power-off event arrived: the process is expected to end.
    powered_off: Option<String>,
    /// A guest reboot arrived and the process will end because of it.
    rebooting: bool,
    control_lost_at: Option<Instant>,
    relaunches: Vec<Instant>,
    /// Space presses for a Windows ISO's boot prompt (first launch only).
    boot_keys: Option<crate::bootkeys::BootKeys>,
    /// Enter at a live ISO's boot menu (first launch only), and when the
    /// next screenshot for it is due.
    boot_menu: Option<(crate::bootmenu::BootMenu, Instant)>,
    /// Boots of this run: 1, plus one per guest reboot.
    boots: u32,
    /// The second serial line (VMs with a serial console login).
    serial: Option<Arc<crate::serialline::SerialLine>>,
}

fn run(
    backend: Arc<dyn Backend>,
    request: LaunchRequest,
    sink: Sink,
    commands: Receiver<Command>,
    launched: Sender<Result<(), String>>,
) {
    let machine = match backend.launch(&request) {
        Ok(machine) => machine,
        Err(e) => {
            sink(Update {
                state: VmState::Stopped,
                reason: Some(format!("start failed: {e}")),
                pid: None,
                last: true,
            });
            fail_queued(&commands);
            let _ = launched.send(Err(e));
            return;
        }
    };
    let mut run = Run {
        backend,
        request,
        sink,
        machine,
        state: VmState::Starting,
        shutdown: None,
        powered_off: None,
        rebooting: false,
        control_lost_at: None,
        relaunches: Vec::new(),
        boot_keys: None,
        boot_menu: None,
        boots: 1,
        serial: None,
    };
    if let Some(connect) = run.backend.serial_connector(&run.request) {
        run.serial = Some(crate::serialline::SerialLine::start(
            run.request.vm_dir.join(crate::serialline::CONSOLE_LOG),
            connect,
        ));
    }
    if run.request.boot_keys {
        run.boot_keys = Some(crate::bootkeys::BootKeys::new(Instant::now()));
    }
    run.arm_boot_menu();
    let initial = run.observed_state();
    run.set(initial, None);
    let _ = launched.send(Ok(()));

    let end = run.supervise(&commands);
    if let Some(serial) = &run.serial {
        serial.stop();
    }
    // The machine is gone before the final update, so the VM's files are
    // free once the sink hears `last`.
    drop(run.machine);
    (run.sink)(Update {
        state: end.state,
        reason: end.reason,
        pid: None,
        last: true,
    });
    if let Some(reply) = end.reply {
        let _ = reply.send(Ok(end.state));
    }
    // Commands that arrived meanwhile must not wait for a supervisor that
    // is gone.
    fail_queued(&commands);
}

fn fail_queued(commands: &Receiver<Command>) {
    while let Ok(cmd) = commands.try_recv() {
        cmd.refuse("the VM is not running".into());
    }
}

impl Run {
    /// Starts the boot-menu handling of a launch (and of every reboot: a
    /// live ISO's menu comes back, and a login needs its kernel edit again).
    fn arm_boot_menu(&mut self) {
        if !self.request.boot_menu_enter {
            return;
        }
        let now = Instant::now();
        let edit = self
            .request
            .config
            .live_iso
            .as_ref()
            .is_some_and(|l| l.kernel_edit.is_some());
        self.boot_menu = Some((crate::bootmenu::BootMenu::new(now, edit), now));
    }

    /// The guest rebooted.
    fn new_boot(&mut self) {
        self.boots += 1;
        if let Some(serial) = &self.serial {
            serial.new_boot();
        }
        self.arm_boot_menu();
    }

    /// Types the kernel line edit of the VM's ISO ([`crate::bootmenu::edit_keys`])
    /// on the menu showing `menu`. `false`: its editor did not open.
    fn edit_kernel_line(&mut self, menu: Option<u64>) -> bool {
        let Some(edit) = self
            .request
            .config
            .live_iso
            .as_ref()
            .and_then(|l| l.kernel_edit.clone())
        else {
            return true;
        };
        let shot = self.request.run_dir.join("menu.png");
        // The keys and the check share the one machine.
        let machine = std::cell::RefCell::new(&mut self.machine);
        crate::bootmenu::type_edit(
            &edit,
            menu,
            &mut |k| {
                let _ = machine.borrow_mut().send_key(k);
            },
            &mut || {
                machine.borrow_mut().screendump(&shot).ok()?;
                std::fs::read(&shot)
                    .ok()
                    .map(|png| crate::bootmenu::fingerprint(&png))
            },
        )
    }

    fn set(&mut self, state: VmState, reason: Option<String>) {
        if state == self.state && reason.is_none() {
            return;
        }
        self.state = state;
        (self.sink)(Update {
            state,
            reason,
            pid: self.machine.pid(),
            last: false,
        });
    }

    /// Presses Space while the firmware may be waiting for it
    /// ([`crate::bootkeys`]). A failed press is not an error: the user can
    /// still press a key in the console.
    fn press_boot_key(&mut self) {
        let Some(keys) = self.boot_keys.as_mut() else {
            return;
        };
        let serial = std::fs::read(self.request.vm_dir.join("serial.log")).unwrap_or_default();
        match keys.tick(Instant::now(), &String::from_utf8_lossy(&serial)) {
            Some(true) => {
                let _ = self.machine.send_key("spc");
            }
            Some(false) => {}
            None => self.boot_keys = None,
        }
    }

    /// Presses Enter once a live ISO's boot menu stands still
    /// ([`crate::bootmenu`]). Failed screenshots or presses are not errors:
    /// the handling simply ends after its window.
    fn handle_boot_menu(&mut self) {
        use crate::bootmenu::{MenuAction, SHOT_EVERY, fingerprint};
        let Some((menu, due)) = self.boot_menu.as_mut() else {
            return;
        };
        let now = Instant::now();
        if now < *due || menu.done() {
            return;
        }
        *due = now + SHOT_EVERY;
        let shot = self.request.run_dir.join("menu.png");
        let fp = self
            .machine
            .screendump(&shot)
            .ok()
            .and_then(|()| std::fs::read(&shot).ok())
            .map(|png| fingerprint(&png));
        match menu.next(now, fp) {
            MenuAction::PressEnter => {
                let _ = self.machine.send_key("ret");
            }
            MenuAction::StopCountdown => {
                let _ = self.machine.send_key(crate::bootmenu::COUNTDOWN_STOP_KEY);
            }
            MenuAction::EditKernelLine => {
                let before = menu.screen_before_edit();
                if !self.edit_kernel_line(before)
                    && let Some((menu, _)) = self.boot_menu.as_mut()
                {
                    menu.editor_did_not_open();
                }
            }
            MenuAction::Wait | MenuAction::Done => {}
        }
    }

    /// The state the backend reports right now (`running` or `paused`).
    fn observed_state(&mut self) -> VmState {
        match self.machine.status().as_deref() {
            Ok("paused") => VmState::Paused,
            _ => VmState::Running,
        }
    }

    fn supervise(&mut self, commands: &Receiver<Command>) -> End {
        loop {
            let started = Instant::now();
            let mut after_input = false;
            loop {
                let next = if after_input && started.elapsed() < INPUTS_IN_A_ROW {
                    commands.recv_timeout(NEXT_INPUT)
                } else if after_input {
                    break;
                } else {
                    commands.try_recv().map_err(|e| match e {
                        TryRecvError::Empty => RecvTimeoutError::Timeout,
                        TryRecvError::Disconnected => RecvTimeoutError::Disconnected,
                    })
                };
                match next {
                    Ok(cmd) => {
                        after_input = matches!(cmd, Command::Input { .. });
                        if let Some(end) = self.command(cmd) {
                            return end;
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => break,
                    // The owner is gone (controller shut down): never leave
                    // a machine without a supervisor.
                    Err(RecvTimeoutError::Disconnected) => {
                        let _ = self.machine.kill();
                        return End::stopped("the controller stopped");
                    }
                }
            }
            self.press_boot_key();
            self.handle_boot_menu();
            if let Some(event) = self.machine.next_event(POLL) {
                self.event(event);
            }
            if let Some(exit) = self.machine.exited() {
                // What it said last tells why it ended, and may still be
                // behind other events.
                while let Some(event) = self.machine.next_event(Duration::ZERO) {
                    self.event(event);
                }
                match self.exited(&exit) {
                    Some(end) => return end,
                    None => continue,
                }
            }
            if let Some(end) = self.deadlines() {
                return end;
            }
        }
    }

    fn command(&mut self, cmd: Command) -> Option<End> {
        if let Some(op) = cmd.op()
            && let Err(why) = self.state.begin(op)
        {
            cmd.refuse(why);
            return None;
        }
        match cmd {
            Command::SendKey { qcode, reply } => {
                let _ = reply.send(self.machine.send_key(&qcode).map(|()| self.state));
                None
            }
            Command::Input { events, reply } => {
                let _ = reply.send(self.input(&events).map(|()| self.state));
                None
            }
            Command::Screendump { path, reply } => {
                let _ = reply.send(self.machine.screendump(&path).map(|()| self.state));
                None
            }
            Command::BootMenuDone(reply) => {
                let _ = reply.send(self.boot_menu.as_ref().is_none_or(|(m, _)| m.done()));
                None
            }
            Command::SerialLine(reply) => {
                let _ = reply.send(self.serial.clone());
                None
            }
            Command::Boots(reply) => {
                let _ = reply.send(self.boots);
                None
            }
            Command::Pause(reply) => {
                let result = self.machine.pause().map(|()| {
                    self.set(VmState::Paused, None);
                    VmState::Paused
                });
                let _ = reply.send(result);
                None
            }
            Command::Resume(reply) => {
                let result = self.machine.resume().map(|()| {
                    self.set(VmState::Running, None);
                    VmState::Running
                });
                let _ = reply.send(result);
                None
            }
            Command::Shutdown {
                timeout,
                force_after,
                reply,
            } => {
                let result = self.machine.powerdown().map(|()| {
                    self.shutdown = Some(PendingShutdown {
                        deadline: Instant::now() + timeout,
                        timeout,
                        force_after,
                    });
                    self.set(
                        VmState::ShuttingDown,
                        Some("ACPI power button pressed".into()),
                    );
                    VmState::ShuttingDown
                });
                let _ = reply.send(result);
                None
            }
            Command::ForceStop(reply) => {
                let killed = self.machine.kill();
                Self::ended(reply, killed, "force-stopped")
            }
            Command::CutPower(reply) => {
                let killed = self.machine.cut_power();
                Self::ended(reply, killed, "its power was cut")
            }
        }
    }

    fn input(&mut self, events: &[InputEvent]) -> Result<(), String> {
        let pauses: Duration = events
            .iter()
            .map(|e| match e {
                InputEvent::Pause(time) => *time,
                _ => Duration::ZERO,
            })
            .sum();
        if pauses > MAX_INPUT_TIME {
            return Err("the input takes too long for one command".into());
        }
        let mut pressed = Vec::new();
        let result = self.play(events, &mut pressed);
        for event in pressed.into_iter().rev() {
            // A machine that is gone holds nothing down.
            let _ = self.machine.input(&[event]);
        }
        result
    }

    /// Hands over the events up to each pause and waits. `pressed` gets what
    /// lets go again everything that is down when this returns.
    fn play(&mut self, events: &[InputEvent], pressed: &mut Vec<InputEvent>) -> Result<(), String> {
        for part in events.split_inclusive(|e| matches!(e, InputEvent::Pause(_))) {
            let (part, pause) = match part {
                [part @ .., InputEvent::Pause(time)] => (part, *time),
                part => (part, Duration::ZERO),
            };
            if !part.is_empty() {
                self.machine.input(part)?;
            }
            for event in part {
                let (up, down) = match event {
                    InputEvent::Key { qcode, down } => (
                        InputEvent::Key {
                            qcode: qcode.clone(),
                            down: false,
                        },
                        *down,
                    ),
                    InputEvent::Button { button, down } => (
                        InputEvent::Button {
                            button,
                            down: false,
                        },
                        *down,
                    ),
                    InputEvent::Pointer { .. } | InputEvent::Pause(_) => continue,
                };
                pressed.retain(|p| *p != up);
                if down {
                    pressed.push(up);
                }
            }
            std::thread::sleep(pause);
        }
        Ok(())
    }

    fn ended(reply: Reply, killed: Result<String, String>, why: &str) -> Option<End> {
        match killed {
            Ok(_) => Some(End {
                reply: Some(reply),
                ..End::stopped(why)
            }),
            Err(e) => {
                let _ = reply.send(Err(format!("cannot stop the VM: {e}")));
                None
            }
        }
    }

    fn event(&mut self, event: MachineEvent) {
        match event {
            MachineEvent::Stopped => {
                if self.state != VmState::Running || self.powered_off.is_some() || self.rebooting {
                    return;
                }
                // Not requested through A-VM: say why the guest stopped.
                let status = self.machine.status().unwrap_or_else(|e| e);
                if status != "shutdown" {
                    self.set(VmState::Paused, Some(format!("guest stopped: {status}")));
                }
            }
            MachineEvent::Resumed => {
                if self.state == VmState::Paused {
                    self.set(VmState::Running, None);
                }
            }
            MachineEvent::Shutdown {
                guest,
                reboot,
                reason,
            } => {
                if reboot {
                    // Either the process ends and is launched again, or the
                    // backend resets in place (a reset event follows).
                    self.rebooting = self.backend.reboot_relaunches();
                    return;
                }
                let why = if guest {
                    "the guest powered off".to_owned()
                } else {
                    format!("powered off ({reason})")
                };
                self.powered_off = Some(why.clone());
                if self.state != VmState::ShuttingDown {
                    self.set(VmState::ShuttingDown, Some(why));
                }
            }
            MachineEvent::ControlLost(why) => {
                if self.control_lost_at.is_none() {
                    self.control_lost_at = Some(Instant::now());
                    if self.powered_off.is_none() && !self.rebooting {
                        eprintln!(
                            "avm-vm: VM {}: control connection lost: {why}",
                            self.request.vm_id
                        );
                    }
                }
            }
            MachineEvent::Reset => self.new_boot(),
            MachineEvent::Other(_) => {}
        }
    }

    /// The process ended. Returns how the run ends, or `None` after a
    /// relaunch for a guest reboot.
    fn exited(&mut self, exit: &str) -> Option<End> {
        if self.rebooting {
            return self.relaunch(exit);
        }
        if let Some(why) = self.powered_off.take() {
            return Some(End::stopped(why));
        }
        let tail = self.machine.log_tail();
        let mut reason = format!("QEMU ended unexpectedly ({exit})");
        if !tail.is_empty() {
            reason.push_str(": ");
            reason.push_str(&tail);
        }
        Some(End::crashed(reason))
    }

    fn relaunch(&mut self, exit: &str) -> Option<End> {
        // A guest reboot is not the first boot: no key presses.
        self.boot_keys = None;
        let now = Instant::now();
        self.relaunches
            .retain(|t| now.duration_since(*t) < Duration::from_secs(60));
        if self.relaunches.len() >= MAX_QUICK_RELAUNCHES {
            return Some(End::crashed(format!(
                "the guest rebooted {MAX_QUICK_RELAUNCHES} times within a minute \
                 (last exit: {exit})"
            )));
        }
        self.relaunches.push(now);
        // A live ISO's readiness reads the log of the current boot only.
        self.request.append_serial = self.request.config.live_iso.is_none();
        match self.backend.launch(&self.request) {
            Ok(machine) => {
                self.machine = machine;
                self.rebooting = false;
                self.new_boot();
                self.control_lost_at = None;
                self.shutdown = None;
                let state = self.observed_state();
                self.set(state, Some("the guest rebooted".into()));
                None
            }
            Err(e) => Some(End::crashed(format!(
                "the guest rebooted, but starting it again failed: {e}"
            ))),
        }
    }

    fn deadlines(&mut self) -> Option<End> {
        if let Some(lost) = self.control_lost_at
            && lost.elapsed() >= EXIT_AFTER_CONTROL_LOST
        {
            let _ = self.machine.kill();
            return Some(End::crashed(format!(
                "lost control of the VM and QEMU did not end within \
                 {EXIT_AFTER_CONTROL_LOST:?}; killed it"
            )));
        }
        let pending = self.shutdown.as_ref()?;
        if Instant::now() < pending.deadline || self.powered_off.is_some() {
            return None;
        }
        let timeout = pending.timeout;
        if pending.force_after {
            let _ = self.machine.kill();
            return Some(End::stopped(format!(
                "the guest did not power off within {}s; forced off",
                timeout.as_secs()
            )));
        }
        self.shutdown = None;
        let state = self.observed_state();
        self.set(
            state,
            Some(format!(
                "the guest did not power off within {}s",
                timeout.as_secs()
            )),
        );
        None
    }
}

#[cfg(test)]
mod tests;
