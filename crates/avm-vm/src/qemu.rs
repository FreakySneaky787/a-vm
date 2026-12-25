// SPDX-License-Identifier: Apache-2.0

//! [`Backend`] on QEMU. Command lines come from `avm_qemu::launch_spec_for`
//! and `build_args`; this module only allocates the per-run resources
//! (sockets, logs, firmware variables, swtpm) and maps QMP onto
//! [`Machine`].

use std::ffi::OsString;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use avm_domain::{Firmware, HostInfo, HostOs, HostSupport};
use avm_qemu::qmp::{COMMAND_TIMEOUT, LocalStream};
use avm_qemu::{
    QemuProcess, QemuRuntime, QmpClient, QmpError, RuntimeCache, SwtpmProcess, UefiLaunch,
    VmResources, connect_local, detect_accelerator, find_in_path, firmware_for, guest_reboot_exits,
    launch::TestNic, launch_spec_for,
};
use serde_json::{Value, json};

use crate::machine::{Backend, InputEvent, LaunchRequest, LogFile, Machine, MachineEvent};

/// How long QEMU may take to offer QMP after it was started.
const QMP_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a QEMU whose QMP connection failed gets to exit.
const EXIT_GRACE: Duration = Duration::from_secs(3);
/// How long QEMU may take to answer `quit` when a VM is turned off by force.
/// One that does not answer hangs, and its process is ended at once.
const QUIT_REPLY_TIMEOUT: Duration = Duration::from_secs(5);
/// How long it may then take to finish its disk writes and exit. Together
/// with the answer this stays below the 30 s clients wait for a command.
const QUIT_TIMEOUT: Duration = Duration::from_secs(20);
/// Longest socket path A-VM creates; AF_UNIX allows 107 bytes on Linux and
/// 108 on Windows.
const MAX_SOCKET_PATH: usize = 100;
/// Size at which the QMP event log of one run stops growing.
const MAX_EVENT_LOG: u64 = 4 << 20;

const QEMU_LOG: &str = "qemu.log";
const SERIAL_LOG: &str = "serial.log";
const EVENT_LOG: &str = "qmp-events.log";
const SWTPM_LOG: &str = "swtpm.log";

/// Launches QEMU machines with the runtime from a shared [`RuntimeCache`].
pub struct QemuBackend {
    runtime: Arc<RuntimeCache>,
    /// `PATH`, for `swtpm`.
    path_var: Option<OsString>,
    /// Host support as probed with the runtime in the given directory. A
    /// different runtime (selected with the runtime manager) probes again.
    host: Mutex<Option<(PathBuf, HostSupport)>>,
}

impl QemuBackend {
    pub fn new(runtime: Arc<RuntimeCache>, path_var: Option<OsString>) -> Self {
        QemuBackend {
            runtime,
            path_var,
            host: Mutex::new(None),
        }
    }

    fn swtpm(&self) -> Option<PathBuf> {
        find_in_path("swtpm", self.path_var.clone())
    }

    fn accelerator(&self) -> Result<avm_domain::Accelerator, String> {
        Ok(self.host()?.accelerator)
    }
}

impl Backend for QemuBackend {
    fn host(&self) -> Result<HostSupport, String> {
        let runtime = self.runtime.get()?;
        let mut cached = self.host.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((dir, host)) = cached.as_ref()
            && *dir == runtime.dir
        {
            return Ok(*host);
        }
        let os = HostInfo::detect().map_err(|e| e.to_string())?.os;
        // On Windows this starts a short probe VM (about 2 s), once.
        let report = detect_accelerator(os, &runtime).map_err(|e| e.to_string())?;
        let mut host = HostSupport::from_platform(
            os,
            report.selected,
            os == HostOs::Linux && self.swtpm().is_some(),
        );
        host.logical_cpus = std::thread::available_parallelism()
            .ok()
            .and_then(|n| u32::try_from(n.get()).ok());
        *cached = Some((runtime.dir.clone(), host));
        Ok(host)
    }

    fn launch(&self, request: &LaunchRequest) -> Result<Box<dyn Machine>, String> {
        let runtime = self.runtime.get()?;
        let host = self.host()?;
        let qmp_socket = request.run_dir.join("qmp.sock");
        check_socket_path(&qmp_socket)?;
        create_dir(&request.vm_dir)?;
        create_dir(&request.run_dir)?;
        // A socket left by a killed run would make QEMU fail to bind.
        remove_stale(&qmp_socket)?;

        let mut resources = VmResources::new(request.vm_dir.join(SERIAL_LOG));
        resources.qmp_socket = Some(qmp_socket.clone());
        resources.ssh_forward_port = request.ssh_forward_port;
        resources.restrict_network = request.restrict_network;
        resources.setup_volume = request
            .setup_volume
            .as_ref()
            .map(|v| (v.dir.clone(), v.label.clone()));
        if let Some(qga) = &request.qga_socket {
            check_socket_path(qga)?;
            remove_stale(qga)?;
            resources.qga_socket = Some(qga.clone());
        }
        if let Some(port) = request.test_port {
            let socket = crate::switch::socket(&request.run_dir);
            check_socket_path(&socket)?;
            remove_stale(&socket)?;
            resources.test_nic = Some(TestNic {
                socket,
                mac: avm_domain::testnet::mac(port),
            });
        }
        resources.append_serial = request.append_serial;
        if request.shell_serial {
            let shell = shell_socket(&request.run_dir);
            check_socket_path(&shell)?;
            remove_stale(&shell)?;
            resources.shell_socket = Some(shell);
        }
        if request.config.display == avm_domain::Display::Vga {
            let vnc = vnc_socket(&request.run_dir);
            check_socket_path(&vnc)?;
            remove_stale(&vnc)?;
            resources.vnc_socket = Some(vnc);
        }
        let mut tpm = None;
        match request.config.firmware {
            Firmware::Bios => {}
            Firmware::Uefi => {
                resources.uefi = Some(uefi(&runtime, &request.vm_dir, false)?);
            }
            Firmware::UefiSecureBootTpm => {
                resources.uefi = Some(uefi(&runtime, &request.vm_dir, true)?);
                let swtpm = self
                    .swtpm()
                    .ok_or("swtpm is not installed; it is needed for the TPM 2.0 of this VM")?;
                let socket = request.run_dir.join("swtpm.sock");
                check_socket_path(&socket)?;
                remove_stale(&socket)?;
                let process = SwtpmProcess::spawn(
                    &swtpm,
                    &request.vm_dir.join("tpm"),
                    &socket,
                    &request.vm_dir.join(SWTPM_LOG),
                )?;
                resources.tpm_socket = Some(socket);
                tpm = Some(process);
            }
        }

        let spec = launch_spec_for(&request.config, &host, resources)?;
        let log = request.vm_dir.join(QEMU_LOG);
        let events = EventLog::create(&request.vm_dir.join(EVENT_LOG));
        let mut process = QemuProcess::spawn(&runtime, &spec, &log)?;
        let qmp = match connect_local(&qmp_socket, QMP_CONNECT_TIMEOUT) {
            Ok(qmp) => qmp,
            Err(e) => {
                // QEMU that refuses its configuration closes QMP while it
                // exits; give it a moment so the reason names the exit.
                let deadline = std::time::Instant::now() + EXIT_GRACE;
                let exit = loop {
                    match process.try_wait() {
                        Ok(Some(status)) => break Some(status),
                        Ok(None) if std::time::Instant::now() < deadline => {
                            std::thread::sleep(Duration::from_millis(50));
                        }
                        _ => break None,
                    }
                };
                let _ = process.kill();
                let mut why = match exit {
                    Some(status) => format!("QEMU exited at startup ({status})"),
                    None => format!("cannot connect to QMP: {e}"),
                };
                let tail = log_tail(&log);
                if !tail.is_empty() {
                    why.push_str(": ");
                    why.push_str(&tail);
                }
                return Err(why);
            }
        };
        Ok(Box::new(QemuMachine {
            process,
            qmp: Some(qmp),
            _tpm: tpm,
            log,
            events,
        }))
    }

    fn reboot_relaunches(&self) -> bool {
        self.accelerator().is_ok_and(guest_reboot_exits)
    }

    fn log_files(&self, vm_dir: &Path) -> Vec<LogFile> {
        log_files(vm_dir)
    }

    fn serial_connector(&self, request: &LaunchRequest) -> Option<crate::serialline::Connector> {
        if !request.shell_serial {
            return None;
        }
        let path = shell_socket(&request.run_dir);
        Some(Box::new(move || {
            let stream = avm_qemu::ipc::connect(&path).map_err(std::io::Error::other)?;
            let writer = stream.try_clone()?;
            Ok((
                Box::new(stream) as Box<dyn std::io::Read + Send>,
                Box::new(writer) as Box<dyn std::io::Write + Send>,
            ))
        }))
    }
}

/// The second serial port's socket of a VM run (ISO templates with a
/// serial console login).
pub fn shell_socket(run_dir: &Path) -> PathBuf {
    run_dir.join("sh.sock")
}

/// The log files of a VM directory (see [`Backend::log_files`]).
fn log_files(vm_dir: &Path) -> Vec<LogFile> {
    let mut files = vec![
        LogFile {
            name: "qemu",
            description: "QEMU's own output: errors and warnings",
            path: vm_dir.join(QEMU_LOG),
        },
        LogFile {
            name: "serial",
            description: "the guest's first serial port",
            path: vm_dir.join(SERIAL_LOG),
        },
        LogFile {
            name: "events",
            description: "QMP events, one JSON object per line",
            path: vm_dir.join(EVENT_LOG),
        },
    ];
    let console = vm_dir.join(crate::serialline::CONSOLE_LOG);
    if console.exists() {
        files.push(LogFile {
            name: "console",
            description: "the second serial port: an ISO's serial console login",
            path: console,
        });
    }
    let swtpm = vm_dir.join(SWTPM_LOG);
    if swtpm.exists() {
        files.push(LogFile {
            name: "swtpm",
            description: "the TPM emulator",
            path: swtpm,
        });
    }
    files
}

/// Creates `dir` (and parents); on Unix the directory gets mode 0700.
fn create_dir(dir: &Path) -> Result<(), String> {
    let create = || -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    };
    create().map_err(|e| format!("cannot create {}: {e}", dir.display()))
}

/// The VNC socket of a VM run (ADR-0013), served by QEMU for VMs with a
/// display. The console bridge connects to it.
pub fn vnc_socket(run_dir: &Path) -> PathBuf {
    run_dir.join("vnc.sock")
}

fn check_socket_path(path: &Path) -> Result<(), String> {
    let len = path.as_os_str().len();
    if len > MAX_SOCKET_PATH {
        return Err(format!(
            "socket path {} is {len} bytes long, more than the {MAX_SOCKET_PATH} A-VM allows \
             for AF_UNIX; use a shorter runtime directory (AVM_RUNTIME_DIR)",
            path.display()
        ));
    }
    Ok(())
}

fn remove_stale(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("cannot remove stale {}: {e}", path.display()))
        }
        _ => Ok(()),
    }
}

/// UEFI firmware for a VM, with its variable store in `vm_dir`. The store is
/// the VM's NVRAM: created from the firmware's template at the first start
/// and kept from then on.
fn uefi(runtime: &QemuRuntime, vm_dir: &Path, secure_boot: bool) -> Result<UefiLaunch, String> {
    let firmware = firmware_for(runtime, secure_boot)?;
    let vars = vm_dir.join(format!("uefi-vars.{}", firmware.vars_format));
    if !vars.exists() {
        std::fs::copy(&firmware.vars_template, &vars)
            .map_err(|e| format!("cannot create the UEFI variable store: {e}"))?;
        make_writable(&vars)?;
    }
    Ok(UefiLaunch {
        code: firmware.code.clone(),
        code_format: firmware.code_format.clone(),
        vars,
        vars_format: firmware.vars_format.clone(),
        secure_boot: firmware.requires_smm(),
    })
}

fn make_writable(path: &Path) -> Result<(), String> {
    let mut perms = std::fs::metadata(path)
        .map_err(|e| e.to_string())?
        .permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        perms.set_mode(0o600);
    }
    // Only the read-only attribute exists on Windows; the Unix
    // world-writable concern behind this lint does not apply.
    #[cfg(not(unix))]
    #[allow(clippy::permissions_set_readonly_false)]
    perms.set_readonly(false);
    std::fs::set_permissions(path, perms).map_err(|e| e.to_string())
}

/// The last lines of a log, joined, at most about 1000 characters.
fn log_tail(path: &Path) -> String {
    let text = std::fs::read(path).unwrap_or_default();
    let text = String::from_utf8_lossy(&text);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let mut tail = lines[lines.len().saturating_sub(5)..].join(" | ");
    if tail.len() > 1000 {
        let mut cut = tail.len() - 1000;
        while !tail.is_char_boundary(cut) {
            cut += 1;
        }
        tail = format!("…{}", &tail[cut..]);
    }
    tail
}

/// The QMP events of one run, one JSON object per line with the host time
/// it arrived. Diagnostics only: a log that cannot be written is given up
/// without failing the run.
struct EventLog {
    file: Option<File>,
    written: u64,
}

impl EventLog {
    fn create(path: &Path) -> Self {
        let file = File::create(path)
            .inspect_err(|e| eprintln!("avm-vm: cannot create {}: {e}", path.display()))
            .ok();
        EventLog { file, written: 0 }
    }

    fn record(&mut self, event: &avm_qemu::QmpEvent) {
        let Some(file) = self.file.as_mut() else {
            return;
        };
        let at_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let mut line = serde_json::json!({"at_ms": at_ms, "event": event.name, "data": event.data})
            .to_string();
        line.push('\n');
        if self.written + line.len() as u64 > MAX_EVENT_LOG {
            let note = serde_json::json!({
                "note": format!(
                    "the log reached {} MiB; later events are not recorded",
                    MAX_EVENT_LOG >> 20
                )
            });
            let _ = writeln!(file, "{note}");
            self.file = None;
            return;
        }
        match file.write_all(line.as_bytes()) {
            Ok(()) => self.written += line.len() as u64,
            Err(_) => self.file = None,
        }
    }
}

/// One QEMU process with its QMP connection (and swtpm, if any).
struct QemuMachine {
    process: QemuProcess,
    /// `None` once the connection broke.
    qmp: Option<QmpClient<LocalStream>>,
    /// Dropped after QEMU (field order), so the TPM outlives its user.
    _tpm: Option<SwtpmProcess>,
    log: PathBuf,
    events: EventLog,
}

impl QemuMachine {
    fn qmp(&mut self) -> Result<&mut QmpClient<LocalStream>, String> {
        self.qmp
            .as_mut()
            .ok_or_else(|| "the QMP connection is closed".to_owned())
    }

    fn execute(&mut self, command: &str) -> Result<(), String> {
        let qmp = self.qmp()?;
        qmp.execute(command, None, COMMAND_TIMEOUT)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

/// `event` as QMP's `input-send-event` takes it. A pause is no event.
fn qapi_events(event: &InputEvent) -> Vec<Value> {
    let abs =
        |axis: &str, value: u16| json!({ "type": "abs", "data": { "axis": axis, "value": value } });
    match event {
        InputEvent::Key { qcode, down } => vec![json!({
            "type": "key",
            "data": { "down": down, "key": { "type": "qcode", "data": qcode } }
        })],
        InputEvent::Button { button, down } => {
            vec![json!({ "type": "btn", "data": { "down": down, "button": button } })]
        }
        InputEvent::Pointer { x, y } => vec![abs("x", *x), abs("y", *y)],
        InputEvent::Pause(_) => Vec::new(),
    }
}

fn map_event(event: avm_qemu::QmpEvent) -> MachineEvent {
    match event.name.as_str() {
        "STOP" => MachineEvent::Stopped,
        "RESUME" => MachineEvent::Resumed,
        "RESET" => MachineEvent::Reset,
        "SHUTDOWN" => {
            let reason = event.data["reason"]
                .as_str()
                .unwrap_or("unknown")
                .to_owned();
            MachineEvent::Shutdown {
                guest: event.data["guest"].as_bool().unwrap_or(false),
                // With `-action reboot=shutdown` a guest reboot arrives as a
                // shutdown with the reset reason.
                reboot: reason.ends_with("-reset"),
                reason,
            }
        }
        other => MachineEvent::Other(other.to_owned()),
    }
}

impl Machine for QemuMachine {
    fn pid(&self) -> Option<u32> {
        self.process.id()
    }

    fn next_event(&mut self, timeout: Duration) -> Option<MachineEvent> {
        let Some(qmp) = self.qmp.as_mut() else {
            std::thread::sleep(timeout);
            return None;
        };
        match qmp.next_event(timeout) {
            Ok(event) => event.map(|event| {
                self.events.record(&event);
                map_event(event)
            }),
            Err(e) => {
                self.qmp = None;
                Some(MachineEvent::ControlLost(match e {
                    QmpError::Closed => "QMP closed".into(),
                    other => other.to_string(),
                }))
            }
        }
    }

    fn status(&mut self) -> Result<String, String> {
        self.qmp()?.query_status().map_err(|e| e.to_string())
    }

    fn pause(&mut self) -> Result<(), String> {
        self.execute("stop")
    }

    fn resume(&mut self) -> Result<(), String> {
        self.execute("cont")
    }

    fn powerdown(&mut self) -> Result<(), String> {
        self.execute("system_powerdown")
    }

    fn send_key(&mut self, qcode: &str) -> Result<(), String> {
        self.qmp()?.send_key(qcode).map_err(|e| e.to_string())
    }

    fn input(&mut self, events: &[InputEvent]) -> Result<(), String> {
        let events = events.iter().flat_map(qapi_events).collect();
        self.qmp()?
            .input_send_event(events)
            .map_err(|e| e.to_string())
    }

    fn screendump(&mut self, path: &Path) -> Result<(), String> {
        self.qmp()?.screendump_png(path).map_err(|e| e.to_string())
    }

    fn exited(&mut self) -> Option<String> {
        match self.process.try_wait() {
            Ok(Some(status)) => Some(status.to_string()),
            Ok(None) => None,
            // Already reaped by kill().
            Err(_) => Some("ended".into()),
        }
    }

    fn kill(&mut self) -> Result<String, String> {
        // The guest gets no say, but QEMU does: ended from outside, it drops
        // disk writes the guest made and never flushed, and the qcow2 tables
        // of new clusters with them. Told to quit, it writes them.
        // A command error is the late answer to an earlier command; `quit`
        // itself cannot fail.
        if let Some(mut qmp) = self.qmp.take()
            && matches!(
                qmp.execute("quit", None, QUIT_REPLY_TIMEOUT),
                Ok(_) | Err(QmpError::Command { .. })
            )
        {
            let deadline = std::time::Instant::now() + QUIT_TIMEOUT;
            while std::time::Instant::now() < deadline {
                match self.process.try_wait() {
                    Ok(Some(status)) => return Ok(status.to_string()),
                    Ok(None) => std::thread::sleep(Duration::from_millis(20)),
                    Err(_) => break,
                }
            }
            eprintln!(
                "avm-vm: QEMU did not finish its disk writes within {QUIT_TIMEOUT:?}; ending it"
            );
        }
        self.cut_power()
    }

    fn cut_power(&mut self) -> Result<String, String> {
        self.process.kill().map(|status| status.to_string())
    }

    fn log_tail(&self) -> String {
        log_tail(&self.log)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_events_become_qapi_events() {
        let key = InputEvent::Key {
            qcode: "shift".into(),
            down: true,
        };
        assert_eq!(
            qapi_events(&key),
            [json!({"type": "key", "data": {
                "down": true, "key": {"type": "qcode", "data": "shift"}}})]
        );
        assert!(!format!("{key:?}").contains("shift"));
        assert_eq!(
            qapi_events(&InputEvent::Button {
                button: "wheel-up",
                down: false
            }),
            [json!({"type": "btn", "data": {"down": false, "button": "wheel-up"}})]
        );
        assert_eq!(
            qapi_events(&InputEvent::Pointer { x: 0, y: 32767 }),
            [
                json!({"type": "abs", "data": {"axis": "x", "value": 0}}),
                json!({"type": "abs", "data": {"axis": "y", "value": 32767}}),
            ]
        );
    }

    fn event(name: &str, data: serde_json::Value) -> avm_qemu::QmpEvent {
        avm_qemu::QmpEvent {
            name: name.into(),
            data,
        }
    }

    #[test]
    fn maps_qmp_events() {
        assert_eq!(map_event(event("STOP", json!({}))), MachineEvent::Stopped);
        assert_eq!(map_event(event("RESUME", json!({}))), MachineEvent::Resumed);
        assert_eq!(
            map_event(event(
                "SHUTDOWN",
                json!({"guest": true, "reason": "guest-shutdown"})
            )),
            MachineEvent::Shutdown {
                guest: true,
                reboot: false,
                reason: "guest-shutdown".into()
            }
        );
        assert_eq!(
            map_event(event(
                "SHUTDOWN",
                json!({"guest": true, "reason": "guest-reset"})
            )),
            MachineEvent::Shutdown {
                guest: true,
                reboot: true,
                reason: "guest-reset".into()
            }
        );
        assert_eq!(
            map_event(event(
                "SHUTDOWN",
                json!({"guest": false, "reason": "host-qmp-quit"})
            )),
            MachineEvent::Shutdown {
                guest: false,
                reboot: false,
                reason: "host-qmp-quit".into()
            }
        );
        assert_eq!(
            map_event(event("RTC_CHANGE", json!({"offset": 1}))),
            MachineEvent::Other("RTC_CHANGE".into())
        );
    }

    #[test]
    fn log_tail_keeps_the_last_lines() {
        let dir = std::env::temp_dir().join(format!("avm-vm-tail-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("qemu.log");
        let text: String = (1..=8).map(|i| format!("line {i}\n\n")).collect();
        std::fs::write(&log, text).unwrap();
        assert_eq!(log_tail(&log), "line 4 | line 5 | line 6 | line 7 | line 8");
        std::fs::write(&log, "x".repeat(3000)).unwrap();
        assert!(log_tail(&log).chars().count() <= 1001);
        assert_eq!(log_tail(&dir.join("missing.log")), "");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn event_log_writes_json_lines_and_stops_at_its_limit() {
        let dir = std::env::temp_dir().join(format!("avm-vm-events-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(EVENT_LOG);
        let mut log = EventLog::create(&path);
        log.record(&event("STOP", json!({})));
        log.record(&event("SHUTDOWN", json!({"guest": true})));
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<serde_json::Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1]["event"], "SHUTDOWN");
        assert_eq!(lines[1]["data"]["guest"], true);
        assert!(lines[0]["at_ms"].as_u64().unwrap() > 0);

        log.written = MAX_EVENT_LOG - 10;
        log.record(&event("RESUME", json!({})));
        log.record(&event("STOP", json!({})));
        let text = std::fs::read_to_string(&path).unwrap();
        let last: serde_json::Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
        assert!(last["note"].as_str().unwrap().contains("not recorded"));
        assert_eq!(text.lines().count(), 3);

        let names: Vec<&str> = log_files(&dir).iter().map(|f| f.name).collect();
        assert_eq!(names, ["qemu", "serial", "events"]);
        std::fs::write(dir.join(SWTPM_LOG), "").unwrap();
        assert_eq!(log_files(&dir).len(), 4);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn refuses_long_socket_paths() {
        assert!(check_socket_path(Path::new("short.sock")).is_ok());
        let long = PathBuf::from("d".repeat(MAX_SOCKET_PATH + 1));
        assert!(
            check_socket_path(&long)
                .unwrap_err()
                .contains("AVM_RUNTIME_DIR")
        );
    }
}
