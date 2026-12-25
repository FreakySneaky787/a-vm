// SPDX-License-Identifier: Apache-2.0

//! Minimal QEMU Machine Protocol (QMP) client.
//!
//! QMP is newline-delimited JSON. The client performs the capabilities
//! handshake, executes commands, and collects asynchronous events that arrive
//! between replies. The transport is local only (a UNIX socket in the run
//! directory); QMP is never exposed over TCP.

use std::fmt;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// Default per-command timeout.
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);

/// Delivered events kept for [`QmpClient::event_names`] and
/// [`QmpClient::wait_event`] once [`QmpClient::next_event`] is used.
const MAX_DELIVERED_EVENTS: usize = 256;

#[derive(Debug, Clone, PartialEq)]
pub struct QmpEvent {
    pub name: String,
    pub data: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QmpError {
    Io(String),
    Timeout(String),
    Closed,
    Protocol(String),
    Command { class: String, desc: String },
    Unsupported(String),
}

impl fmt::Display for QmpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            QmpError::Io(m) => write!(f, "QMP I/O error: {m}"),
            QmpError::Timeout(m) => write!(f, "QMP timeout: {m}"),
            QmpError::Closed => f.write_str("QMP connection closed"),
            QmpError::Protocol(m) => write!(f, "QMP protocol error: {m}"),
            QmpError::Command { class, desc } => write!(f, "QMP command failed: {class}: {desc}"),
            QmpError::Unsupported(m) => write!(f, "QMP unsupported: {m}"),
        }
    }
}

impl std::error::Error for QmpError {}

/// A connected QMP session over any byte stream.
///
/// Streams with a read timeout must report it as `WouldBlock`/`TimedOut`;
/// the client then re-checks its deadline and keeps partial lines buffered.
pub struct QmpClient<S: Read + Write> {
    reader: BufReader<S>,
    partial: Vec<u8>,
    events: Vec<QmpEvent>,
    /// Events before this index have been returned by [`QmpClient::next_event`].
    delivered: usize,
    greeting: Value,
    /// The id of the last command. QEMU repeats it in the answer, so that an
    /// answer that comes after its timeout is not taken for the next one.
    last_id: u64,
}

impl<S: Read + Write> QmpClient<S> {
    /// Reads the greeting and negotiates capabilities.
    pub fn handshake(stream: S, timeout: Duration) -> Result<Self, QmpError> {
        let mut client = QmpClient {
            reader: BufReader::new(stream),
            partial: Vec::new(),
            events: Vec::new(),
            delivered: 0,
            greeting: Value::Null,
            last_id: 0,
        };
        let deadline = Instant::now() + timeout;
        let greeting = client.read_message(deadline)?;
        if greeting.get("QMP").is_none() {
            return Err(QmpError::Protocol(format!(
                "unexpected greeting: {greeting}"
            )));
        }
        client.greeting = greeting;
        client.execute("qmp_capabilities", None, timeout)?;
        Ok(client)
    }

    /// QEMU version from the greeting as `major.minor.micro`, if present.
    pub fn qemu_version(&self) -> Option<String> {
        let v = &self.greeting["QMP"]["version"]["qemu"];
        Some(format!(
            "{}.{}.{}",
            v["major"].as_u64()?,
            v["minor"].as_u64()?,
            v["micro"].as_u64()?
        ))
    }

    fn read_message(&mut self, deadline: Instant) -> Result<Value, QmpError> {
        loop {
            match self.reader.read_until(b'\n', &mut self.partial) {
                Ok(0) => return Err(QmpError::Closed),
                Ok(_) if self.partial.ends_with(b"\n") => {
                    let line = std::mem::take(&mut self.partial);
                    let text = String::from_utf8_lossy(&line);
                    let text = text.trim();
                    if text.is_empty() {
                        continue;
                    }
                    return serde_json::from_str(text)
                        .map_err(|e| QmpError::Protocol(format!("invalid JSON {text:?}: {e}")));
                }
                Ok(_) => return Err(QmpError::Closed), // EOF in the middle of a line
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    if Instant::now() >= deadline {
                        return Err(QmpError::Timeout("no message before deadline".into()));
                    }
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(QmpError::Io(e.to_string())),
            }
        }
    }

    fn stash_event(&mut self, msg: &Value) -> bool {
        match msg.get("event").and_then(Value::as_str) {
            Some(name) => {
                self.events.push(QmpEvent {
                    name: name.to_owned(),
                    data: msg.get("data").cloned().unwrap_or(Value::Null),
                });
                true
            }
            None => false,
        }
    }

    /// Executes `command` and returns its `return` value.
    pub fn execute(
        &mut self,
        command: &str,
        arguments: Option<Value>,
        timeout: Duration,
    ) -> Result<Value, QmpError> {
        self.last_id += 1;
        let id = json!(self.last_id);
        let mut request = json!({ "execute": command, "id": id });
        if let Some(args) = arguments {
            request["arguments"] = args;
        }
        let mut line = request.to_string();
        line.push('\n');
        let stream = self.reader.get_mut();
        stream
            .write_all(line.as_bytes())
            .map_err(|e| match e.kind() {
                ErrorKind::BrokenPipe | ErrorKind::ConnectionReset => QmpError::Closed,
                _ => QmpError::Io(e.to_string()),
            })?;
        stream.flush().map_err(|e| QmpError::Io(e.to_string()))?;

        let deadline = Instant::now() + timeout;
        loop {
            let msg = self.read_message(deadline)?;
            if self.stash_event(&msg) || msg.get("id").is_some_and(|other| *other != id) {
                continue;
            }
            if let Some(ret) = msg.get("return") {
                return Ok(ret.clone());
            }
            if let Some(err) = msg.get("error") {
                return Err(QmpError::Command {
                    class: err["class"].as_str().unwrap_or("unknown").to_owned(),
                    desc: err["desc"].as_str().unwrap_or("").to_owned(),
                });
            }
            return Err(QmpError::Protocol(format!("unexpected message: {msg}")));
        }
    }

    /// Returns the VM run state reported by `query-status` (e.g. `running`).
    pub fn query_status(&mut self) -> Result<String, QmpError> {
        let ret = self.execute("query-status", None, COMMAND_TIMEOUT)?;
        ret.get("status")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| QmpError::Protocol(format!("query-status without status: {ret}")))
    }

    /// Waits for the event `name`, including events already received.
    pub fn wait_event(&mut self, name: &str, timeout: Duration) -> Result<QmpEvent, QmpError> {
        if let Some(pos) = self.events.iter().position(|e| e.name == name) {
            return Ok(self.events[pos].clone());
        }
        let deadline = Instant::now() + timeout;
        loop {
            let msg = self.read_message(deadline)?;
            if self.stash_event(&msg) {
                let last = self.events.last().cloned();
                if let Some(event) = last.filter(|e| e.name == name) {
                    return Ok(event);
                }
            }
        }
    }

    /// Returns the next event not yet returned by this method, waiting at
    /// most `timeout`. Events that arrived while a command was executing are
    /// returned first, in order. `Ok(None)` means no event arrived in time.
    pub fn next_event(&mut self, timeout: Duration) -> Result<Option<QmpEvent>, QmpError> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(event) = self.events.get(self.delivered) {
                let event = event.clone();
                self.delivered += 1;
                // A supervisor reads events for the whole life of a VM; keep
                // only a bounded history of the delivered ones.
                if self.delivered > MAX_DELIVERED_EVENTS {
                    let drop = self.delivered - MAX_DELIVERED_EVENTS;
                    self.events.drain(..drop);
                    self.delivered -= drop;
                }
                return Ok(Some(event));
            }
            match self.read_message(deadline) {
                Ok(msg) => {
                    // A late answer: its command has given up already.
                    if !self.stash_event(&msg) && msg.get("id").is_none() {
                        return Err(QmpError::Protocol(format!(
                            "unexpected message outside a command: {msg}"
                        )));
                    }
                }
                Err(QmpError::Timeout(_)) => return Ok(None),
                Err(e) => return Err(e),
            }
        }
    }

    /// Sends one key press (QEMU `QKeyCode`, e.g. `spc` or `ret`), or a
    /// chord of several joined with `-` (`shift-s`, `ctrl-alt-f2`), all held
    /// together.
    pub fn send_key(&mut self, keys: &str) -> Result<(), QmpError> {
        let codes: Vec<&str> = keys.split('-').collect();
        if codes
            .iter()
            .any(|c| c.is_empty() || !c.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        {
            return Err(QmpError::Protocol(format!("invalid key code {keys:?}")));
        }
        let keys: Vec<Value> = codes
            .iter()
            .map(|c| json!({ "type": "qcode", "data": c }))
            .collect();
        self.execute("send-key", Some(json!({ "keys": keys })), COMMAND_TIMEOUT)
            .map(|_| ())
    }

    /// Hands events of the mouse and the keyboard to the guest (QAPI
    /// `InputEvent`), all at once.
    pub fn input_send_event(&mut self, events: Vec<Value>) -> Result<(), QmpError> {
        self.execute(
            "input-send-event",
            Some(json!({ "events": events })),
            COMMAND_TIMEOUT,
        )
        .map(|_| ())
    }

    /// Saves the guest display as PNG.
    pub fn screendump_png(&mut self, path: &Path) -> Result<(), QmpError> {
        let file = path
            .to_str()
            .ok_or_else(|| QmpError::Protocol("screendump path is not UTF-8".into()))?;
        self.execute(
            "screendump",
            Some(json!({ "filename": file, "format": "png" })),
            COMMAND_TIMEOUT,
        )
        .map(|_| ())
    }

    /// Names of all events received so far, in order.
    pub fn event_names(&self) -> Vec<String> {
        self.events.iter().map(|e| e.name.clone()).collect()
    }
}

pub use crate::ipc::LocalStream;

/// Connects to a QMP UNIX-domain socket created by QEMU, retrying until QEMU
/// has created it or `timeout` expires. Works on Linux and on Windows
/// (AF_UNIX, see ADR-0008).
pub fn connect_local(path: &Path, timeout: Duration) -> Result<QmpClient<LocalStream>, QmpError> {
    let deadline = Instant::now() + timeout;
    let stream = crate::ipc::connect_with_retry(path, deadline).map_err(QmpError::Io)?;
    let remaining = deadline
        .saturating_duration_since(Instant::now())
        .max(COMMAND_TIMEOUT);
    QmpClient::handshake(stream, remaining)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// Scripted stream: reads come from `input`, writes are recorded.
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

    fn scripted(lines: &[&str]) -> Scripted {
        let mut input = lines.join("\n");
        input.push('\n');
        Scripted {
            input: Cursor::new(input.into_bytes()),
            output: Vec::new(),
        }
    }

    const GREETING: &str = r#"{"QMP": {"version": {"qemu": {"micro": 3, "minor": 1, "major": 11}}, "capabilities": []}}"#;

    #[test]
    fn handshake_and_query_status() {
        let stream = scripted(&[
            GREETING,
            r#"{"return": {}}"#,
            r#"{"event": "RESUME", "data": {}, "timestamp": {"seconds": 1, "microseconds": 2}}"#,
            r#"{"return": {"running": true, "status": "running"}}"#,
        ]);
        let mut qmp = QmpClient::handshake(stream, COMMAND_TIMEOUT).unwrap();
        assert_eq!(qmp.qemu_version().as_deref(), Some("11.1.3"));
        assert_eq!(qmp.query_status().unwrap(), "running");
        assert_eq!(qmp.event_names(), ["RESUME"]);

        let sent = String::from_utf8(qmp.reader.get_ref().output.clone()).unwrap();
        let sent: Vec<Value> = sent
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(sent[0], json!({"execute": "qmp_capabilities", "id": 1}));
        assert_eq!(sent[1], json!({"execute": "query-status", "id": 2}));
    }

    #[test]
    fn a_late_answer_is_not_taken_for_another_one() {
        let stream = scripted(&[
            GREETING,
            r#"{"return": {}, "id": 1}"#,
            // To a command that nobody waits for any more.
            r#"{"return": {"status": "late"}, "id": 1}"#,
            r#"{"error": {"class": "GenericError", "desc": "late"}, "id": 1}"#,
            r#"{"return": {"running": true, "status": "running"}, "id": 2}"#,
            r#"{"return": {}, "id": 2}"#,
            r#"{"event": "STOP"}"#,
        ]);
        let mut qmp = QmpClient::handshake(stream, COMMAND_TIMEOUT).unwrap();
        assert_eq!(qmp.query_status().unwrap(), "running");
        let event = qmp.next_event(COMMAND_TIMEOUT).unwrap().unwrap();
        assert_eq!(event.name, "STOP");
    }

    #[test]
    fn reports_command_errors() {
        let stream = scripted(&[
            GREETING,
            r#"{"return": {}}"#,
            r#"{"error": {"class": "CommandNotFound", "desc": "The command nope has not been found"}}"#,
        ]);
        let mut qmp = QmpClient::handshake(stream, COMMAND_TIMEOUT).unwrap();
        let err = qmp.execute("nope", None, COMMAND_TIMEOUT).unwrap_err();
        assert_eq!(
            err,
            QmpError::Command {
                class: "CommandNotFound".into(),
                desc: "The command nope has not been found".into()
            }
        );
    }

    #[test]
    fn waits_for_events_including_buffered_ones() {
        let stream = scripted(&[
            GREETING,
            r#"{"return": {}}"#,
            r#"{"event": "POWERDOWN"}"#,
            r#"{"return": {}}"#,
            r#"{"event": "SHUTDOWN", "data": {"guest": true, "reason": "guest-shutdown"}}"#,
        ]);
        let mut qmp = QmpClient::handshake(stream, COMMAND_TIMEOUT).unwrap();
        qmp.execute("system_powerdown", None, COMMAND_TIMEOUT)
            .unwrap();
        assert_eq!(
            qmp.wait_event("POWERDOWN", COMMAND_TIMEOUT).unwrap().name,
            "POWERDOWN"
        );
        let shutdown = qmp.wait_event("SHUTDOWN", COMMAND_TIMEOUT).unwrap();
        assert_eq!(shutdown.data["reason"], "guest-shutdown");
        assert_eq!(
            qmp.wait_event("NEVER", COMMAND_TIMEOUT),
            Err(QmpError::Closed)
        );
    }

    #[test]
    fn next_event_returns_each_event_once_in_order() {
        let stream = scripted(&[
            GREETING,
            r#"{"return": {}}"#,
            r#"{"event": "STOP"}"#,
            r#"{"return": {}}"#,
            r#"{"event": "RESUME"}"#,
        ]);
        let mut qmp = QmpClient::handshake(stream, COMMAND_TIMEOUT).unwrap();
        qmp.execute("stop", None, COMMAND_TIMEOUT).unwrap();
        // STOP arrived during the command and is buffered.
        assert_eq!(
            qmp.next_event(COMMAND_TIMEOUT).unwrap().unwrap().name,
            "STOP"
        );
        assert_eq!(
            qmp.next_event(COMMAND_TIMEOUT).unwrap().unwrap().name,
            "RESUME"
        );
        assert_eq!(qmp.next_event(COMMAND_TIMEOUT), Err(QmpError::Closed));
        assert_eq!(qmp.event_names(), ["STOP", "RESUME"]);
    }

    #[test]
    fn next_event_bounds_its_history() {
        let mut lines = vec![GREETING, r#"{"return": {}}"#];
        let event = r#"{"event": "RTC_CHANGE"}"#;
        lines.extend(std::iter::repeat_n(event, MAX_DELIVERED_EVENTS + 10));
        let mut qmp = QmpClient::handshake(scripted(&lines), COMMAND_TIMEOUT).unwrap();
        for _ in 0..MAX_DELIVERED_EVENTS + 10 {
            assert!(qmp.next_event(COMMAND_TIMEOUT).unwrap().is_some());
        }
        assert_eq!(qmp.event_names().len(), MAX_DELIVERED_EVENTS);
    }

    #[test]
    fn sends_keys_as_qcodes() {
        let stream = scripted(&[GREETING, r#"{"return": {}}"#, r#"{"return": {}}"#]);
        let mut qmp = QmpClient::handshake(stream, COMMAND_TIMEOUT).unwrap();
        qmp.send_key("spc").unwrap();
        assert!(qmp.send_key("spc\"); quit").is_err());
        let sent = String::from_utf8(qmp.reader.get_ref().output.clone()).unwrap();
        let last: Value = serde_json::from_str(sent.lines().last().unwrap()).unwrap();
        assert_eq!(
            last,
            json!({"execute": "send-key", "id": 2, "arguments": {"keys": [{"type": "qcode", "data": "spc"}]}})
        );
    }

    #[test]
    fn send_key_sends_a_chord_as_one_command() {
        let stream = scripted(&[GREETING, r#"{"return": {}}"#, r#"{"return": {}}"#]);
        let mut qmp = QmpClient::handshake(stream, COMMAND_TIMEOUT).unwrap();
        qmp.send_key("shift-s").unwrap();
        assert!(qmp.send_key("shift--s").is_err());
        assert!(qmp.send_key("-s").is_err());
        let sent = String::from_utf8(qmp.reader.get_ref().output.clone()).unwrap();
        let last: Value = serde_json::from_str(sent.lines().last().unwrap()).unwrap();
        assert_eq!(
            last,
            json!({"execute": "send-key", "id": 2, "arguments": {"keys": [
                {"type": "qcode", "data": "shift"}, {"type": "qcode", "data": "s"}]}})
        );
    }

    #[test]
    fn input_events_go_out_as_one_command() {
        let stream = scripted(&[GREETING, r#"{"return": {}}"#, r#"{"return": {}}"#]);
        let mut qmp = QmpClient::handshake(stream, COMMAND_TIMEOUT).unwrap();
        let event = json!({"type": "abs", "data": {"axis": "x", "value": 5}});
        qmp.input_send_event(vec![event.clone()]).unwrap();
        let sent = String::from_utf8(qmp.reader.get_ref().output.clone()).unwrap();
        let last: Value = serde_json::from_str(sent.lines().last().unwrap()).unwrap();
        assert_eq!(
            last,
            json!({"execute": "input-send-event", "id": 2, "arguments": {"events": [event]}})
        );
    }

    #[test]
    fn rejects_non_qmp_greeting() {
        let stream = scripted(&[r#"{"hello": 1}"#]);
        assert!(matches!(
            QmpClient::handshake(stream, COMMAND_TIMEOUT),
            Err(QmpError::Protocol(_))
        ));
    }
}
