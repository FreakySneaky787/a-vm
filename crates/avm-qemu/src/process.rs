// SPDX-License-Identifier: Apache-2.0

//! Minimal helper to run a short-lived QEMU utility with a timeout.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub(crate) struct ProbeOutput {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

/// Runs `program` with `args` (no shell), waiting at most `timeout`.
///
/// Intended for informational commands with small output such as
/// `--version` or `-accel help`.
pub(crate) fn run_probe(
    program: &Path,
    args: &[&str],
    timeout: Duration,
) -> Result<ProbeOutput, String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        // Output is piped, so the tool needs no console. Without this flag a
        // windowless parent such as `avmd` would make Windows open a new
        // console window for every probe.
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("failed to start {}: {e}", program.display()))?;

    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() >= timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "{} {} did not exit within {:?}",
                    program.display(),
                    args.join(" "),
                    timeout
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(format!("failed to wait for {}: {e}", program.display())),
        }
    };

    let mut stdout = String::new();
    let mut stderr = String::new();
    if let Some(mut out) = child.stdout.take() {
        let _ = out.read_to_string(&mut stdout);
    }
    if let Some(mut err) = child.stderr.take() {
        let _ = err.read_to_string(&mut stderr);
    }
    Ok(ProbeOutput {
        success: status.success(),
        stdout,
        stderr,
    })
}
