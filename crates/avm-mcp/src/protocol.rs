// SPDX-License-Identifier: Apache-2.0

//! MCP wire basics: protocol versions, `_meta` keys, error codes, message
//! classification and bounded line reading.

use std::io::{self, BufRead, Read};

use serde_json::{Map, Value, json};

/// Revisions served statelessly, newest first.
pub const MODERN_VERSIONS: &[&str] = &["2026-07-28"];

/// Revisions served after an `initialize`, newest first. The first one is
/// offered to a client that asks for a revision we do not speak.
pub const LEGACY_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18"];

pub const META_PROTOCOL_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
pub const META_CLIENT_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
pub const META_CLIENT_INFO: &str = "io.modelcontextprotocol/clientInfo";
pub const META_SERVER_INFO: &str = "io.modelcontextprotocol/serverInfo";

/// Longest accepted message. Agent requests are small; this bounds memory.
pub const MAX_MESSAGE_BYTES: usize = 4 << 20;

pub mod codes {
    pub const PARSE_ERROR: i64 = -32700;
    pub const INVALID_REQUEST: i64 = -32600;
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INVALID_PARAMS: i64 = -32602;
    pub const INTERNAL_ERROR: i64 = -32603;
    /// MCP 2026-07-28 `UnsupportedProtocolVersionError`.
    pub const UNSUPPORTED_PROTOCOL_VERSION: i64 = -32022;
}

/// A JSON-RPC error to send.
#[derive(Debug, Clone, PartialEq)]
pub struct Error {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

impl Error {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Error {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub fn invalid_params(message: impl Into<String>) -> Self {
        Error::new(codes::INVALID_PARAMS, message)
    }

    pub fn method_not_found(method: &str) -> Self {
        Error::new(
            codes::METHOD_NOT_FOUND,
            format!("unknown method {method:?}"),
        )
    }

    pub fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }
}

pub fn result_response(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

pub fn error_response(id: Value, error: &Error) -> Value {
    let mut e = Map::new();
    e.insert("code".into(), json!(error.code));
    e.insert("message".into(), json!(error.message));
    if let Some(data) = &error.data {
        e.insert("data".into(), data.clone());
    }
    json!({ "jsonrpc": "2.0", "id": id, "error": e })
}

/// What a line from the client is.
#[derive(Debug, PartialEq)]
pub enum Incoming {
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
    /// A response to a request of ours. This server sends none, so it is
    /// ignored.
    Response,
}

/// Classifies one message; a malformed one yields the error response to
/// send.
pub fn classify(line: &str) -> Result<Incoming, Value> {
    let value: Value = serde_json::from_str(line).map_err(|e| {
        error_response(
            Value::Null,
            &Error::new(codes::PARSE_ERROR, format!("invalid JSON: {e}")),
        )
    })?;
    let invalid =
        |id: Value, why: &str| error_response(id, &Error::new(codes::INVALID_REQUEST, why));
    let Value::Object(mut obj) = value else {
        let why = if value.is_array() {
            "JSON-RPC batches are not supported"
        } else {
            "a message must be a JSON object"
        };
        return Err(invalid(Value::Null, why));
    };
    let id = obj.remove("id");
    // MCP ids are strings or integers, never null.
    let id_ok = |id: &Value| id.is_string() || id.is_i64() || id.is_u64();
    if obj.get("jsonrpc") != Some(&json!("2.0")) {
        let id = id.filter(id_ok).unwrap_or(Value::Null);
        return Err(invalid(id, "jsonrpc must be \"2.0\""));
    }
    let params = obj.remove("params").unwrap_or(Value::Null);
    if !(params.is_null() || params.is_object()) {
        let id = id.filter(id_ok).unwrap_or(Value::Null);
        return Err(invalid(id, "params must be an object"));
    }
    match (obj.remove("method"), id) {
        (Some(Value::String(method)), None) => Ok(Incoming::Notification { method, params }),
        (Some(Value::String(method)), Some(id)) if id_ok(&id) => {
            Ok(Incoming::Request { id, method, params })
        }
        (Some(Value::String(_)), Some(_)) => Err(invalid(
            Value::Null,
            "a request id must be a string or an integer",
        )),
        (Some(_), id) => Err(invalid(
            id.filter(id_ok).unwrap_or(Value::Null),
            "method must be a string",
        )),
        (None, _) if obj.contains_key("result") || obj.contains_key("error") => {
            Ok(Incoming::Response)
        }
        (None, id) => Err(invalid(
            id.filter(id_ok).unwrap_or(Value::Null),
            "a message needs a method",
        )),
    }
}

/// One line read from the client.
#[derive(Debug, PartialEq)]
pub enum Line {
    Message(String),
    /// Longer than [`MAX_MESSAGE_BYTES`]; the rest of it was skipped.
    TooLong,
    NotUtf8,
    Eof,
}

/// Reads one newline-terminated message of at most `max` bytes. A final
/// line without a newline counts as a message.
pub fn read_line(input: &mut impl BufRead, max: usize) -> io::Result<Line> {
    let mut buf = Vec::new();
    let n = input
        .by_ref()
        .take(max as u64 + 1)
        .read_until(b'\n', &mut buf)?;
    if n == 0 {
        return Ok(Line::Eof);
    }
    if buf.last() == Some(&b'\n') {
        buf.pop();
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
    } else if buf.len() > max {
        // Skip to the end of the oversized line.
        loop {
            let mut skip = Vec::new();
            let k = input.by_ref().take(64 << 10).read_until(b'\n', &mut skip)?;
            if k == 0 || skip.last() == Some(&b'\n') {
                return Ok(Line::TooLong);
            }
        }
    }
    Ok(String::from_utf8(buf).map_or(Line::NotUtf8, Line::Message))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_notifications_and_responses_are_told_apart() {
        let r = classify(r#"{"jsonrpc":"2.0","id":"a","method":"tools/list"}"#).unwrap();
        assert_eq!(
            r,
            Incoming::Request {
                id: json!("a"),
                method: "tools/list".into(),
                params: Value::Null
            }
        );
        let n = classify(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).unwrap();
        assert!(matches!(n, Incoming::Notification { .. }));
        let r = classify(r#"{"jsonrpc":"2.0","id":3,"result":{}}"#).unwrap();
        assert_eq!(r, Incoming::Response);
    }

    #[test]
    fn malformed_messages_get_errors_with_the_id_when_usable() {
        let code = |line: &str| {
            let e = classify(line).unwrap_err();
            (e["id"].clone(), e["error"]["code"].as_i64().unwrap())
        };
        assert_eq!(code("{"), (Value::Null, codes::PARSE_ERROR));
        assert_eq!(code("[]"), (Value::Null, codes::INVALID_REQUEST));
        assert_eq!(code("7"), (Value::Null, codes::INVALID_REQUEST));
        assert_eq!(
            code(r#"{"jsonrpc":"1.0","id":4,"method":"x"}"#),
            (json!(4), codes::INVALID_REQUEST)
        );
        assert_eq!(
            code(r#"{"jsonrpc":"2.0","id":null,"method":"x"}"#),
            (Value::Null, codes::INVALID_REQUEST)
        );
        assert_eq!(
            code(r#"{"jsonrpc":"2.0","id":1.5,"method":"x"}"#),
            (Value::Null, codes::INVALID_REQUEST)
        );
        assert_eq!(
            code(r#"{"jsonrpc":"2.0","id":5,"method":"x","params":[1]}"#),
            (json!(5), codes::INVALID_REQUEST)
        );
        assert_eq!(
            code(r#"{"jsonrpc":"2.0","id":6}"#),
            (json!(6), codes::INVALID_REQUEST)
        );
    }

    #[test]
    fn lines_are_bounded_and_crlf_is_accepted() {
        let mut input: &[u8] = b"{\"a\":1}\r\nxxxxxxxxxxxx\nok\n\xff\nlast";
        assert_eq!(
            read_line(&mut input, 10).unwrap(),
            Line::Message("{\"a\":1}".into())
        );
        assert_eq!(read_line(&mut input, 10).unwrap(), Line::TooLong);
        assert_eq!(
            read_line(&mut input, 10).unwrap(),
            Line::Message("ok".into())
        );
        assert_eq!(read_line(&mut input, 10).unwrap(), Line::NotUtf8);
        assert_eq!(
            read_line(&mut input, 10).unwrap(),
            Line::Message("last".into())
        );
        assert_eq!(read_line(&mut input, 10).unwrap(), Line::Eof);
        // Exactly at the limit.
        let mut input: &[u8] = b"0123456789\n";
        assert_eq!(
            read_line(&mut input, 10).unwrap(),
            Line::Message("0123456789".into())
        );
    }
}
