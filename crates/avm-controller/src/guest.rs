// SPDX-License-Identifier: Apache-2.0

//! Guest access and readiness (Phase 2 slice 3, ADR-0019).
//!
//! A VM with guest integration gets, at every start, a free loopback port
//! forwarded to the guest's port 22 and, for Linux guests, a QEMU Guest
//! Agent socket in its run directory. [`Controller::wait_ready`] checks the
//! guest: for Linux the agent's `guest-sync`, then for both one SSH command
//! with the VM's own key against its pinned host key. A guest that does not
//! become ready gets the reason as its last error.
//!
//! The probes sit behind [`GuestChannel`], so the use case can be tested
//! without a guest; [`OpenSshChannel`] is the real one.

use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use avm_domain::{GuestConfig, GuestProfile, VmState};
use avm_guest::{GuestCommand, SshTarget, find_openssh_tool, write_known_hosts};
use serde::Serialize;

use crate::exec::GuestProcess;
use crate::lifecycle::{COMMAND_TIMEOUT, now_ms};
use crate::{Controller, ControllerError, ReadinessView, Result};

/// Default and longest wait for a guest.
pub const DEFAULT_READY_TIMEOUT_SECS: u32 = 300;
pub const MAX_READY_TIMEOUT_SECS: u32 = 3600;
/// Why commands and transfers refuse an ISO VM: its serial shell belongs to
/// the test run that logs in (ISO templates, slice 2).
pub(crate) const LIVE_ISO_COMMANDS: &str = "commands in ISO VMs run only in test runs";
/// Longest single SSH probe.
const SSH_PROBE_TIMEOUT: Duration = Duration::from_secs(20);
/// Pause between failed probes.
const RETRY_PAUSE: Duration = Duration::from_secs(1);
/// What the SSH probe prints.
const READY_WORD: &str = "avm-ready";

/// The guest channel of a running VM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GuestRun {
    pub ssh_port: u16,
    pub qga_socket: Option<PathBuf>,
}

/// How to reach one guest over SSH.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestTarget {
    pub profile: GuestProfile,
    pub user: String,
    pub port: u16,
    /// The VM's private client key (`vms/<id>/guest_key`).
    pub key_path: PathBuf,
    /// A `known_hosts` file that pins the VM's host key.
    pub known_hosts: PathBuf,
}

/// The probes and, in later slices, the commands of the guest channel.
pub trait GuestChannel: Send + Sync {
    /// The host tools the channel needs, for `doctor`: a summary, or what
    /// is missing.
    fn host_tools(&self) -> std::result::Result<String, String>;
    /// Waits for the QEMU Guest Agent behind `socket` to answer
    /// `guest-sync`, at most `timeout`.
    fn agent_sync(&self, socket: &Path, timeout: Duration) -> std::result::Result<(), String>;
    /// Runs one harmless command over SSH. `Err` carries a reason for
    /// people, e.g. that no SSH server answers.
    fn ssh_check(&self, target: &GuestTarget, timeout: Duration)
    -> std::result::Result<(), String>;
    /// Starts `command` in the guest over SSH and hands out the running
    /// session (`guest.exec`).
    fn spawn(
        &self,
        target: &GuestTarget,
        command: &GuestCommand,
    ) -> std::result::Result<Box<dyn GuestProcess>, String>;
}

/// An `ssh` child process. Its stdin stays open while it runs: the guest's
/// wrapper ends the command when it closes.
struct SshProcess {
    child: std::process::Child,
    stdin: Option<std::process::ChildStdin>,
}

impl GuestProcess for SshProcess {
    fn take_output(&mut self) -> (Box<dyn std::io::Read + Send>, Box<dyn std::io::Read + Send>) {
        let stdout: Box<dyn std::io::Read + Send> = match self.child.stdout.take() {
            Some(s) => Box::new(s),
            None => Box::new(std::io::empty()),
        };
        let stderr: Box<dyn std::io::Read + Send> = match self.child.stderr.take() {
            Some(s) => Box::new(s),
            None => Box::new(std::io::empty()),
        };
        (stdout, stderr)
    }

    fn take_input(&mut self) -> Option<Box<dyn std::io::Write + Send>> {
        self.stdin
            .take()
            .map(|s| Box::new(s) as Box<dyn std::io::Write + Send>)
    }

    fn try_wait(&mut self) -> std::result::Result<Option<Option<i32>>, String> {
        self.child
            .try_wait()
            .map(|s| s.map(|s| s.code()))
            .map_err(|e| format!("waiting for ssh failed: {e}"))
    }

    fn kill(&mut self) {
        self.stdin = None;
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for SshProcess {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            self.kill();
        }
    }
}

/// The host's OpenSSH client and the QGA socket.
pub struct OpenSshChannel;

impl OpenSshChannel {
    fn ssh(&self) -> std::result::Result<PathBuf, String> {
        find_openssh_tool("ssh", &|k| std::env::var_os(k))
            .ok_or_else(|| "the OpenSSH client (ssh) was not found on this host".to_owned())
    }
}

/// How `vm.wait_ready` checks a guest: the agent first where it runs one
/// (ADR-0019), SSH alone otherwise (Windows, agentless Linux templates).
pub(crate) fn readiness_check(guest: &GuestConfig) -> &'static str {
    if guest.uses_agent() {
        "QEMU Guest Agent, then SSH"
    } else {
        "SSH"
    }
}

/// What to look at after a failed readiness check (`why`, from
/// [`Controller::wait_ready`]), so that `vm show` explains it without the
/// logs.
pub(crate) fn readiness_hint(why: &str, profile: GuestProfile, vm: &str) -> String {
    let windows = profile == GuestProfile::Windows;
    if why.contains("Guest Agent did not answer") {
        format!(
            "the guest did not get far enough to start its agent: look at its screen with \
             `avm console {vm}` or its serial console with `avm vm logs {vm} --log serial`; a Linux template VM's first boot runs cloud-init"
        )
    } else if why.contains("VM stopped") {
        format!(
            "the VM stopped during the check; `avm vm show {vm}` and `avm vm logs {vm}` say why"
        )
    } else if why.contains("refused A-VM's key") {
        "the guest account does not accept this VM's key. Only VMs created from an A-VM \
         template get it; if the account or its authorized keys were changed in the guest, \
         create a new VM from the template"
            .to_owned()
    } else if why.contains("host key does not match") {
        "the guest's SSH host key changed (a different or reinstalled disk); create a new VM \
         from the template"
            .to_owned()
    } else if why.contains("no SSH server answers") || why.contains("did not answer in time") {
        if windows {
            format!(
                "Windows may still be starting (its first boot takes about a minute); if not, \
                 check in `avm console {vm}` that the service \"OpenSSH SSH Server\" runs"
            )
        } else {
            format!(
                "the guest may still be booting; if not, check in `avm console {vm}` that \
                 sshd runs (`systemctl status ssh`)"
            )
        }
    } else if why.contains("not found on this host") || why.contains("was not found") {
        "the host's OpenSSH client is missing; run `avm doctor`".to_owned()
    } else {
        format!("run `avm vm wait-ready {vm}` again; `avm vm logs {vm}` has QEMU's side")
    }
}

/// Turns OpenSSH's message into a reason for people.
pub fn ssh_failure_reason(stderr: &str, user: &str) -> String {
    let text = stderr.trim();
    let reason = if text.contains("Host key verification failed")
        || text.contains("IDENTIFICATION HAS CHANGED")
    {
        "the guest's SSH host key does not match the key A-VM pinned for this VM".to_owned()
    } else if text.contains("Permission denied") {
        format!("the guest refused A-VM's key for the account {user:?}")
    } else if text.contains("client_loop")
        // Without the first words, there was no session yet.
        || (text.lines())
            .any(|l| l.starts_with("Connection to ") && l.contains("closed by remote host"))
    {
        "the connection to the guest broke in the middle; what was running in it may be half done"
            .to_owned()
    } else if text.contains("Connection refused")
        || text.contains("Connection reset")
        || text.contains("Connection closed")
        || text.contains("kex_exchange_identification")
    {
        "no SSH server answers on the guest's port 22 (the connection closed before the SSH \
         handshake); is sshd installed and running in the guest?"
            .to_owned()
    } else if text.contains("timed out") {
        "the guest's SSH server did not answer in time".to_owned()
    } else {
        "SSH to the guest failed".to_owned()
    };
    if text.is_empty() {
        reason
    } else {
        // OpenSSH's own last line helps; it holds no secrets.
        let last = text.lines().last().unwrap_or_default();
        format!("{reason} (ssh: {last})")
    }
}

impl GuestChannel for OpenSshChannel {
    fn host_tools(&self) -> std::result::Result<String, String> {
        let get = |k: &str| std::env::var_os(k);
        // `scp` is not needed: files move as a tar stream over `ssh`.
        let found: Vec<(&str, Option<PathBuf>)> = ["ssh", "ssh-keygen"]
            .into_iter()
            .map(|t| (t, find_openssh_tool(t, &get)))
            .collect();
        let missing: Vec<&str> = found
            .iter()
            .filter(|(_, p)| p.is_none())
            .map(|(t, _)| *t)
            .collect();
        if missing.is_empty() {
            let ssh = found[0].1.as_ref().expect("found");
            let dir = ssh
                .parent()
                .map(|d| d.display().to_string())
                .unwrap_or_default();
            // `ssh -V` prints its version on stderr, e.g.
            // `OpenSSH_for_Windows_9.5p2, LibreSSL 3.8.2`.
            let version = std::process::Command::new(ssh)
                .arg("-V")
                .stdin(std::process::Stdio::null())
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stderr).trim().to_owned())
                .filter(|v| v.starts_with("OpenSSH"))
                .map(|v| format!(", {}", v.lines().next().unwrap_or_default()))
                .unwrap_or_default();
            Ok(format!(
                "OpenSSH client found in {dir} (ssh, ssh-keygen{version})"
            ))
        } else {
            Err(format!("not found: {}", missing.join(", ")))
        }
    }

    fn spawn(
        &self,
        target: &GuestTarget,
        command: &GuestCommand,
    ) -> std::result::Result<Box<dyn GuestProcess>, String> {
        let ssh = SshTarget {
            ssh: self.ssh()?,
            user: target.user.clone(),
            port: target.port,
            identity: target.key_path.clone(),
            known_hosts: target.known_hosts.clone(),
        };
        let mut child = ssh.spawn(command)?;
        let stdin = child.stdin.take();
        Ok(Box::new(SshProcess { child, stdin }))
    }

    fn agent_sync(&self, socket: &Path, timeout: Duration) -> std::result::Result<(), String> {
        let mut agent = avm_guest::qga::connect_local(socket)?;
        agent.wait_ready(timeout).map(|_| ())
    }

    fn ssh_check(
        &self,
        target: &GuestTarget,
        timeout: Duration,
    ) -> std::result::Result<(), String> {
        let ssh = SshTarget {
            ssh: self.ssh()?,
            user: target.user.clone(),
            port: target.port,
            identity: target.key_path.clone(),
            known_hosts: target.known_hosts.clone(),
        };
        // `echo` exists in sh, cmd.exe and PowerShell alike.
        let out = ssh
            .exec(&GuestCommand::new("echo", &[READY_WORD]), timeout)
            .map_err(|e| {
                let stderr = e.strip_prefix("ssh connection failed: ").unwrap_or(&e);
                ssh_failure_reason(stderr, &target.user)
            })?;
        if out.exit_code == Some(0) && out.stdout.contains(READY_WORD) {
            Ok(())
        } else {
            Err(format!(
                "the guest answered over SSH, but the check command failed (exit {:?})",
                out.exit_code
            ))
        }
    }
}

/// A free TCP port on the loopback interface. The port is released again
/// before QEMU binds it; another program could take it meanwhile, and then
/// the start fails with QEMU's message.
pub(crate) fn free_loopback_port() -> std::io::Result<u16> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    Ok(listener.local_addr()?.port())
}

/// The result of `vm.wait_ready`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GuestReady {
    pub id: String,
    pub name: String,
    /// How long this wait took.
    pub seconds: f64,
    /// How long the guest agent took to answer (Linux guests).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_seconds: Option<f64>,
    /// The loopback port forwarded to the guest's SSH server in this run;
    /// absent for a VM from an ISO template, which has no SSH access.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh_port: Option<u16>,
}

impl Controller {
    /// Waits until the guest of a running VM answers on its channel, at
    /// most `timeout_secs` (default [`DEFAULT_READY_TIMEOUT_SECS`]). On
    /// failure the reason becomes the VM's last error.
    pub fn wait_ready(&self, reference: &str, timeout_secs: Option<u32>) -> Result<GuestReady> {
        self.wait_ready_while(reference, timeout_secs, &|| true)
    }

    /// [`Controller::wait_ready`] that ends early, with an error, once
    /// `keep_going` says no. Only a live ISO's wait asks it; the others
    /// end within their timeout anyway.
    pub(crate) fn wait_ready_while(
        &self,
        reference: &str,
        timeout_secs: Option<u32>,
        keep_going: &dyn Fn() -> bool,
    ) -> Result<GuestReady> {
        let timeout_secs = timeout_secs.unwrap_or(DEFAULT_READY_TIMEOUT_SECS);
        if !(1..=MAX_READY_TIMEOUT_SECS).contains(&timeout_secs) {
            return Err(ControllerError::invalid(format!(
                "timeout_secs must be between 1 and {MAX_READY_TIMEOUT_SECS}"
            )));
        }
        let started = Instant::now();
        let deadline = started + Duration::from_secs(timeout_secs.into());
        {
            let store = self.store();
            let vm = Self::find_vm(&store, reference)?;
            if let Some(live) = vm.config.live_iso.clone() {
                drop(store);
                return self.wait_live_ready(
                    vm,
                    &live,
                    timeout_secs,
                    started,
                    deadline,
                    keep_going,
                );
            }
        }
        let (id, name, target, qga) = self.guest_target(reference, None)?;

        let not_ready = format!("the guest of VM {name:?} is not ready: ");
        let fail = |why: String| {
            let message = format!("{not_ready}{why}");
            if let Err(e) = self.store().set_vm_last_error(&id, &message) {
                eprintln!("avm-controller: cannot record the last error of VM {id}: {e}");
            }
            self.live.set_readiness(
                &id,
                ReadinessView {
                    ready: false,
                    at_ms: now_ms(),
                    took_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                    hint: Some(readiness_hint(&why, target.profile, &name)),
                    error: Some(why),
                },
            );
            ControllerError::Failed(message)
        };
        let running = || self.live.guest_run(&id).is_some();

        let mut agent_seconds = None;
        if let Some(socket) = &qga {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match self.channel.agent_sync(socket, remaining) {
                Ok(()) => agent_seconds = Some(started.elapsed().as_secs_f64()),
                Err(e) if running() => {
                    return Err(fail(format!(
                        "the QEMU Guest Agent did not answer within {timeout_secs} s ({e})"
                    )));
                }
                Err(_) => return Err(fail("the VM stopped".into())),
            }
        }
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let last = match self
                .channel
                .ssh_check(&target, remaining.min(SSH_PROBE_TIMEOUT))
            {
                Ok(()) => break,
                Err(e) => e,
            };
            if !running() {
                return Err(fail("the VM stopped".into()));
            }
            if Instant::now() + RETRY_PAUSE >= deadline {
                return Err(fail(format!(
                    "no SSH connection within {timeout_secs} s: {last}"
                )));
            }
            std::thread::sleep(RETRY_PAUSE);
        }
        // An earlier "not ready" no longer holds; other errors stay.
        if let Err(e) = self.store().clear_vm_last_error_if(&id, &not_ready) {
            eprintln!("avm-controller: cannot clear the last error of VM {id}: {e}");
        }
        self.live.set_readiness(
            &id,
            ReadinessView {
                ready: true,
                at_ms: now_ms(),
                took_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                error: None,
                hint: None,
            },
        );
        Ok(GuestReady {
            id,
            name,
            seconds: started.elapsed().as_secs_f64(),
            agent_seconds,
            ssh_port: Some(target.port),
        })
    }

    /// Waits for a VM from an ISO template ([`crate::liveiso`]): its serial
    /// output, screenshots through its supervisor, and the end of the
    /// boot-menu handling.
    fn wait_live_ready(
        &self,
        vm: avm_storage::VmRecord,
        live: &avm_domain::LiveIso,
        timeout_secs: u32,
        started: Instant,
        deadline: Instant,
        keep_going: &dyn Fn() -> bool,
    ) -> Result<GuestReady> {
        use crate::liveiso::{LiveReady, Readiness, TICK};
        use avm_vm::supervisor::{self, Command};

        let (id, name) = (vm.id.clone(), vm.config.name.clone());
        let commands = match (vm.state, self.live.commands(&id)) {
            (VmState::Running, Some(c)) => c,
            _ => {
                return Err(ControllerError::InvalidState(format!(
                    "VM {name:?} is {}, not running",
                    vm.state
                )));
            }
        };
        let run_dir = self.vm_run_dir(&id);
        avm_storage::create_private_dir(&run_dir)
            .map_err(|e| ControllerError::Internal(format!("{}: {e}", run_dir.display())))?;
        let shot = run_dir.join("ready.png");
        let vm_dir = self
            .layout
            .vm_dir(&id)
            .map_err(|e| ControllerError::Internal(e.to_string()))?;
        let serial_path = self
            .backend
            .log_files(&vm_dir)
            .into_iter()
            .find(|f| f.name == "serial")
            .map(|f| f.path);
        let not_ready = format!("the guest of VM {name:?} is not ready: ");
        let took = || u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let fail = |why: String| {
            let message = format!("{not_ready}{why}");
            if let Err(e) = self.store().set_vm_last_error(&id, &message) {
                eprintln!("avm-controller: cannot record the last error of VM {id}: {e}");
            }
            self.live.set_readiness(
                &id,
                ReadinessView {
                    ready: false,
                    at_ms: now_ms(),
                    took_ms: took(),
                    hint: Some(format!(
                        "look at the VM's screen with `avm console {name}` and at its serial \
                         output with `avm vm logs {name} --log serial`"
                    )),
                    error: Some(why),
                },
            );
            ControllerError::Failed(message)
        };
        // A login: ready at the getty's prompt on the second serial line.
        let line = if live.login_user.is_some() {
            let (tx, rx) = std::sync::mpsc::channel();
            let _ = commands.send(Command::SerialLine(tx));
            rx.recv_timeout(COMMAND_TIMEOUT).ok().flatten()
        } else {
            None
        };
        if live.login_user.is_some() && line.is_none() {
            return Err(fail("the VM has no second serial line".into()));
        }
        let mut ready = if line.is_some() {
            LiveReady::with_login()
        } else {
            LiveReady::new(live.ready_text.clone())
        };
        let mut last_poke = started;
        loop {
            let fp = supervisor::request(
                &commands,
                |reply| Command::Screendump {
                    path: shot.clone(),
                    reply,
                },
                COMMAND_TIMEOUT,
            )
            .ok()
            .and_then(|_| std::fs::read(&shot).ok())
            .map(|png| avm_vm::bootmenu::fingerprint(&png));
            let menu_done = {
                let (tx, rx) = std::sync::mpsc::channel();
                commands.send(Command::BootMenuDone(tx)).is_err()
                    || rx.recv_timeout(COMMAND_TIMEOUT).unwrap_or(true)
            };
            let serial = match &line {
                Some(line) => String::from_utf8_lossy(&line.received().1).into_owned(),
                None => serial_path
                    .as_deref()
                    .and_then(|p| std::fs::read(p).ok())
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .unwrap_or_default(),
            };
            let stage = match ready.next(Instant::now(), &serial, fp, menu_done) {
                Readiness::Ready => break,
                Readiness::Waiting(stage) => stage,
            };
            // The getty may have printed its prompt before A-VM connected:
            // a carriage return makes it print it again. Not while a run
            // is logged in.
            if let Some(line) = &line
                && stage == "login prompt"
                && last_poke.elapsed() >= crate::serialshell::READY_POKE
                && let Ok(claim) = line.claim()
            {
                let _ = claim.line().send(b"\r");
                last_poke = Instant::now();
            }
            if self.live.commands(&id).is_none() {
                return Err(fail("the VM stopped".into()));
            }
            if !keep_going() {
                let _ = std::fs::remove_file(&shot);
                return Err(ControllerError::Failed("cancelled".into()));
            }
            if Instant::now() + TICK > deadline {
                return Err(fail(format!(
                    "not ready within {timeout_secs} s: still waiting for {}",
                    crate::liveiso::waiting_message(stage)
                )));
            }
            std::thread::sleep(TICK);
        }
        let _ = std::fs::remove_file(&shot);
        if let Err(e) = self.store().clear_vm_last_error_if(&id, &not_ready) {
            eprintln!("avm-controller: cannot clear the last error of VM {id}: {e}");
        }
        self.live.set_readiness(
            &id,
            ReadinessView {
                ready: true,
                at_ms: now_ms(),
                took_ms: took(),
                error: None,
                hint: None,
            },
        );
        Ok(GuestReady {
            id,
            name,
            seconds: started.elapsed().as_secs_f64(),
            agent_seconds: None,
            ssh_port: None,
        })
    }

    /// Checks that a VM runs with guest integration and returns how to
    /// reach it; writes its `known_hosts` file into the run directory.
    #[allow(clippy::type_complexity)]
    pub(crate) fn guest_target(
        &self,
        reference: &str,
        actor: Option<crate::Actor<'_>>,
    ) -> Result<(String, String, GuestTarget, Option<PathBuf>)> {
        let store = self.store();
        let vm = Self::find_vm(&store, reference)?;
        // Waiting for readiness only looks; commands and transfers act.
        if let Some(actor) = actor {
            self.live.ensure_free(&store, &vm, actor)?;
        }
        let name = vm.config.name.clone();
        if vm.config.live_iso.is_some() {
            return Err(ControllerError::InvalidState(format!(
                "VM {name:?} boots an ISO template: {LIVE_ISO_COMMANDS}"
            )));
        }
        let Some(guest) = vm.config.guest.clone() else {
            return Err(ControllerError::InvalidState(format!(
                "VM {name:?} has no guest integration; create it from a template \
                 (`avm vm create --template`)"
            )));
        };
        let run = self.live.guest_run(&vm.id);
        let (VmState::Running, Some(run)) = (vm.state, run) else {
            return Err(ControllerError::InvalidState(format!(
                "VM {name:?} is {}, not running",
                vm.state
            )));
        };
        let access = store.guest_access(&vm.id)?.ok_or_else(|| {
            ControllerError::Internal(format!("VM {name:?} has no guest credentials"))
        })?;
        drop(store);
        let run_dir = self.vm_run_dir(&vm.id);
        avm_storage::create_private_dir(&run_dir)
            .map_err(|e| ControllerError::Internal(format!("run directory: {e}")))?;
        let known_hosts = run_dir.join("known_hosts");
        write_known_hosts(&known_hosts, run.ssh_port, &access.host_public_key)
            .map_err(|e| ControllerError::Internal(format!("writing known_hosts: {e}")))?;
        Ok((
            vm.id,
            name,
            GuestTarget {
                profile: guest.profile,
                user: guest.user,
                port: run.ssh_port,
                key_path: access.key_path,
                known_hosts,
            },
            run.qga_socket,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_failures_get_reasons() {
        let r = ssh_failure_reason(
            "kex_exchange_identification: read: Connection reset by peer\n",
            "avm",
        );
        assert!(r.starts_with("no SSH server answers"), "{r}");
        assert!(r.ends_with("(ssh: kex_exchange_identification: read: Connection reset by peer)"));
        // Both ends say this before there is a session, too.
        for early in [
            "kex_exchange_identification: Connection closed by remote host",
            "Connection closed by 127.0.0.1 port 50022",
        ] {
            let r = ssh_failure_reason(early, "avm");
            assert!(r.starts_with("no SSH server answers"), "{r}");
        }
        // These come once a session was there, so a server did answer.
        for broke in [
            "client_loop: send disconnect: Connection reset",
            "Connection to 127.0.0.1 closed by remote host.",
        ] {
            let r = ssh_failure_reason(broke, "avm");
            assert!(r.starts_with("the connection to the guest broke"), "{r}");
            assert!(r.ends_with(&format!("(ssh: {broke})")), "{r}");
        }
        let r = ssh_failure_reason("Host key verification failed.", "avm");
        assert!(r.contains("does not match"), "{r}");
        let r = ssh_failure_reason("avm@127.0.0.1: Permission denied (publickey).", "avm");
        assert!(
            r.contains("refused A-VM's key for the account \"avm\""),
            "{r}"
        );
        assert_eq!(ssh_failure_reason("", "avm"), "SSH to the guest failed");
    }

    #[test]
    fn loopback_ports_are_free() {
        let port = free_loopback_port().unwrap();
        assert_ne!(port, 0);
        TcpListener::bind((Ipv4Addr::LOCALHOST, port)).unwrap();
    }
}
