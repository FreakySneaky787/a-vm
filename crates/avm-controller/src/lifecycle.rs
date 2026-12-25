// SPDX-License-Identifier: Apache-2.0

//! VM lifecycle use cases (Phase 1 slice 5, ADR-0016): start, pause,
//! resume, ACPI shutdown and force-stop, state notifications and the
//! controller's side of the supervisors.
//!
//! Each running VM has one supervisor thread (`avm_vm::supervisor`) and an
//! entry in [`Live::runs`]. The supervisor reports every state change
//! through a sink that persists the state, records crashes in the audit log,
//! and notifies subscribers. Requests reach a supervisor through its command
//! channel; the controller never holds the store or the run table while it
//! waits for an answer, because the supervisor's sink needs both.

use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use avm_domain::{ClientKind, LifecycleOp, VmState};
use avm_storage::{AuditEvent, Store};
use avm_vm::LaunchRequest;
use avm_vm::supervisor::{self, Command, Sink, Update};

use crate::Caller;
use crate::diagnostics::MAX_LAST_ERROR;
use crate::guest::{GuestRun, free_loopback_port};
use crate::{Controller, ControllerError, Live, Result, ShutdownVm, VmDetail, VmEvent, vm_target};

/// How long a client request waits for the supervisor's answer.
pub(crate) const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
/// Longest accepted ACPI shutdown timeout (one hour).
pub const MAX_SHUTDOWN_TIMEOUT_SECS: u32 = 3600;
/// Longest reason kept in an audit event.
const MAX_REASON: usize = 500;

/// A VM with a supervisor.
pub(crate) struct RunEntry {
    pub(crate) commands: Sender<Command>,
    thread: Option<JoinHandle<()>>,
    pid: Option<u32>,
    /// The guest channel of this run.
    guest: Option<GuestRun>,
    /// The last readiness check of this run.
    readiness: Option<crate::ReadinessView>,
    /// Who looked at the screen and used it in this run.
    pub(crate) screen: crate::screen::ScreenLog,
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn truncate(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut cut = max;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}…", &text[..cut])
}

impl Live {
    pub(crate) fn store(&self) -> MutexGuard<'_, Store> {
        // A panic while holding the lock cannot leave the database
        // inconsistent: every multi-step change is one transaction.
        self.store.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(crate) fn runs(&self) -> MutexGuard<'_, std::collections::HashMap<String, RunEntry>> {
        self.runs.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(crate) fn pid(&self, id: &str) -> Option<u32> {
        self.runs().get(id).and_then(|r| r.pid)
    }

    pub(crate) fn guest_run(&self, id: &str) -> Option<GuestRun> {
        self.runs().get(id).and_then(|r| r.guest.clone())
    }

    /// The supervisor's command channel of a VM that runs.
    pub(crate) fn commands(&self, id: &str) -> Option<std::sync::mpsc::Sender<Command>> {
        self.runs().get(id).map(|r| r.commands.clone())
    }

    /// Records a readiness check for the VM's current run.
    pub(crate) fn set_readiness(&self, id: &str, readiness: crate::ReadinessView) {
        if let Some(run) = self.runs().get_mut(id) {
            run.readiness = Some(readiness);
        }
    }

    pub(crate) fn readiness(&self, id: &str) -> Option<crate::ReadinessView> {
        self.runs().get(id).and_then(|r| r.readiness.clone())
    }

    /// Persists a state change and returns the event to publish once the
    /// store lock is released.
    fn record(
        &self,
        store: &mut Store,
        id: &str,
        name: &str,
        state: VmState,
        reason: Option<String>,
    ) -> VmEvent {
        let previous = match store.vm(id) {
            Ok(Some(vm)) => vm.state,
            _ => state,
        };
        if let Err(e) = store.set_vm_state(id, state) {
            eprintln!("avm-controller: cannot persist state {state} of VM {id}: {e}");
        }
        VmEvent {
            id: id.to_owned(),
            name: name.to_owned(),
            state,
            previous,
            reason,
            at_ms: now_ms(),
        }
    }

    fn publish(&self, event: &VmEvent) {
        self.subscribers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|s| s.send(event.clone()).is_ok());
    }

    /// Applies one supervisor update (runs on the supervisor thread).
    fn apply(&self, id: &str, name: &str, run_dir: &std::path::Path, update: Update) {
        let event = {
            let mut store = self.store();
            let event = self.record(&mut store, id, name, update.state, update.reason.clone());
            if update.state == VmState::Crashed {
                if let Some(reason) = &update.reason {
                    let message = truncate(reason, MAX_LAST_ERROR);
                    if let Err(e) = store.set_vm_last_error(id, &message) {
                        eprintln!("avm-controller: cannot record the crash of VM {id}: {e}");
                    }
                }
                let audit = AuditEvent {
                    client: ClientKind::Avmd,
                    client_detail: None,
                    action: "vm.crashed".into(),
                    target: vm_target(id),
                    ok: true,
                    detail: update.reason.as_deref().map(|r| truncate(r, MAX_REASON)),
                };
                if let Err(e) = store.append_audit(&audit) {
                    eprintln!("avm-controller: cannot audit the crash of VM {id}: {e}");
                }
            }
            // Under the store lock, so a start that checks the run table
            // sees the VM either active in both or in neither.
            let mut runs = self.runs();
            if update.last {
                // Before the entry goes: a start may follow at once and
                // reuses this directory for its new sockets. Only sockets
                // live here; the VM's logs are in its data directory.
                let _ = std::fs::remove_dir_all(run_dir);
                runs.remove(id);
            } else if let Some(run) = runs.get_mut(id) {
                run.pid = update.pid;
            }
            event
        };
        self.publish(&event);
    }
}

impl Controller {
    /// Subscribes to VM state changes. The receiver gets every change from
    /// now on; dropping it ends the subscription.
    pub fn subscribe(&self) -> Receiver<VmEvent> {
        let (tx, rx) = channel();
        self.live
            .subscribers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(tx);
        rx
    }

    /// Number of VMs with a running supervisor. `avmd` does not exit while
    /// this is above zero.
    pub fn active_vms(&self) -> usize {
        self.live.runs().len()
    }

    /// Records the outcome of a lifecycle request; an error replaces `detail`.
    pub(crate) fn audit_result(
        &self,
        client: &Caller,
        action: &str,
        target: Option<String>,
        outcome: std::result::Result<(), &ControllerError>,
        detail: Option<String>,
    ) -> Result<()> {
        let (ok, detail) = match outcome {
            Ok(()) => (true, detail),
            Err(e) => (false, Some(truncate(&e.to_string(), MAX_REASON))),
        };
        self.store()
            .append_audit(&AuditEvent {
                client: client.kind,
                client_detail: client.agent.clone(),
                action: action.into(),
                target,
                ok,
                detail,
            })
            .map(|_| ())
            .map_err(|e| {
                ControllerError::Internal(format!(
                    "{action}: the audit event could not be written: {e}"
                ))
            })
    }

    /// Starts a VM and returns once it runs, or with the reason it could
    /// not start (QEMU's own message included).
    pub fn start_vm(&self, client: &Caller, reference: &str) -> Result<VmDetail> {
        self.start_vm_as(client, crate::Actor::Client, reference, None)
    }

    /// Where a VM's control sockets are while it runs.
    pub(crate) fn vm_run_dir(&self, vm_id: &str) -> std::path::PathBuf {
        self.run_root.join("vms").join(vm_id)
    }

    /// [`Controller::start_vm`] on behalf of `actor`. `test_port` puts the
    /// VM on a test's private network for this start (ADR-0041).
    pub(crate) fn start_vm_as(
        &self,
        client: &Caller,
        actor: crate::Actor<'_>,
        reference: &str,
        test_port: Option<u8>,
    ) -> Result<VmDetail> {
        // Probing the host can take a few seconds the first time; do it
        // before taking the store lock.
        let host = self.backend.host().map_err(ControllerError::Failed);
        let prepared = {
            let mut store = self.store();
            let vm = Self::find_vm(&store, reference);
            let target = vm.as_ref().ok().and_then(|vm| vm_target(&vm.id));
            let prepared = vm.and_then(|vm| {
                self.live.ensure_free(&store, &vm, actor)?;
                let host = host?;
                self.prepare_start(&mut store, vm, &host)
            });
            match prepared {
                Ok(p) => p,
                Err(e) => {
                    drop(store);
                    self.audit_result(client, "vm.start", target, Err(&e), None)?;
                    return Err(e);
                }
            }
        };
        let (mut request, commands, event) = prepared;
        request.test_port = test_port;
        self.live.publish(&event);

        let live = Arc::clone(&self.live);
        let (id, name, run_dir) = (
            request.vm_id.clone(),
            request.config.name.clone(),
            request.run_dir.clone(),
        );
        let sink: Sink = Arc::new(move |u| live.apply(&id, &name, &run_dir, u));
        let id = request.vm_id.clone();
        let (thread, launched) =
            supervisor::start(Arc::clone(&self.backend), request, sink, commands);
        if let Some(run) = self.live.runs().get_mut(&id) {
            run.thread = thread;
        }
        if let Err(why) = &launched {
            let message = truncate(&format!("start failed: {why}"), MAX_LAST_ERROR);
            if let Err(e) = self.store().set_vm_last_error(&id, &message) {
                eprintln!("avm-controller: cannot record the failed start of VM {id}: {e}");
            }
        }
        let result = launched.map_err(ControllerError::Failed);
        let detail = result
            .as_ref()
            .ok()
            .and_then(|()| self.live.pid(&id))
            .map(|pid| format!("QEMU pid {pid}"));
        self.audit_result(
            client,
            "vm.start",
            vm_target(&id),
            result.as_ref().map(|_| ()),
            detail,
        )?;
        result?;
        self.show_vm(&id)
    }

    /// Checks a start and marks the VM `starting` (under the store lock).
    fn prepare_start(
        &self,
        store: &mut Store,
        vm: avm_storage::VmRecord,
        host: &avm_domain::HostSupport,
    ) -> Result<(LaunchRequest, Receiver<Command>, VmEvent)> {
        if self.live.runs().contains_key(&vm.id) {
            return Err(ControllerError::InvalidState(format!(
                "VM {:?} is already active",
                vm.config.name
            )));
        }
        vm.state
            .begin(LifecycleOp::Start)
            .map_err(ControllerError::InvalidState)?;
        let mut checks = vm.config.validate();
        checks.merge(vm.config.check_host(host));
        // Files that went missing since they were attached: a referenced
        // ISO the user moved, or a disk deleted by hand. QEMU would fail on
        // them too, with a less clear message.
        let disk = vm
            .config
            .system_disk
            .as_ref()
            .map(|d| ("system_disk", &d.path));
        let cdroms = vm.config.cdroms.iter().map(|p| ("cdroms", p));
        for (field, path) in disk.into_iter().chain(cdroms) {
            if !path.is_file() {
                checks.errors.push(avm_domain::ConfigIssue {
                    field,
                    message: format!("the file is missing: {}", path.display()),
                });
            }
        }
        if !checks.is_ok() {
            return Err(ControllerError::Invalid {
                message: format!("VM {:?} cannot start", vm.config.name),
                issues: checks.errors,
            });
        }
        let vm_dir = self
            .layout
            .vm_dir(&vm.id)
            .map_err(|e| ControllerError::Internal(e.to_string()))?;
        let run_dir = self.vm_run_dir(&vm.id);
        let install = windows_install(&vm.config);
        // A login needs the kernel line edit, which the boot-menu handling
        // types, even when Enter alone would not be pressed.
        let config_boot_menu_enter = vm
            .config
            .live_iso
            .as_ref()
            .is_some_and(|l| l.boot_menu_enter || l.kernel_edit.is_some());
        let shell_serial = vm
            .config
            .live_iso
            .as_ref()
            .is_some_and(|l| l.login_user.is_some());
        let setup_volume = if install.bypass {
            let dir = vm_dir.join("win-setup");
            std::fs::create_dir_all(&dir).map_err(|e| {
                ControllerError::Internal(format!("cannot create {}: {e}", dir.display()))
            })?;
            avm_guest::windows::write_hardware_bypass(&dir).map_err(ControllerError::Internal)?;
            Some(avm_vm::SetupVolume {
                dir,
                label: avm_guest::windows::SETUP_VOLUME_LABEL.to_owned(),
            })
        } else {
            None
        };
        let guest = match &vm.config.guest {
            Some(g) => Some(GuestRun {
                ssh_port: free_loopback_port().map_err(|e| {
                    ControllerError::Failed(format!("no free loopback port for SSH: {e}"))
                })?,
                // Linux guests run the QEMU Guest Agent (ADR-0019), unless
                // their template was built without it (ADR-0020).
                qga_socket: g.uses_agent().then(|| run_dir.join("qga.sock")),
            }),
            None => None,
        };
        let event = self
            .live
            .record(store, &vm.id, &vm.config.name, VmState::Starting, None);
        let (tx, rx) = channel();
        self.live.runs().insert(
            vm.id.clone(),
            RunEntry {
                commands: tx,
                thread: None,
                pid: None,
                guest: guest.clone(),
                readiness: None,
                screen: crate::screen::ScreenLog::default(),
            },
        );
        Ok((
            LaunchRequest {
                vm_id: vm.id,
                config: vm.config,
                vm_dir,
                run_dir,
                ssh_forward_port: guest.as_ref().map(|g| g.ssh_port),
                qga_socket: guest.and_then(|g| g.qga_socket),
                restrict_network: false,
                test_port: None,
                setup_volume,
                boot_keys: install.boot_keys,
                boot_menu_enter: config_boot_menu_enter,
                shell_serial,
                append_serial: false,
            },
            rx,
            event,
        ))
    }

    /// Sends a lifecycle command to a running VM's supervisor and waits for
    /// the answer, holding no lock meanwhile.
    fn command(
        &self,
        client: &Caller,
        actor: crate::Actor<'_>,
        reference: &str,
        op: LifecycleOp,
        detail: Option<String>,
        make: impl FnOnce(supervisor::Reply) -> Command,
    ) -> Result<VmDetail> {
        let action = format!("vm.{}", op.as_str());
        let found = {
            let store = self.store();
            Self::find_vm(&store, reference).and_then(|vm| {
                self.live.ensure_free(&store, &vm, actor)?;
                let commands = self.live.runs().get(&vm.id).map(|r| r.commands.clone());
                Ok((vm, commands))
            })
        };
        let target = found.as_ref().ok().and_then(|(vm, _)| vm_target(&vm.id));
        let result = found.and_then(|(vm, commands)| {
            vm.state.begin(op).map_err(ControllerError::InvalidState)?;
            let commands = commands.ok_or_else(|| {
                ControllerError::InvalidState(format!("VM {:?} is not running", vm.config.name))
            })?;
            supervisor::request(&commands, make, COMMAND_TIMEOUT)
                .map_err(ControllerError::Failed)?;
            Ok(vm.id)
        });
        self.audit_result(client, &action, target, result.as_ref().map(|_| ()), detail)?;
        self.show_vm(&result?)
    }

    pub fn pause_vm(&self, client: &Caller, reference: &str) -> Result<VmDetail> {
        self.command(
            client,
            crate::Actor::Client,
            reference,
            LifecycleOp::Pause,
            None,
            Command::Pause,
        )
    }

    pub fn resume_vm(&self, client: &Caller, reference: &str) -> Result<VmDetail> {
        self.command(
            client,
            crate::Actor::Client,
            reference,
            LifecycleOp::Resume,
            None,
            Command::Resume,
        )
    }

    /// Presses the ACPI power button. Returns at once with the VM
    /// `shutting_down`; subscribers learn when it is `stopped`, or `running`
    /// again if the guest ignored the button.
    pub fn shutdown_vm(&self, client: &Caller, req: &ShutdownVm) -> Result<VmDetail> {
        self.shutdown_vm_as(client, crate::Actor::Client, req)
    }

    /// [`Controller::shutdown_vm`] on behalf of `actor`.
    pub(crate) fn shutdown_vm_as(
        &self,
        client: &Caller,
        actor: crate::Actor<'_>,
        req: &ShutdownVm,
    ) -> Result<VmDetail> {
        if !(1..=MAX_SHUTDOWN_TIMEOUT_SECS).contains(&req.timeout_secs) {
            return Err(ControllerError::invalid(format!(
                "timeout_secs must be between 1 and {MAX_SHUTDOWN_TIMEOUT_SECS}"
            )));
        }
        let timeout = Duration::from_secs(req.timeout_secs.into());
        let force_after = req.force_after_timeout;
        let detail = format!(
            "timeout {}s{}",
            req.timeout_secs,
            if force_after { ", then force" } else { "" }
        );
        self.command(
            client,
            actor,
            &req.vm,
            LifecycleOp::Shutdown,
            Some(detail),
            |reply| Command::Shutdown {
                timeout,
                force_after,
                reply,
            },
        )
    }

    /// Ends the VM's QEMU at once, like pulling the power plug.
    pub fn force_stop_vm(&self, client: &Caller, reference: &str) -> Result<VmDetail> {
        self.force_stop_vm_as(client, crate::Actor::Client, reference)
    }

    /// [`Controller::force_stop_vm`] on behalf of `actor`.
    pub(crate) fn force_stop_vm_as(
        &self,
        client: &Caller,
        actor: crate::Actor<'_>,
        reference: &str,
    ) -> Result<VmDetail> {
        self.command(
            client,
            actor,
            reference,
            LifecycleOp::ForceStop,
            None,
            Command::ForceStop,
        )
    }

    /// Takes a VM of a test its power (ADR-0042).
    pub(crate) fn cut_power_as(
        &self,
        client: &Caller,
        actor: crate::Actor<'_>,
        reference: &str,
    ) -> Result<VmDetail> {
        self.command(
            client,
            actor,
            reference,
            LifecycleOp::ForceStop,
            Some("power cut by a test".into()),
            Command::CutPower,
        )
    }

    /// Force-stops every running VM and waits for their supervisors.
    pub fn stop_all(&self) {
        let runs: Vec<(Sender<Command>, Option<JoinHandle<()>>)> = self
            .live
            .runs()
            .values_mut()
            .map(|r| (r.commands.clone(), r.thread.take()))
            .collect();
        for (commands, _) in &runs {
            let _ = supervisor::request(commands, Command::ForceStop, COMMAND_TIMEOUT);
        }
        for (_, thread) in runs {
            if let Some(thread) = thread {
                let _ = thread.join();
            }
        }
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        self.stop_template_builds();
        self.stop_all();
    }
}

/// What a start of a Windows VM with an ISO attached needs (an install
/// from the user's own ISO, as in VirtualBox).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct WindowsInstall {
    /// Press Space at the ISO's "Press any key to boot from CD" prompt
    /// (UEFI only: OVMF tells on the serial line which device it starts).
    pub boot_keys: bool,
    /// Windows 11 without TPM and Secure Boot: an answer file on a USB
    /// volume makes Setup skip its hardware checks (ADR-0010).
    pub bypass: bool,
}

pub(crate) fn windows_install(config: &avm_domain::VmConfig) -> WindowsInstall {
    use avm_domain::{Firmware, GuestOs};
    let windows = matches!(config.guest_os, GuestOs::Windows10 | GuestOs::Windows11);
    if !windows || config.cdroms.is_empty() {
        return WindowsInstall::default();
    }
    WindowsInstall {
        boot_keys: config.firmware != Firmware::Bios,
        bypass: config.guest_os == GuestOs::Windows11
            && config.firmware != Firmware::UefiSecureBootTpm,
    }
}

#[cfg(test)]
mod windows_install_tests {
    use super::*;
    use avm_domain::{Firmware, GuestOs, VmConfig};
    use std::path::PathBuf;

    fn config(os: GuestOs, firmware: Firmware, iso: bool) -> VmConfig {
        let mut c = VmConfig::with_defaults("w", os);
        c.firmware = firmware;
        if iso {
            c.cdroms.push(PathBuf::from("/iso/win.iso"));
        }
        c
    }

    #[test]
    fn only_a_windows_install_gets_keys_and_only_windows_11_without_tpm_the_bypass() {
        let w = windows_install(&config(GuestOs::Windows11, Firmware::Uefi, true));
        assert_eq!(
            w,
            WindowsInstall {
                boot_keys: true,
                bypass: true
            }
        );
        let w = windows_install(&config(
            GuestOs::Windows11,
            Firmware::UefiSecureBootTpm,
            true,
        ));
        assert_eq!(
            w,
            WindowsInstall {
                boot_keys: true,
                bypass: false
            }
        );
        let w = windows_install(&config(GuestOs::Windows10, Firmware::Uefi, true));
        assert_eq!(
            w,
            WindowsInstall {
                boot_keys: true,
                bypass: false
            }
        );
        // BIOS: the firmware tells nothing on the serial line.
        let w = windows_install(&config(GuestOs::Windows11, Firmware::Bios, true));
        assert_eq!(
            w,
            WindowsInstall {
                boot_keys: false,
                bypass: true
            }
        );
        // No ISO, or not Windows: nothing.
        assert_eq!(
            windows_install(&config(GuestOs::Windows11, Firmware::Uefi, false)),
            WindowsInstall::default()
        );
        assert_eq!(
            windows_install(&config(GuestOs::Linux, Firmware::Uefi, true)),
            WindowsInstall::default()
        );
    }
}
