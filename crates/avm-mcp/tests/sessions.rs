// SPDX-License-Identifier: Apache-2.0

//! Replays recorded MCP sessions (`tests/sessions/*.jsonl`) against the
//! server with a fake `avmd`, and checks what the server tells `avmd`.

use std::time::Duration;

use avm_ipc::AgentInfo;
use avm_mcp::protocol::{LEGACY_VERSIONS, META_SERVER_INFO};
use avm_mcp::{Avmd, AvmdError, Server};
use serde_json::{Value, json};

/// Answers `doctor` with a fixed report and records every call.
#[derive(Default)]
struct FakeAvmd {
    calls: Vec<(Option<AgentInfo>, String)>,
    refuse: Option<String>,
}

impl Avmd for FakeAvmd {
    fn call(
        &mut self,
        agent: Option<&AgentInfo>,
        method: &str,
        _params: Value,
        _timeout: Duration,
    ) -> Result<Value, AvmdError> {
        self.calls.push((agent.cloned(), method.to_owned()));
        if let Some(message) = &self.refuse {
            return Err(AvmdError {
                message: message.clone(),
            });
        }
        match method {
            "doctor" => Ok(json!({
                "ok": true,
                "checks": [
                    {"name": "qemu", "status": "ok", "summary": "QEMU 11.1.3", "hint": null},
                    {"name": "guest-agent", "status": "warn",
                     "summary": "no pinned agent package",
                     "hint": "run scripts/fetch-qemu-guest-agent-debian.sh"}
                ]
            })),
            other => panic!("unexpected avmd call {other}"),
        }
    }
}

/// Every member of `want` is in `got` with the same value; arrays have the
/// same length and match element by element.
fn contains(got: &Value, want: &Value) -> bool {
    match (got, want) {
        (Value::Object(g), Value::Object(w)) => w
            .iter()
            .all(|(k, wv)| g.get(k).is_some_and(|gv| contains(gv, wv))),
        (Value::Array(g), Value::Array(w)) => {
            g.len() == w.len() && g.iter().zip(w).all(|(gv, wv)| contains(gv, wv))
        }
        _ => got == want,
    }
}

fn replay(file: &str, server: &mut Server<FakeAvmd>) {
    let path = format!("{}/tests/sessions/{file}", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(&path).unwrap();
    let mut pending: Vec<Value> = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let n = n + 1;
        if let Some(sent) = line.strip_prefix("> ") {
            assert!(
                pending.is_empty(),
                "{file}:{n}: unconsumed responses {pending:?}"
            );
            pending.extend(server.handle(sent));
        } else if let Some(expected) = line.strip_prefix("< ") {
            let want: Value = serde_json::from_str(expected)
                .unwrap_or_else(|e| panic!("{file}:{n}: bad expectation: {e}"));
            assert!(
                !pending.is_empty(),
                "{file}:{n}: no response; expected {want}"
            );
            let got = pending.remove(0);
            assert!(
                contains(&got, &want),
                "{file}:{n}:\n got  {got}\n want {want}"
            );
        } else {
            assert!(
                line.is_empty() || line.starts_with('#'),
                "{file}:{n}: {line}"
            );
        }
    }
    assert!(
        pending.is_empty(),
        "{file}: unexpected responses {pending:?}"
    );
}

#[test]
fn legacy_session_replays() {
    let mut server = Server::new(FakeAvmd::default());
    replay("legacy-2025-11-25.jsonl", &mut server);
    // avmd learns which agent calls: from initialize's clientInfo.
    let agent = AgentInfo::sanitized("claude-code", "2.1.0");
    assert_eq!(
        server.avmd().calls,
        [(Some(agent.clone()), "doctor".to_owned())]
    );
    assert_eq!(server.agent(), Some(&agent));
}

#[test]
fn modern_session_replays() {
    let mut server = Server::new(FakeAvmd::default());
    replay("modern-2026-07-28.jsonl", &mut server);
    let agent = AgentInfo::sanitized("some-agent", "0.9");
    assert_eq!(server.avmd().calls, [(Some(agent), "doctor".to_owned())]);
}

#[test]
fn legacy_clients_get_a_revision_we_speak() {
    for (asked, answered) in [
        ("2025-06-18", "2025-06-18"),
        ("2025-03-26", LEGACY_VERSIONS[0]),
        ("2026-07-28", LEGACY_VERSIONS[0]),
    ] {
        let mut server = Server::new(FakeAvmd::default());
        let r = server
            .handle(
                &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": {"protocolVersion": asked, "capabilities": {}}})
                .to_string(),
            )
            .unwrap();
        assert_eq!(r["result"]["protocolVersion"], answered, "{asked}");
        assert!(r["result"].get("resultType").is_none());
    }
}

#[test]
fn modern_results_name_the_server_and_legacy_ones_do_not() {
    let meta = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {}
    });
    let mut server = Server::new(FakeAvmd::default());
    let r = server
        .handle(
            &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list",
            "params": {"_meta": meta}})
            .to_string(),
        )
        .unwrap();
    assert_eq!(
        r["result"]["_meta"][META_SERVER_INFO]["version"],
        env!("CARGO_PKG_VERSION")
    );
    server.handle(
        r#"{"jsonrpc":"2.0","id":2,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#,
    );
    let r = server
        .handle(r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#)
        .unwrap();
    assert!(r["result"].get("_meta").is_none() && r["result"].get("ttlMs").is_none());
    // A modern request is still served statelessly after a legacy opening.
    let r = server
        .handle(
            &json!({"jsonrpc": "2.0", "id": 4, "method": "tools/list",
            "params": {"_meta": meta}})
            .to_string(),
        )
        .unwrap();
    assert_eq!(r["result"]["resultType"], "complete");
}

#[test]
fn refusals_from_avmd_are_tool_errors() {
    let mut server = Server::new(FakeAvmd {
        refuse: Some("A-VM's MCP access is disabled; enable it with `avm mcp enable`".into()),
        ..FakeAvmd::default()
    });
    server.handle(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#,
    );
    let r = server
        .handle(r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"host_doctor"}}"#)
        .unwrap();
    assert_eq!(r["result"]["isError"], true);
    assert!(
        r["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("avm mcp enable")
    );
    // No agent was named, so none is passed on.
    assert_eq!(server.avmd().calls[0].0, None);
}

#[test]
fn every_tool_result_matches_its_output_schema_shape() {
    let mut server = Server::new(FakeAvmd::default());
    server.handle(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#,
    );
    let list = server
        .handle(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#)
        .unwrap();
    let doctor = &list["result"]["tools"][0];
    let r = server
        .handle(r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"host_doctor"}}"#)
        .unwrap();
    let structured = &r["result"]["structuredContent"];
    for field in doctor["outputSchema"]["required"].as_array().unwrap() {
        assert!(structured.get(field.as_str().unwrap()).is_some(), "{field}");
    }
    // The second text block is the structured value as JSON.
    let text = r["result"]["content"][1]["text"].as_str().unwrap();
    assert_eq!(&serde_json::from_str::<Value>(text).unwrap(), structured);
}
