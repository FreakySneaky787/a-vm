// SPDX-License-Identifier: Apache-2.0

//! JSON-RPC 2.0 message types and the A-VM handshake (ADR-0011).

use std::fmt;

use avm_domain::ClientKind;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The `jsonrpc` member of every message.
pub const JSONRPC_VERSION: &str = "2.0";

/// A-VM IPC protocol version. A server rejects clients with another major
/// version; minor versions only add optional fields and methods.
pub const PROTOCOL_MAJOR: u32 = 1;
pub const PROTOCOL_MINOR: u32 = 51;

/// Largest message, without the trailing newline. Bulk data (console
/// frames, files) never goes through JSON-RPC messages; the exceptions are
/// in the answers of `avmd`, see [`MAX_SERVER_MESSAGE_BYTES`].
pub const MAX_MESSAGE_BYTES: usize = 1 << 20;

/// Largest message `avmd` sends (responses and notifications). Larger than
/// [`MAX_MESSAGE_BYTES`] because the result of `guest.exec` keeps up to
/// 16 MiB of each output stream, in base64 (ADR-0021), and `vm.screen`,
/// `vm.input`, `guest.login`, `guest.open`, `picture.cut` and `test.picture`
/// answer with a picture, a PNG in base64 (ADR-0043, ADR-0044). Requests to
/// `avmd` stay within [`MAX_MESSAGE_BYTES`].
pub const MAX_SERVER_MESSAGE_BYTES: usize = 48 << 20;

/// Method name of the mandatory first request.
pub const HANDSHAKE_METHOD: &str = "handshake";

/// `"<major>.<minor>"` of the current protocol, e.g. `"1.1"`.
pub fn protocol_version() -> String {
    format!("{PROTOCOL_MAJOR}.{PROTOCOL_MINOR}")
}

/// Parses `"<major>.<minor>"`.
pub fn parse_protocol_version(s: &str) -> Option<(u32, u32)> {
    let (major, minor) = s.split_once('.')?;
    let parse = |p: &str| {
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
            None
        } else {
            p.parse().ok()
        }
    };
    Some((parse(major)?, parse(minor)?))
}

/// Error codes. The negative range below -32000 is reserved by JSON-RPC.
pub mod codes {
    pub const PARSE_ERROR: i64 = -32700;
    pub const INVALID_REQUEST: i64 = -32600;
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INVALID_PARAMS: i64 = -32602;
    pub const INTERNAL_ERROR: i64 = -32603;
    /// The first request was not `handshake`.
    pub const HANDSHAKE_REQUIRED: i64 = -32001;
    /// The instance token is missing or wrong.
    pub const UNAUTHORIZED: i64 = -32002;
    /// The client speaks another protocol major version.
    pub const UNSUPPORTED_PROTOCOL: i64 = -32003;
    /// The VM, disk or other resource does not exist.
    pub const NOT_FOUND: i64 = -32010;
    /// The request conflicts with existing data (duplicate name, attached disk).
    pub const CONFLICT: i64 = -32011;
    /// The resource is in the wrong state, e.g. a running VM.
    pub const INVALID_STATE: i64 = -32012;
    /// An external step such as `qemu-img` failed.
    pub const OPERATION_FAILED: i64 = -32013;
    /// The caller may not do this: MCP is disabled, or the operation is
    /// user-only (ADR-0027).
    pub const NOT_ALLOWED: i64 = -32014;
}

/// A request. Notifications (requests without `id`) are not accepted from
/// clients; A-VM only sends them from server to client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub jsonrpc: String,
    pub id: u64,
    pub method: String,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub params: Value,
}

impl Request {
    pub fn new(id: u64, method: impl Into<String>, params: Value) -> Self {
        Request {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id,
            method: method.into(),
            params,
        }
    }
}

/// A response: exactly one of `result` and `error` is present. `id` is
/// `None` only when the request could not be parsed. Methods never return a
/// bare `null` result; they return an object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    pub jsonrpc: String,
    pub id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl Response {
    pub fn ok(id: u64, result: Value) -> Self {
        Response {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id: Some(id),
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: Option<u64>, error: RpcError) -> Self {
        Response {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id,
            result: None,
            error: Some(error),
        }
    }
}

/// A notification from `avmd` to a client: a message without `id`, never
/// answered. Clients receive them only after subscribing (protocol 1.2:
/// `events.subscribe`, then `vm.state_changed`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Notification {
    pub jsonrpc: String,
    pub method: String,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub params: Value,
}

impl Notification {
    pub fn new(method: impl Into<String>, params: Value) -> Self {
        Notification {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            method: method.into(),
            params,
        }
    }
}

/// A JSON-RPC error object. Messages must not contain secrets.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        RpcError {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub fn method_not_found(method: &str) -> Self {
        RpcError::new(
            codes::METHOD_NOT_FOUND,
            format!("unknown method {method:?}"),
        )
    }
}

impl fmt::Display for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (code {})", self.message, self.code)
    }
}

impl std::error::Error for RpcError {}

/// Parameters of `handshake`. Unknown fields are ignored so that later minor
/// versions can add optional fields.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct HandshakeParams {
    /// `"<major>.<minor>"`.
    pub protocol: String,
    pub client: ClientKind,
    pub client_version: String,
    /// The instance token (64 hex digits). Never logged.
    pub token: String,
    /// MCP clients: the agent's project directory (ADR-0027). Since 1.23.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_dir: Option<String>,
    /// MCP clients: the agent's self-reported name and version. Since 1.23.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentInfo>,
}

/// An agent's self-reported identity (MCP `clientInfo`). Shown to people in
/// the audit log; never used for decisions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentInfo {
    pub name: String,
    #[serde(default)]
    pub version: String,
}

impl AgentInfo {
    /// Longest name or version kept; longer ones are cut.
    pub const MAX_LEN: usize = 64;

    /// Keeps printable characters only and cuts both fields to
    /// [`Self::MAX_LEN`] characters, so the values are safe to log.
    pub fn sanitized(name: &str, version: &str) -> AgentInfo {
        let clean = |s: &str| -> String {
            s.chars()
                .filter(|c| !c.is_control())
                .take(Self::MAX_LEN)
                .collect::<String>()
                .trim()
                .to_owned()
        };
        AgentInfo {
            name: clean(name),
            version: clean(version),
        }
    }
}

impl fmt::Display for AgentInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.version.is_empty() {
            f.write_str(&self.name)
        } else {
            write!(f, "{} {}", self.name, self.version)
        }
    }
}

impl fmt::Debug for HandshakeParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HandshakeParams")
            .field("protocol", &self.protocol)
            .field("client", &self.client)
            .field("client_version", &self.client_version)
            .field("token", &"<redacted>")
            .field("project_dir", &self.project_dir)
            .field("agent", &self.agent)
            .finish()
    }
}

/// Result of a successful `handshake`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HandshakeResult {
    pub protocol: String,
    /// Always `"avmd"`.
    pub server: String,
    pub server_version: String,
    pub pid: u32,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn protocol_versions_parse_strictly() {
        assert_eq!(
            parse_protocol_version(&protocol_version()),
            Some((PROTOCOL_MAJOR, PROTOCOL_MINOR))
        );
        assert_eq!(parse_protocol_version("12.34"), Some((12, 34)));
        for bad in ["1", "1.", ".0", "1.0.0", "a.0", "+1.0", "1.-0", ""] {
            assert_eq!(parse_protocol_version(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn request_round_trips_and_omits_null_params() {
        let req = Request::new(7, "ping", Value::Null);
        let text = serde_json::to_string(&req).unwrap();
        assert_eq!(text, r#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#);
        assert_eq!(serde_json::from_str::<Request>(&text).unwrap(), req);
    }

    #[test]
    fn responses_carry_result_or_error() {
        let ok = serde_json::to_value(Response::ok(1, json!({"pong": true}))).unwrap();
        assert_eq!(ok, json!({"jsonrpc":"2.0","id":1,"result":{"pong":true}}));
        let err = serde_json::to_value(Response::err(None, RpcError::new(-1, "x"))).unwrap();
        assert_eq!(
            err,
            json!({"jsonrpc":"2.0","id":null,"error":{"code":-1,"message":"x"}})
        );
    }

    #[test]
    fn notifications_have_no_id() {
        let n = Notification::new("vm.state_changed", json!({"state": "running"}));
        let v = serde_json::to_value(&n).unwrap();
        assert_eq!(
            v,
            json!({"jsonrpc":"2.0","method":"vm.state_changed","params":{"state":"running"}})
        );
    }

    #[test]
    fn handshake_debug_redacts_the_token() {
        let p = HandshakeParams {
            protocol: protocol_version(),
            client: ClientKind::Cli,
            client_version: "0.0.1".into(),
            token: "secret-token-value".into(),
            project_dir: None,
            agent: None,
        };
        let dbg = format!("{p:?}");
        assert!(!dbg.contains("secret-token-value"), "{dbg}");
        assert!(dbg.contains("<redacted>"));
    }

    #[test]
    fn handshake_ignores_unknown_fields() {
        let p: HandshakeParams = serde_json::from_value(json!({
            "protocol": "1.3", "client": "mcp", "client_version": "9",
            "token": "t", "future_field": 1
        }))
        .unwrap();
        assert_eq!(p.client, ClientKind::Mcp);
        assert_eq!((p.project_dir, p.agent), (None, None));
    }

    #[test]
    fn handshake_carries_the_agent_only_when_known() {
        let mut p = HandshakeParams {
            protocol: protocol_version(),
            client: ClientKind::Cli,
            client_version: "1".into(),
            token: "t".into(),
            project_dir: None,
            agent: None,
        };
        let v = serde_json::to_value(&p).unwrap();
        assert!(v.get("agent").is_none() && v.get("project_dir").is_none());
        p.agent = Some(AgentInfo::sanitized("claude-code", "2.1"));
        p.project_dir = Some("/src/app".into());
        let back: HandshakeParams = serde_json::from_value(json!(p)).unwrap();
        assert_eq!(back, p);
        assert_eq!(back.agent.unwrap().to_string(), "claude-code 2.1");
    }

    #[test]
    fn agent_info_is_cut_and_cleaned() {
        let a = AgentInfo::sanitized(" bad\nname\u{1b}[31m ", &"9".repeat(200));
        assert_eq!(a.name, "badname[31m");
        assert_eq!(a.version.len(), AgentInfo::MAX_LEN);
        assert_eq!(AgentInfo::sanitized("x", "").to_string(), "x");
    }
}
