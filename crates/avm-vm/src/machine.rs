// SPDX-License-Identifier: Apache-2.0

//! The virtualization backend interface.

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use avm_domain::{HostSupport, VmConfig};

/// Everything a backend needs to launch one VM.
#[derive(Debug, Clone)]
pub struct LaunchRequest {
    pub vm_id: String,
    pub config: VmConfig,
    /// The VM's persistent directory: logs and firmware variables.
    pub vm_dir: PathBuf,
    /// A private directory for this run's control sockets. It must be short
    /// (AF_UNIX paths) and under the per-user runtime directory.
    pub run_dir: PathBuf,
    /// The guest channel of this run (ADR-0019): `127.0.0.1:<port>` is
    /// forwarded to the guest's port 22. Chosen by the controller.
    pub ssh_forward_port: Option<u16>,
    /// The QEMU Guest Agent socket of this run (Linux guests), inside
    /// `run_dir`.
    pub qga_socket: Option<PathBuf>,
    /// Keep the guest from reaching anything outside the VM over its NAT
    /// network (QEMU `restrict=on`). Template builds that must not need
    /// network access (ADR-0020).
    pub restrict_network: bool,
    /// The VM's port on the private network of a test with several VMs
    /// (ADR-0041): it gets a second card, whose frames are at
    /// [`crate::switch::socket`].
    pub test_port: Option<u8>,
    /// A folder the guest sees as a read-only removable USB volume: the
    /// answer file of a Windows template build.
    pub setup_volume: Option<SetupVolume>,
    /// Press Space while the firmware starts, until it boots a DVD (and a
    /// little longer) or something else: a Windows ISO's boot manager waits
    /// a few seconds for a key, and the console connects too late for the
    /// user to press it. Only at the first launch, not at a guest reboot.
    pub boot_keys: bool,
    /// Press Enter once the boot menu stands still (a live ISO template's
    /// VM, [`crate::bootmenu`]). Only at the first launch.
    pub boot_menu_enter: bool,
    /// A second serial port for a serial console login (ISO templates with
    /// a login); the supervisor holds it as a [`crate::serialline::SerialLine`].
    pub shell_serial: bool,
    /// Continue the first serial port's log instead of starting it afresh.
    /// The supervisor sets it when it launches the machine again for a guest
    /// reboot, so that the log is the same as after a reset in place.
    pub append_serial: bool,
}

/// A host folder shown to the guest as a removable USB volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupVolume {
    pub dir: PathBuf,
    /// The volume label the guest looks for.
    pub label: String,
}

/// Something the backend observed about a running machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MachineEvent {
    /// The guest stopped executing: a pause, or an error such as a guest
    /// panic or an I/O error.
    Stopped,
    /// The guest continues executing.
    Resumed,
    /// The machine is powering off, or rebooting when `reboot` is set.
    /// `guest` tells whether the guest asked for it.
    Shutdown {
        guest: bool,
        reboot: bool,
        reason: String,
    },
    /// The guest was reset in place (a reboot that keeps the process).
    Reset,
    /// The control connection broke; the process is probably exiting.
    ControlLost(String),
    /// Any other event, by name. Kept for diagnostics only.
    Other(String),
}

/// The largest position of the pointer on each axis; the smallest is 0.
pub const POINTER_MAX: u16 = 32767;

/// One event of a VM's mouse or keyboard, or a pause before the next one.
#[derive(Clone, PartialEq, Eq)]
pub enum InputEvent {
    /// A key, named as a QEMU `QKeyCode`.
    Key {
        qcode: String,
        down: bool,
    },
    /// A mouse button, or a notch of the wheel, named as a QEMU
    /// `InputButton` (`left`, `wheel-up`, …).
    Button {
        button: &'static str,
        down: bool,
    },
    /// Where the pointer goes; each axis runs from 0 to [`POINTER_MAX`].
    Pointer {
        x: u16,
        y: u16,
    },
    Pause(Duration),
}

/// Without the key: it may belong to a password.
impl fmt::Debug for InputEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InputEvent::Key { down, .. } => write!(f, "Key(…, {down})"),
            InputEvent::Button { button, down } => write!(f, "Button({button}, {down})"),
            InputEvent::Pointer { x, y } => write!(f, "Pointer({x}, {y})"),
            InputEvent::Pause(time) => write!(f, "Pause({time:?})"),
        }
    }
}

/// A log file the backend writes for each VM, in the VM's directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogFile {
    /// Short name clients select it by, e.g. `qemu`.
    pub name: &'static str,
    /// What it holds, in a few words.
    pub description: &'static str,
    pub path: PathBuf,
}

/// One running machine (a QEMU process). Dropping it ends the machine.
pub trait Machine: Send {
    /// OS process id, for diagnostics.
    fn pid(&self) -> Option<u32>;
    /// Waits at most `timeout` for the next event.
    fn next_event(&mut self, timeout: Duration) -> Option<MachineEvent>;
    /// The backend's run state name (QEMU: `running`, `paused`, …).
    fn status(&mut self) -> Result<String, String>;
    fn pause(&mut self) -> Result<(), String>;
    fn resume(&mut self) -> Result<(), String>;
    /// Presses the ACPI power button.
    fn powerdown(&mut self) -> Result<(), String>;
    /// Presses and releases one key, named as a QEMU `QKeyCode` (`spc`,
    /// `ret`, …). Template builds use it to answer "Press any key to boot
    /// from CD".
    fn send_key(&mut self, _qcode: &str) -> Result<(), String> {
        Err("this backend cannot send keys".into())
    }
    /// Hands events of the mouse and the keyboard to the guest, all at
    /// once. Never contains a pause: the supervisor makes those.
    fn input(&mut self, _events: &[InputEvent]) -> Result<(), String> {
        Err("this backend has no mouse and no keyboard".into())
    }
    /// Writes the current screen to `path` as PNG.
    fn screendump(&mut self, _path: &Path) -> Result<(), String> {
        Err("this backend cannot take screenshots".into())
    }
    /// How the process ended, if it has.
    fn exited(&mut self) -> Option<String>;
    /// Ends the process now and returns how it ended.
    fn kill(&mut self) -> Result<String, String>;
    /// Like [`Machine::kill`], and what the guest had not flushed to its
    /// disk may be lost, as when a computer loses its power.
    fn cut_power(&mut self) -> Result<String, String>;
    /// The last lines of the backend's own log, for error messages.
    fn log_tail(&self) -> String;
}

/// Launches machines.
pub trait Backend: Send + Sync {
    /// What the host supports, for [`VmConfig::check_host`]. May probe the
    /// host on first use.
    fn host(&self) -> Result<HostSupport, String>;
    /// Starts a machine. Returns once it is running and controllable.
    fn launch(&self, request: &LaunchRequest) -> Result<Box<dyn Machine>, String>;
    /// Whether a guest reboot ends the process, so the supervisor must
    /// launch the machine again (QEMU under WHPX, `guest_reboot_exits`).
    fn reboot_relaunches(&self) -> bool;
    /// The log files of the VM whose directory is `vm_dir`, most useful
    /// first. Each start begins them afresh; the serial log goes on over a
    /// guest reboot, except for a live ISO's VM.
    fn log_files(&self, vm_dir: &Path) -> Vec<LogFile>;
    /// How to connect to the second serial port of a launch with
    /// `shell_serial`; `None` without one.
    fn serial_connector(&self, _request: &LaunchRequest) -> Option<crate::serialline::Connector> {
        None
    }
}
