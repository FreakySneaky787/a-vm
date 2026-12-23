// SPDX-License-Identifier: Apache-2.0

//! Helpers to run QEMU's utilities: short ones, and ones that write files.

use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub(crate) struct ProbeOutput {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

/// Runs `program` with `args` (no shell), waiting at most `timeout`.
///
/// Intended for informational commands such as `--version` or
/// `-accel help`.
pub(crate) fn run_probe(
    program: &Path,
    args: &[&str],
    timeout: Duration,
) -> Result<ProbeOutput, String> {
    let mut child = spawn(program, args)?;
    // Read while it runs: a program waits when the pipe is full.
    let stdout = read_all(child.stdout.take());
    let stderr = read_all(child.stderr.take());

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

    Ok(ProbeOutput {
        success: status.success(),
        stdout: stdout.join().unwrap_or_default(),
        stderr: stderr.join().unwrap_or_default(),
    })
}

/// Reads a program's output to its end, on a thread of its own.
fn read_all(stream: Option<impl Read + Send + 'static>) -> JoinHandle<String> {
    std::thread::spawn(move || {
        let mut text = Vec::new();
        if let Some(mut s) = stream {
            let _ = s.read_to_end(&mut text);
        }
        String::from_utf8_lossy(&text).into_owned()
    })
}

/// Starts `program` (no shell) with its output piped.
fn spawn(program: &Path, args: &[&str]) -> Result<Child, String> {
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
    command
        .spawn()
        .map_err(|e| format!("failed to start {}: {e}", program.display()))
}

/// How a [`run_tool`] ended.
pub(crate) enum ToolEnd {
    Succeeded,
    /// With what it said on stderr.
    Failed(String),
    /// `on_output` asked for it.
    Cancelled,
}

/// Runs a tool that writes files and may take long. Contained on Windows
/// (ADR-0009): it does not outlive this process and go on writing.
///
/// `on_output` gets the tool's output as it comes, and an empty string at
/// least five times a second; when it returns `false`, the tool is ended.
pub(crate) fn run_tool(
    program: &Path,
    args: &[&str],
    timeout: Duration,
    on_output: &mut dyn FnMut(&str) -> bool,
) -> Result<ToolEnd, String> {
    #[allow(unused_mut)]
    let mut child = spawn(program, args)?;
    #[cfg(windows)]
    let _job = crate::job::contain_or_kill(&mut child)?;
    let (tx, output) = std::sync::mpsc::channel();
    let mut stdout = child.stdout.take();
    let err = read_all(child.stderr.take());
    let out = std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Some(n) = stdout.as_mut().and_then(|s| s.read(&mut buf).ok()) {
            if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let end = |child: &mut Child| {
        let _ = child.kill();
        let _ = child.wait();
    };
    let started = Instant::now();
    let status = loop {
        let text = output
            .recv_timeout(Duration::from_millis(100))
            .unwrap_or_default();
        if !on_output(&String::from_utf8_lossy(&text)) {
            end(&mut child);
            return Ok(ToolEnd::Cancelled);
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() >= timeout => {
                end(&mut child);
                return Err(format!(
                    "{} did not finish within {timeout:?}",
                    program.display()
                ));
            }
            // `recv_timeout` returns at once when the output has ended.
            Ok(None) if text.is_empty() => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) => {}
            Err(e) => {
                end(&mut child);
                return Err(format!("failed to wait for {}: {e}", program.display()));
            }
        }
    };
    let _ = out.join();
    let said = err.join().unwrap_or_default();
    Ok(if status.success() {
        ToolEnd::Succeeded
    } else {
        ToolEnd::Failed(said.trim().to_owned())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// More than a pipe holds (64 KiB on Linux): `qemu-img info` of a disk
    /// with some hundred snapshots.
    #[test]
    fn a_probe_may_print_more_than_a_pipe_holds() {
        #[cfg(windows)]
        let (program, args) = (
            "cmd.exe",
            [
                "/d",
                "/c",
                "for /l %i in (1,1,4000) do @echo 0123456789012345678901234567890123456789",
            ],
        );
        #[cfg(unix)]
        let (program, args) = (
            "/bin/sh",
            [
                "-e",
                "-c",
                "i=0; while [ $i -lt 4000 ]; do i=$((i+1)); \
                 echo 0123456789012345678901234567890123456789; done",
            ],
        );
        let out = run_probe(Path::new(program), &args, Duration::from_secs(30)).unwrap();
        assert!(out.success, "{}", out.stderr);
        assert_eq!(out.stdout.lines().count(), 4000);
    }
}
