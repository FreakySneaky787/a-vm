// SPDX-License-Identifier: Apache-2.0

//! QEMU Guest Agent (QGA) client for command execution.
//!
//! Uses `guest-sync` to discard stale data, then `guest-exec` and
//! `guest-exec-status` to run a program inside the guest and collect its exit
//! code and base64-encoded output.

use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::encoding::base64_decode;
use crate::exec::{GuestCommand, GuestCommandResult};

pub struct QgaClient<S: Read + Write> {
    reader: BufReader<S>,
    partial: Vec<u8>,
    next_id: u64,
}

impl<S: Read + Write> QgaClient<S> {
    pub fn new(stream: S) -> Self {
        QgaClient {
            reader: BufReader::new(stream),
            partial: Vec::new(),
            next_id: 1,
        }
    }

    fn send(&mut self, request: &Value) -> Result<(), String> {
        let mut line = request.to_string();
        line.push('\n');
        let stream = self.reader.get_mut();
        stream
            .write_all(line.as_bytes())
            .map_err(|e| format!("QGA write failed: {e}"))?;
        stream.flush().map_err(|e| format!("QGA flush failed: {e}"))
    }

    /// Reads one JSON message; `Ok(None)` when the deadline passed.
    fn read_message(&mut self, deadline: Instant) -> Result<Option<Value>, String> {
        loop {
            match self.reader.read_until(b'\n', &mut self.partial) {
                Ok(0) => return Err("QGA connection closed".into()),
                Ok(_) if self.partial.ends_with(b"\n") => {
                    let line = std::mem::take(&mut self.partial);
                    // QGA may emit 0xFF sync bytes; drop anything non-JSON.
                    let text = String::from_utf8_lossy(&line);
                    let text = text.trim_matches(|c: char| c.is_whitespace() || c == '\u{fffd}');
                    if text.is_empty() {
                        continue;
                    }
                    match serde_json::from_str(text) {
                        Ok(v) => return Ok(Some(v)),
                        Err(_) => continue,
                    }
                }
                Ok(_) => return Err("QGA connection closed mid-message".into()),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    if Instant::now() >= deadline {
                        return Ok(None);
                    }
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(format!("QGA read failed: {e}")),
            }
        }
    }

    /// Repeats `guest-sync` until the agent answers or `timeout` expires.
    /// Returns how long it took for the agent to respond.
    pub fn wait_ready(&mut self, timeout: Duration) -> Result<Duration, String> {
        let started = Instant::now();
        let deadline = started + timeout;
        while Instant::now() < deadline {
            let id = self.next_id;
            self.next_id += 1;
            self.send(&json!({ "execute": "guest-sync", "arguments": { "id": id } }))?;
            let attempt_deadline = (Instant::now() + Duration::from_secs(2)).min(deadline);
            while let Some(msg) = self.read_message(attempt_deadline)? {
                if msg.get("return").and_then(Value::as_u64) == Some(id) {
                    return Ok(started.elapsed());
                }
            }
        }
        Err(format!("guest agent did not respond within {timeout:?}"))
    }

    fn execute(&mut self, command: &str, args: Value, timeout: Duration) -> Result<Value, String> {
        self.send(&json!({ "execute": command, "arguments": args }))?;
        let deadline = Instant::now() + timeout;
        loop {
            let msg = self
                .read_message(deadline)?
                .ok_or_else(|| format!("QGA {command} timed out"))?;
            if let Some(ret) = msg.get("return") {
                return Ok(ret.clone());
            }
            if let Some(err) = msg.get("error") {
                return Err(format!(
                    "QGA {command} failed: {}: {}",
                    err["class"].as_str().unwrap_or("unknown"),
                    err["desc"].as_str().unwrap_or("")
                ));
            }
        }
    }

    /// Runs `cmd` inside the guest and waits for it to finish.
    pub fn exec(
        &mut self,
        cmd: &GuestCommand,
        timeout: Duration,
    ) -> Result<GuestCommandResult, String> {
        let started = self.execute(
            "guest-exec",
            json!({ "path": cmd.program, "arg": cmd.args, "capture-output": true }),
            Duration::from_secs(10),
        )?;
        let pid = started["pid"]
            .as_i64()
            .ok_or("guest-exec returned no pid")?;
        let deadline = Instant::now() + timeout;
        loop {
            let status = self.execute(
                "guest-exec-status",
                json!({ "pid": pid }),
                Duration::from_secs(10),
            )?;
            if status["exited"].as_bool() == Some(true) {
                return Ok(GuestCommandResult {
                    channel: "qga",
                    exit_code: status["exitcode"].as_i64(),
                    stdout: decode_field(&status, "out-data")?,
                    stderr: decode_field(&status, "err-data")?,
                });
            }
            if Instant::now() >= deadline {
                return Err(format!("guest command did not finish within {timeout:?}"));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

fn decode_field(status: &Value, field: &str) -> Result<String, String> {
    match status.get(field).and_then(Value::as_str) {
        None => Ok(String::new()),
        Some(b64) => base64_decode(b64)
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .ok_or_else(|| format!("invalid base64 in {field}")),
    }
}

pub use avm_qemu::ipc::LocalStream;

/// Connects to the QGA UNIX-domain socket served by QEMU (Linux and Windows
/// hosts, see ADR-0008).
pub fn connect_local(path: &Path) -> Result<QgaClient<LocalStream>, String> {
    avm_qemu::ipc::connect(path).map(QgaClient::new)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    struct Scripted {
        input: Cursor<Vec<u8>>,
        output: Vec<u8>,
    }

    impl Read for Scripted {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.input.read(buf)
        }
    }

    impl Write for Scripted {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.output.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn syncs_and_executes() {
        let input = [
            "\u{ff}{\"return\": 999}",
            "{\"return\": 1}",
            "{\"return\": {\"pid\": 42}}",
            "{\"return\": {\"exited\": false}}",
            "{\"return\": {\"exited\": true, \"exitcode\": 0, \"out-data\": \"TGludXgK\"}}",
        ]
        .join("\n")
            + "\n";
        let stream = Scripted {
            input: Cursor::new(input.into_bytes()),
            output: Vec::new(),
        };
        let mut qga = QgaClient::new(stream);
        qga.wait_ready(Duration::from_secs(5)).unwrap();
        let result = qga
            .exec(
                &GuestCommand::new("/usr/bin/uname", &["-s"]),
                Duration::from_secs(5),
            )
            .unwrap();
        assert_eq!(result.exit_code, Some(0));
        assert_eq!(result.stdout, "Linux\n");
        assert_eq!(result.channel, "qga");

        let sent = String::from_utf8(qga.reader.get_ref().output.clone()).unwrap();
        let sent: Vec<Value> = sent
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(
            sent[1],
            json!({"execute": "guest-exec",
                   "arguments": {"path": "/usr/bin/uname", "arg": ["-s"], "capture-output": true}})
        );
        assert_eq!(
            sent[2],
            json!({"execute": "guest-exec-status", "arguments": {"pid": 42}})
        );
    }
}
