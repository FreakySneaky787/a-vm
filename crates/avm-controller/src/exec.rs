// SPDX-License-Identifier: Apache-2.0

//! Commands inside a guest (Phase 2 slice 4, ADR-0021).
//!
//! `guest.exec` runs a program with arguments, or a script for the guest's
//! shell, in a running VM's guest over its SSH channel. The command never
//! touches a host shell. In a Linux guest the argument array is quoted word
//! by word for the guest's `sh`, inside [`avm_guest::LINUX_EXEC_WRAPPER`],
//! which also kills the command's process group when the session ends. In a
//! Windows guest (slice 7) the command reaches
//! [`avm_guest::WINDOWS_EXEC_WRAPPER`] as base64 on the session's stdin;
//! that wrapper stops the command's process tree when the session ends. One thread per output stream reads the
//! `ssh` pipes; the calling thread forwards chunks to the caller as they
//! come and keeps at most [`MAX_KEPT_OUTPUT`] bytes per stream for the
//! result. A timeout is mandatory. `guest.cancel`, the timeout and a caller
//! that went away end the SSH session.
//!
//! The audit log gets the program, the number of arguments, the outcome and
//! the duration; never arguments, environment values or output.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use avm_domain::GuestProfile;
use avm_guest::{
    WindowsCommand, encoding::base64_encode, is_env_name, linux_exec_command, windows_exec_op,
};
use serde::{Deserialize, Serialize};

use crate::Caller;
use crate::guest::GuestTarget;
use crate::{Controller, ControllerError, Live, Result, ssh_failure_reason, vm_target};

/// Output kept per stream for the result; more is streamed only.
pub const MAX_KEPT_OUTPUT: usize = 16 << 20;
/// Default and longest timeout.
pub const DEFAULT_EXEC_TIMEOUT_SECS: u32 = 600;
pub const MAX_EXEC_TIMEOUT_SECS: u32 = 24 * 3600;
/// Longest command line sent to the guest (program, arguments, environment).
pub const MAX_COMMAND_BYTES: usize = 256 << 10;
/// How often a streaming caller gets a progress notification.
const PROGRESS_EVERY: Duration = Duration::from_secs(5);
/// How long the output of an ended or killed command may still drain.
const DRAIN_GRACE: Duration = Duration::from_secs(5);
/// Read size of the output threads.
const CHUNK: usize = 64 << 10;
/// Longest program name kept in the audit log.
const MAX_AUDITED_PROGRAM: usize = 120;

/// `guest.exec` parameters.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuestExec {
    pub vm: String,
    /// The program; with `shell`, the script.
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Working directory in the guest; default the account's home.
    pub cwd: Option<String>,
    /// Environment variables for the command.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Default [`DEFAULT_EXEC_TIMEOUT_SECS`], at most
    /// [`MAX_EXEC_TIMEOUT_SECS`].
    pub timeout_secs: Option<u32>,
    /// Send the output as notifications while the command runs; the result
    /// then carries no output data.
    #[serde(default)]
    pub stream: bool,
    /// Run `program` as a script of this shell instead; `args` must then
    /// be empty.
    pub shell: Option<ExecShell>,
}

/// The shell for a script (`guest.exec` with `shell`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecShell {
    /// `/bin/sh -c` in Linux guests.
    Sh,
    /// Windows PowerShell 5.1 in Windows guests, from a temporary `.ps1`, with
    /// `$ErrorActionPreference = 'Stop'` and the last native exit code
    /// (`avm_guest::windows_powershell_script`).
    Powershell,
    /// `bash` in Linux guests; Git for Windows' bash in Windows guests.
    Bash,
}

impl ExecShell {
    fn as_str(self) -> &'static str {
        match self {
            ExecShell::Sh => "sh",
            ExecShell::Powershell => "powershell",
            ExecShell::Bash => "bash",
        }
    }
}

/// stdout or stderr.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputStream {
    Stdout,
    Stderr,
}

/// What a running command reports to its caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecEvent {
    Started {
        exec_id: String,
    },
    Output {
        exec_id: String,
        stream: OutputStream,
        data: Vec<u8>,
    },
    Progress {
        exec_id: String,
        seconds: u64,
        stdout_bytes: u64,
        stderr_bytes: u64,
    },
}

/// How a command ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecOutcome {
    /// The command ended by itself; see `exit_code`.
    Exited,
    TimedOut,
    /// `guest.cancel`.
    Cancelled,
    /// The caller went away while the command ran.
    Disconnected,
}

impl ExecOutcome {
    fn as_str(self) -> &'static str {
        match self {
            ExecOutcome::Exited => "exited",
            ExecOutcome::TimedOut => "timed out",
            ExecOutcome::Cancelled => "cancelled",
            ExecOutcome::Disconnected => "caller disconnected",
        }
    }
}

/// One output stream in the result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutputView {
    /// All bytes the command wrote, streamed or not.
    pub bytes: u64,
    /// More than [`MAX_KEPT_OUTPUT`] bytes: `base64` holds the first part.
    pub truncated: bool,
    /// The kept output; absent when it was streamed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base64: Option<String>,
}

/// The result of `guest.exec`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ExecResult {
    pub exec_id: String,
    pub vm_id: String,
    pub outcome: ExecOutcome,
    /// The command's exit code; 128 + n after signal n. Absent when the
    /// command did not end by itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub seconds: f64,
    pub stdout: OutputView,
    pub stderr: OutputView,
}

/// A running guest command as the channel hands it out.
pub trait GuestProcess: Send {
    /// The output pipes; called once.
    fn take_output(&mut self) -> (Box<dyn Read + Send>, Box<dyn Read + Send>);
    /// The session's input, for a transfer; closing it ends the guest's
    /// input. Called at most once; `guest.exec` leaves it open instead.
    fn take_input(&mut self) -> Option<Box<dyn std::io::Write + Send>>;
    /// `Some(code)` once the process ended; the code is `None` if it had
    /// none (killed).
    fn try_wait(&mut self) -> std::result::Result<Option<Option<i32>>, String>;
    /// Ends the session at once.
    fn kill(&mut self);
}

/// A running command of this controller.
pub(crate) struct ExecEntry {
    vm_id: String,
    cancel: Arc<AtomicBool>,
}

struct Collected {
    bytes: u64,
    kept: Vec<u8>,
    truncated: bool,
}

impl Collected {
    fn new() -> Self {
        Collected {
            bytes: 0,
            kept: Vec::new(),
            truncated: false,
        }
    }

    fn add(&mut self, data: &[u8]) {
        self.bytes += data.len() as u64;
        let room = MAX_KEPT_OUTPUT.saturating_sub(self.kept.len());
        if data.len() > room {
            self.truncated = true;
        }
        self.kept.extend_from_slice(&data[..data.len().min(room)]);
    }

    fn view(&self, include: bool) -> OutputView {
        OutputView {
            bytes: self.bytes,
            truncated: self.truncated,
            base64: include.then(|| base64_encode(&self.kept)),
        }
    }
}

/// Checks the command; returns the environment as pairs.
fn check_request(req: &GuestExec) -> Result<(u32, Vec<(String, String)>)> {
    let timeout = req.timeout_secs.unwrap_or(DEFAULT_EXEC_TIMEOUT_SECS);
    if !(1..=MAX_EXEC_TIMEOUT_SECS).contains(&timeout) {
        return Err(ControllerError::invalid(format!(
            "timeout_secs must be between 1 and {MAX_EXEC_TIMEOUT_SECS}"
        )));
    }
    if req.program.is_empty() {
        return Err(ControllerError::invalid(if req.shell.is_some() {
            "the script is empty"
        } else {
            "program is empty"
        }));
    }
    if req.shell.is_some() && !req.args.is_empty() {
        return Err(ControllerError::invalid(
            "a script takes no arguments; put them into the script",
        ));
    }
    for name in req.env.keys() {
        if !is_env_name(name) {
            return Err(ControllerError::invalid(format!(
                "{name:?} is not a valid environment variable name"
            )));
        }
    }
    let words = std::iter::once(&req.program)
        .chain(&req.args)
        .chain(req.cwd.iter())
        .chain(req.env.values());
    let mut total = 0;
    for word in words {
        if word.contains('\0') {
            return Err(ControllerError::invalid(
                "the program, arguments, directory and environment cannot contain NUL",
            ));
        }
        total += word.len() + 1;
    }
    if total > MAX_COMMAND_BYTES {
        return Err(ControllerError::invalid(format!(
            "the command is {total} bytes long; at most {MAX_COMMAND_BYTES} are allowed"
        )));
    }
    Ok((
        timeout,
        req.env
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    ))
}

impl Live {
    fn execs(&self) -> std::sync::MutexGuard<'_, std::collections::HashMap<String, ExecEntry>> {
        self.execs.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// Removes a command from the table when it ends, however it ends.
struct Registered<'a> {
    live: &'a Live,
    exec_id: String,
}

impl Drop for Registered<'_> {
    fn drop(&mut self) {
        self.live.execs().remove(&self.exec_id);
    }
}

impl Controller {
    /// Runs a command in a guest and returns how it ended. `on_event` gets
    /// the start, the output (if `req.stream`) and progress; when it returns
    /// `false`, the caller is gone and the command is ended.
    pub fn exec_guest(
        &self,
        client: &Caller,
        req: &GuestExec,
        on_event: &mut dyn FnMut(&ExecEvent) -> bool,
    ) -> Result<ExecResult> {
        self.exec_guest_as(client, crate::Actor::Client, req, on_event)
    }

    /// [`Controller::exec_guest`] on behalf of `actor`; a test run uses it
    /// in its own VMs.
    pub(crate) fn exec_guest_as(
        &self,
        client: &Caller,
        actor: crate::Actor<'_>,
        req: &GuestExec,
        on_event: &mut dyn FnMut(&ExecEvent) -> bool,
    ) -> Result<ExecResult> {
        let found = self.prepare_exec(req, actor);
        let target_vm = found.as_ref().ok().and_then(|(id, ..)| vm_target(id));
        let (vm_id, target, timeout, env) = match found {
            Ok(found) => found,
            Err(e) => {
                self.audit_result(client, "guest.exec", target_vm, Err(&e), None)?;
                return Err(e);
            }
        };
        let exec_id = self.store().new_id()?;
        let cancel = Arc::new(AtomicBool::new(false));
        self.live.execs().insert(
            exec_id.clone(),
            ExecEntry {
                vm_id: vm_id.clone(),
                cancel: Arc::clone(&cancel),
            },
        );
        let _registered = Registered {
            live: &self.live,
            exec_id: exec_id.clone(),
        };
        let outcome = self.run_exec(
            &exec_id,
            &vm_id,
            req,
            &target,
            &env,
            Duration::from_secs(timeout.into()),
            &cancel,
            on_event,
        );
        let program = if let Some(shell) = req.shell {
            // A script is like arguments: it may hold secrets.
            format!("<{} script>", shell.as_str())
        } else {
            audited_program(&req.program)
        };
        match outcome {
            Ok(result) => {
                let detail = format!(
                    "program {program:?}, {} argument(s), {}{}, {:.1} s, exec {}",
                    req.args.len(),
                    result.outcome.as_str(),
                    result
                        .exit_code
                        .map(|c| format!(" with code {c}"))
                        .unwrap_or_default(),
                    result.seconds,
                    &exec_id[..8]
                );
                let ok = Ok(());
                let failed = ControllerError::Failed(detail.clone());
                let audited = if result.outcome == ExecOutcome::Exited {
                    ok
                } else {
                    Err(&failed)
                };
                self.audit_result(
                    client,
                    "guest.exec",
                    vm_target(&vm_id),
                    audited,
                    Some(detail),
                )?;
                Ok(result)
            }
            Err(e) => {
                let e = ControllerError::Failed(format!("program {program:?}: {e}"));
                self.audit_result(client, "guest.exec", vm_target(&vm_id), Err(&e), None)?;
                Err(e)
            }
        }
    }

    /// The checks before a command runs.
    #[allow(clippy::type_complexity)]
    fn prepare_exec(
        &self,
        req: &GuestExec,
        actor: crate::Actor<'_>,
    ) -> Result<(String, GuestTarget, u32, Vec<(String, String)>)> {
        let (timeout, env) = check_request(req)?;
        let (vm_id, name, target, _) = self.guest_target(&req.vm, Some(actor))?;
        let windows = target.profile == GuestProfile::Windows;
        match req.shell {
            Some(ExecShell::Sh) if windows => {
                return Err(ControllerError::invalid(format!(
                    "VM {name:?} has a Windows guest; use the shell \"powershell\""
                )));
            }
            Some(ExecShell::Powershell) if !windows => {
                return Err(ControllerError::invalid(format!(
                    "VM {name:?} has a Linux guest; use the shell \"sh\""
                )));
            }
            _ => {}
        }
        Ok((vm_id, target, timeout, env))
    }

    #[allow(clippy::too_many_arguments)]
    fn run_exec(
        &self,
        exec_id: &str,
        vm_id: &str,
        req: &GuestExec,
        target: &GuestTarget,
        env: &[(String, String)],
        timeout: Duration,
        cancel: &AtomicBool,
        on_event: &mut dyn FnMut(&ExecEvent) -> bool,
    ) -> std::result::Result<ExecResult, String> {
        let windows = target.profile == GuestProfile::Windows;
        let (command, header) = if windows {
            let script;
            let command = match req.shell {
                Some(ExecShell::Bash) => {
                    script = avm_guest::windows_bash_script(&req.program);
                    WindowsCommand::PowerShell { script: &script }
                }
                Some(_) => {
                    script = avm_guest::windows_powershell_script(&req.program);
                    WindowsCommand::PowerShell { script: &script }
                }
                None => WindowsCommand::Program {
                    program: &req.program,
                    args: &req.args,
                },
            };
            let op = windows_exec_op(&command, req.cwd.as_deref(), env);
            (op.command, Some(op.header))
        } else if req.shell == Some(ExecShell::Bash) {
            let args = [
                "-c".to_owned(),
                avm_guest::LINUX_BASH_WRAPPER.to_owned(),
                "avm-bash".to_owned(),
                req.program.clone(),
            ];
            let command = linux_exec_command("/bin/sh", &args, req.cwd.as_deref(), env);
            (command, None)
        } else if req.shell.is_some() {
            let args = ["-c".to_owned(), req.program.clone()];
            let command = linux_exec_command("/bin/sh", &args, req.cwd.as_deref(), env);
            (command, None)
        } else {
            let command = linux_exec_command(&req.program, &req.args, req.cwd.as_deref(), env);
            (command, None)
        };
        let started = Instant::now();
        let mut process = self.channel.spawn(target, &command)?;
        // A Windows guest reads the command from the session's stdin. The
        // input then stays open here until the command is over: its end is
        // what stops the command in the guest.
        let _input = match header {
            Some(header) => {
                let mut input = process.take_input().ok_or("the SSH session has no input")?;
                if let Err(e) = input.write_all(&header).and_then(|()| input.flush()) {
                    process.kill();
                    return Err(format!("cannot send the command to the guest: {e}"));
                }
                Some(input)
            }
            None => None,
        };
        let mut gone = !on_event(&ExecEvent::Started {
            exec_id: exec_id.to_owned(),
        });

        let (stdout, stderr) = process.take_output();
        let (tx, rx) = channel::<(OutputStream, Vec<u8>)>();
        for (stream, mut pipe) in [
            (OutputStream::Stdout, stdout),
            (OutputStream::Stderr, stderr),
        ] {
            let tx = tx.clone();
            std::thread::Builder::new()
                .name(format!("exec-{}-{stream:?}", &exec_id[..8]))
                .spawn(move || {
                    let mut buf = vec![0; CHUNK];
                    loop {
                        match pipe.read(&mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                if tx.send((stream, buf[..n].to_vec())).is_err() {
                                    break;
                                }
                            }
                        }
                    }
                })
                .map_err(|e| format!("cannot start an output thread: {e}"))?;
        }
        drop(tx);

        let mut out = Collected::new();
        let mut err = Collected::new();
        let mut ended: Option<ExecOutcome> = None;
        let mut drain_until: Option<Instant> = None;
        let mut last_progress = Instant::now();
        loop {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok((stream, data)) => {
                    match stream {
                        OutputStream::Stdout => out.add(&data),
                        OutputStream::Stderr => err.add(&data),
                    }
                    if req.stream && !gone {
                        gone = !on_event(&ExecEvent::Output {
                            exec_id: exec_id.to_owned(),
                            stream,
                            data,
                        });
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                // Both pipes closed: the session is over.
                Err(RecvTimeoutError::Disconnected) => break,
            }
            if ended.is_none() {
                let why = if cancel.load(Ordering::SeqCst) {
                    Some(ExecOutcome::Cancelled)
                } else if gone {
                    Some(ExecOutcome::Disconnected)
                } else if started.elapsed() >= timeout {
                    Some(ExecOutcome::TimedOut)
                } else {
                    // A VM that stops takes the session along, which
                    // closes the pipes and ends this loop.
                    None
                };
                if let Some(why) = why {
                    process.kill();
                    ended = Some(why);
                    drain_until = Some(Instant::now() + DRAIN_GRACE);
                }
            }
            if drain_until.is_some_and(|d| Instant::now() >= d) {
                break;
            }
            if req.stream && !gone && last_progress.elapsed() >= PROGRESS_EVERY {
                last_progress = Instant::now();
                gone = !on_event(&ExecEvent::Progress {
                    exec_id: exec_id.to_owned(),
                    seconds: started.elapsed().as_secs(),
                    stdout_bytes: out.bytes,
                    stderr_bytes: err.bytes,
                });
            }
        }

        let exit_code = match ended {
            Some(_) => {
                process.kill();
                None
            }
            None => {
                // The pipes are closed; the process ends right after.
                let deadline = Instant::now() + DRAIN_GRACE;
                loop {
                    match process.try_wait()? {
                        Some(code) => break code,
                        None if Instant::now() < deadline => {
                            std::thread::sleep(Duration::from_millis(10))
                        }
                        None => {
                            process.kill();
                            break None;
                        }
                    }
                }
            }
        };
        if ended.is_none() && exit_code == Some(255) {
            // 255 is also how OpenSSH reports its own failure.
            let text = String::from_utf8_lossy(&err.kept);
            let reason = ssh_failure_reason(&text, &target.user);
            if !reason.starts_with("SSH to the guest failed") {
                return Err(reason);
            }
        }
        if ended.is_none() && exit_code.is_none() && self.live.guest_run(vm_id).is_none() {
            return Err("the VM stopped while the command ran".into());
        }
        let include = !req.stream;
        Ok(ExecResult {
            exec_id: exec_id.to_owned(),
            vm_id: vm_id.to_owned(),
            outcome: ended.unwrap_or(ExecOutcome::Exited),
            exit_code: if ended.is_none() { exit_code } else { None },
            seconds: started.elapsed().as_secs_f64(),
            stdout: out.view(include),
            stderr: err.view(include),
        })
    }

    /// Ends a running command (`guest.cancel`). Its `guest.exec` call then
    /// returns with the outcome `cancelled`.
    pub fn cancel_exec(&self, client: &Caller, exec_id: &str) -> Result<()> {
        let found = self
            .live
            .execs()
            .get(exec_id)
            .map(|e| (e.vm_id.clone(), Arc::clone(&e.cancel)));
        let target = found.as_ref().and_then(|(vm, _)| vm_target(vm));
        let result = match found {
            Some((_, cancel)) => {
                cancel.store(true, Ordering::SeqCst);
                Ok(())
            }
            None => Err(ControllerError::NotFound(format!(
                "no running command {exec_id:?}"
            ))),
        };
        let detail = result
            .is_ok()
            .then(|| format!("exec {}", &exec_id[..exec_id.len().min(8)]));
        self.audit_result(
            client,
            "guest.cancel",
            target,
            result.as_ref().map(|_| ()),
            detail,
        )?;
        result
    }

    /// Number of guest commands running now.
    pub fn active_execs(&self) -> usize {
        self.live.execs().len()
    }
}

/// A program's name as the audit log keeps it.
pub(crate) fn audited_program(p: &str) -> String {
    if p.len() <= MAX_AUDITED_PROGRAM {
        return p.to_owned();
    }
    let mut cut = MAX_AUDITED_PROGRAM;
    while !p.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}…", &p[..cut])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req() -> GuestExec {
        GuestExec {
            vm: "v".into(),
            program: "ls".into(),
            args: vec![],
            cwd: None,
            env: BTreeMap::new(),
            timeout_secs: None,
            stream: false,
            shell: None,
        }
    }

    #[test]
    fn requests_are_checked() {
        assert_eq!(check_request(&req()).unwrap().0, DEFAULT_EXEC_TIMEOUT_SECS);
        let mut r = req();
        r.timeout_secs = Some(0);
        assert!(check_request(&r).is_err());
        r.timeout_secs = Some(MAX_EXEC_TIMEOUT_SECS + 1);
        assert!(check_request(&r).is_err());
        let mut r = req();
        r.program.clear();
        assert!(check_request(&r).is_err());
        let mut r = req();
        r.env.insert("A-B".into(), "x".into());
        assert!(check_request(&r).is_err());
        let mut r = req();
        r.args.push("a\0b".into());
        assert!(check_request(&r).is_err());
        let mut r = req();
        r.args.push("x".repeat(MAX_COMMAND_BYTES));
        assert!(check_request(&r).is_err());
        let mut r = req();
        r.env.insert("A".into(), "1".into());
        assert_eq!(check_request(&r).unwrap().1, [("A".into(), "1".into())]);
    }

    #[test]
    fn output_is_kept_up_to_the_limit() {
        let mut c = Collected::new();
        c.add(&vec![1; MAX_KEPT_OUTPUT - 1]);
        assert!(!c.truncated);
        c.add(&[2, 3]);
        assert!(c.truncated);
        assert_eq!(c.kept.len(), MAX_KEPT_OUTPUT);
        assert_eq!(c.bytes, MAX_KEPT_OUTPUT as u64 + 1);
        assert_eq!(c.kept.last(), Some(&2));
        assert!(c.view(false).base64.is_none());
    }
}
