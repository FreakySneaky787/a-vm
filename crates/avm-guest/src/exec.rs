// SPDX-License-Identifier: Apache-2.0

//! Shared types for guest command execution.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Result of a command executed **inside the guest**.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestCommandResult {
    /// Channel that carried the command, e.g. `ssh` or `qga`.
    pub channel: &'static str,
    /// Exit code reported by the guest; `None` if the guest did not report one
    /// (e.g. the process was killed by a signal).
    pub exit_code: Option<i64>,
    pub stdout: String,
    pub stderr: String,
}

/// A command for the guest, expressed as program plus arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestCommand {
    pub program: String,
    pub args: Vec<String>,
}

impl GuestCommand {
    pub fn new(program: &str, args: &[&str]) -> Self {
        GuestCommand {
            program: program.to_owned(),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
        }
    }
}

/// Output of a host helper tool (ssh, ssh-keygen).
pub(crate) struct ToolOutput {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// Runs a host helper tool with an argument vector (never a shell) and a
/// timeout. Intended for tools with small output.
pub(crate) fn run_tool(
    program: &Path,
    args: &[&std::ffi::OsStr],
    timeout: Duration,
) -> Result<ToolOutput, String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot start {}: {e}", program.display()))?;
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() >= timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{} timed out after {timeout:?}", program.display()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(format!("waiting for {} failed: {e}", program.display())),
        }
    };
    let mut stdout = String::new();
    let mut stderr = String::new();
    if let Some(mut s) = child.stdout.take() {
        let _ = s.read_to_string(&mut stdout);
    }
    if let Some(mut s) = child.stderr.take() {
        let _ = s.read_to_string(&mut stderr);
    }
    Ok(ToolOutput {
        code: status.code(),
        stdout,
        stderr,
    })
}
