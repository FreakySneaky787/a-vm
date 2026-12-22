// SPDX-License-Identifier: Apache-2.0

//! `serve` while a tool runs: the agent's `notifications/cancelled` reaches
//! the running `guest_exec`, which cancels the command in `avmd`; the
//! cancelled call gets no answer, and the next request is answered.

use std::io::{BufReader, Cursor};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use avm_ipc::AgentInfo;
use avm_mcp::{Avmd, AvmdError, Server, SideCall, serve};
use serde_json::{Value, json};

/// Runs `guest.exec` until it is asked to cancel it (at most 10 s).
#[derive(Clone, Default)]
struct SlowExec {
    calls: Arc<Mutex<Vec<String>>>,
}

impl Avmd for SlowExec {
    fn call(
        &mut self,
        _agent: Option<&AgentInfo>,
        method: &str,
        _params: Value,
        _timeout: Duration,
    ) -> Result<Value, AvmdError> {
        self.calls.lock().unwrap().push(method.to_owned());
        panic!("unexpected avmd call {method}")
    }

    fn call_streaming(
        &mut self,
        _agent: Option<&AgentInfo>,
        method: &str,
        _params: Value,
        _timeout: Duration,
        on_notification: &mut dyn FnMut(&str, &Value) -> Option<SideCall>,
    ) -> Result<Value, AvmdError> {
        self.calls.lock().unwrap().push(method.to_owned());
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut notes = vec![("guest.exec_started", json!({"exec_id": "e1"}))];
        while Instant::now() < deadline {
            for (m, p) in notes.drain(..) {
                if let Some((side, _)) = on_notification(m, &p) {
                    self.calls.lock().unwrap().push(format!("side {side}"));
                    return Ok(json!({
                        "exec_id": "e1", "vm_id": "v1", "outcome": "cancelled", "seconds": 0.2,
                        "stdout": {"bytes": 0, "truncated": false},
                        "stderr": {"bytes": 0, "truncated": false}
                    }));
                }
            }
            std::thread::sleep(Duration::from_millis(20));
            notes.push((
                "guest.exec_progress",
                json!({"exec_id": "e1", "seconds": 1, "stdout_bytes": 0, "stderr_bytes": 0}),
            ));
        }
        Err(AvmdError {
            message: "never cancelled".into(),
        })
    }
}

#[test]
fn a_cancelled_tool_call_cancels_the_guest_command() {
    let lines = [
        json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
            "protocolVersion": "2025-11-25", "capabilities": {},
            "clientInfo": {"name": "t", "version": "1"}}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
            "name": "guest_exec", "arguments": {"vm": "web", "program": "sleep"},
            "_meta": {"progressToken": "p1"}}}),
        json!({"jsonrpc": "2.0", "method": "notifications/cancelled",
            "params": {"requestId": 1, "reason": "user stopped it"}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
    ];
    let input: String = lines.iter().map(|l| format!("{l}\n")).collect();
    let avmd = SlowExec::default();
    let calls = avmd.calls.clone();
    let mut server = Server::new(avmd);
    let mut output = Vec::new();
    serve(
        BufReader::new(Cursor::new(input.into_bytes())),
        &mut output,
        &mut server,
    )
    .unwrap();

    assert_eq!(*calls.lock().unwrap(), ["guest.exec", "side guest.cancel"]);
    let sent: Vec<Value> = String::from_utf8(output)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let ids: Vec<&Value> = sent.iter().filter_map(|m| m.get("id")).collect();
    assert_eq!(
        ids,
        [&json!(0), &json!(2)],
        "no answer to the cancelled call: {sent:?}"
    );
    let progress: Vec<&Value> = sent
        .iter()
        .filter(|m| m["method"] == "notifications/progress")
        .collect();
    assert_eq!(progress[0]["params"]["progressToken"], "p1");
    assert_eq!(progress[0]["params"]["message"], "command started");
}

#[test]
fn an_agent_that_goes_away_cancels_the_guest_command() {
    let lines = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
            "name": "guest_exec", "arguments": {"vm": "web", "program": "sleep"},
            "_meta": {"io.modelcontextprotocol/protocolVersion": "2026-07-28",
                      "io.modelcontextprotocol/clientCapabilities": {}}}}),
    ];
    let input: String = lines.iter().map(|l| format!("{l}\n")).collect();
    let avmd = SlowExec::default();
    let calls = avmd.calls.clone();
    let mut server = Server::new(avmd);
    let mut output = Vec::new();
    serve(
        BufReader::new(Cursor::new(input.into_bytes())),
        &mut output,
        &mut server,
    )
    .unwrap();
    assert_eq!(*calls.lock().unwrap(), ["guest.exec", "side guest.cancel"]);
}
