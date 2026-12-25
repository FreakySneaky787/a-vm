// SPDX-License-Identifier: Apache-2.0

//! The MCP session: dispatches messages for both protocol eras.

use std::collections::{HashSet, VecDeque};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};

use avm_ipc::AgentInfo;
use serde_json::{Map, Value, json};

use crate::avmd::Avmd;
use crate::protocol::{
    Error, Incoming, LEGACY_VERSIONS, Line, MAX_MESSAGE_BYTES, META_CLIENT_CAPABILITIES,
    META_CLIENT_INFO, META_PROTOCOL_VERSION, META_SERVER_INFO, MODERN_VERSIONS, classify, codes,
    error_response, read_line, result_response,
};
use crate::schema;
use crate::tools::{self, Ctx, Output, ToolError};

/// What the agent is told about A-VM (`instructions`).
pub const INSTRUCTIONS: &str = "A-VM manages local QEMU virtual machines and runs \
    test suites in disposable Windows and Linux guests. Its tools act only on A-VM's \
    own resources (VMs, templates, test runs); guest commands run inside the guest, \
    never on the host. Start with host_doctor if A-VM seems unavailable.";

/// How long clients may cache `server/discover` and `tools/list`: the tools
/// change only with a new `avm-mcp` binary.
const LIST_TTL_MS: u64 = 3_600_000;

/// The protocol era of one request (ADR-0026).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Era {
    Modern,
    Legacy,
}

pub struct Server<A: Avmd> {
    avmd: A,
    /// The revision chosen by `initialize`, if the client opened that way.
    legacy: Option<&'static str>,
    /// The agent's self-reported identity, from `initialize` or a request's
    /// `_meta`; the first one seen is kept.
    agent: Option<AgentInfo>,
}

fn server_info() -> Value {
    json!({ "name": "a-vm", "title": "A-VM", "version": env!("CARGO_PKG_VERSION") })
}

impl<A: Avmd> Server<A> {
    pub fn new(avmd: A) -> Self {
        Server {
            avmd,
            legacy: None,
            agent: None,
        }
    }

    pub fn avmd(&self) -> &A {
        &self.avmd
    }

    /// The agent as far as known.
    pub fn agent(&self) -> Option<&AgentInfo> {
        self.agent.as_ref()
    }

    /// Handles one message without a live session (no cancellation, no
    /// progress); returns the response to send, if any.
    pub fn handle(&mut self, line: &str) -> Option<Value> {
        self.handle_in(line, &mut Detached)
    }

    /// Handles one message; long tools look at `session` for cancellation
    /// and send progress through it.
    pub fn handle_in(&mut self, line: &str, session: &mut dyn Session) -> Option<Value> {
        match classify(line) {
            Err(response) => Some(response),
            Ok(Incoming::Request { id, method, params }) => {
                Some(match self.request(&id, &method, &params, session) {
                    Ok(result) => result_response(id, result),
                    Err(e) => error_response(id, &e),
                })
            }
            // `notifications/initialized` needs nothing; cancellation comes
            // with the long-running tools (Phase 4 slice 4). Unknown
            // notifications are ignored, as JSON-RPC requires.
            Ok(Incoming::Notification { .. } | Incoming::Response) => None,
        }
    }

    fn request(
        &mut self,
        id: &Value,
        method: &str,
        params: &Value,
        session: &mut dyn Session,
    ) -> Result<Value, Error> {
        let meta = &params["_meta"];
        if let Some(version) = meta.get(META_PROTOCOL_VERSION) {
            let version = version.as_str().ok_or_else(|| {
                Error::invalid_params(format!("_meta[{META_PROTOCOL_VERSION:?}] must be a string"))
            })?;
            if !MODERN_VERSIONS.contains(&version) {
                return Err(Error::new(
                    codes::UNSUPPORTED_PROTOCOL_VERSION,
                    format!("unsupported protocol version {version:?}"),
                )
                .with_data(json!({ "supported": MODERN_VERSIONS, "requested": version })));
            }
            if !meta[META_CLIENT_CAPABILITIES].is_object() {
                return Err(Error::invalid_params(format!(
                    "_meta[{META_CLIENT_CAPABILITIES:?}] is required"
                )));
            }
            self.note_agent(&meta[META_CLIENT_INFO]);
            let result = match method {
                "server/discover" => self.discover(),
                "tools/list" => self.list_tools(Era::Modern, params),
                "tools/call" => self.call_tool(id, params, session),
                other => Err(Error::method_not_found(other)),
            }?;
            return Ok(modern(result));
        }
        if method == "initialize" {
            return self.initialize(params);
        }
        if self.legacy.is_none() {
            let mut supported: Vec<&str> = MODERN_VERSIONS.to_vec();
            supported.extend(LEGACY_VERSIONS);
            return Err(Error::invalid_params(format!(
                "send _meta[{META_PROTOCOL_VERSION:?}] with every request (MCP {}), \
                 or open the session with initialize",
                MODERN_VERSIONS[0]
            ))
            .with_data(json!({ "supported": supported })));
        }
        match method {
            "ping" => Ok(json!({})),
            "tools/list" => self.list_tools(Era::Legacy, params),
            "tools/call" => self.call_tool(id, params, session),
            other => Err(Error::method_not_found(other)),
        }
    }

    fn note_agent(&mut self, info: &Value) {
        if self.agent.is_some() {
            return;
        }
        if let Some(name) = info["name"].as_str() {
            let agent = AgentInfo::sanitized(name, info["version"].as_str().unwrap_or(""));
            if !agent.name.is_empty() {
                self.agent = Some(agent);
            }
        }
    }

    fn discover(&self) -> Result<Value, Error> {
        Ok(json!({
            "supportedVersions": MODERN_VERSIONS,
            "capabilities": { "tools": { "listChanged": false } },
            "instructions": INSTRUCTIONS,
            "ttlMs": LIST_TTL_MS,
            "cacheScope": "private",
        }))
    }

    fn initialize(&mut self, params: &Value) -> Result<Value, Error> {
        if self.legacy.is_some() {
            return Err(Error::new(
                codes::INVALID_REQUEST,
                "the session is already initialized",
            ));
        }
        let requested = params["protocolVersion"]
            .as_str()
            .ok_or_else(|| Error::invalid_params("initialize needs a protocolVersion"))?;
        // Answer with the requested revision if we speak it, else with our
        // newest; the client decides whether it can use that.
        let chosen = LEGACY_VERSIONS
            .iter()
            .copied()
            .find(|v| *v == requested)
            .unwrap_or(LEGACY_VERSIONS[0]);
        self.note_agent(&params["clientInfo"]);
        self.legacy = Some(chosen);
        Ok(json!({
            "protocolVersion": chosen,
            "capabilities": { "tools": { "listChanged": false } },
            "serverInfo": server_info(),
            "instructions": INSTRUCTIONS,
        }))
    }

    fn list_tools(&self, era: Era, params: &Value) -> Result<Value, Error> {
        // All tools fit one page; we never hand out a cursor.
        if !params["cursor"].is_null() {
            return Err(Error::invalid_params("invalid cursor"));
        }
        let tools: Vec<Value> = tools::all().iter().map(tools::Tool::definition).collect();
        let mut result = json!({ "tools": tools });
        if era == Era::Modern {
            result["ttlMs"] = json!(LIST_TTL_MS);
            result["cacheScope"] = json!("private");
        }
        Ok(result)
    }

    fn call_tool(
        &mut self,
        id: &Value,
        params: &Value,
        session: &mut dyn Session,
    ) -> Result<Value, Error> {
        let name = params["name"]
            .as_str()
            .ok_or_else(|| Error::invalid_params("tools/call needs the tool's name"))?;
        let tool = tools::find(name)
            .ok_or_else(|| Error::invalid_params(format!("unknown tool {name:?}")))?;
        let args = match &params["arguments"] {
            Value::Null => Map::new(),
            Value::Object(args) => args.clone(),
            _ => return Err(Error::invalid_params("arguments must be an object")),
        };
        // Argument findings are tool errors, so the agent can correct them.
        if let Err(finding) = schema::check(&(tool.input_schema)(), &Value::Object(args.clone())) {
            return Ok(tool_error(&ToolError {
                message: format!("invalid arguments: {finding}"),
            }));
        }
        let project = self.avmd.project_dir().map(PathBuf::from);
        let progress_token = params["_meta"]["progressToken"].clone();
        let mut ctx = Ctx {
            avmd: &mut self.avmd,
            agent: self.agent.as_ref(),
            project,
            request: id.clone(),
            progress_token: (!progress_token.is_null()).then_some(progress_token),
            progress: 0,
            session,
        };
        Ok(match (tool.run)(&mut ctx, &args) {
            Ok(output) => tool_result(output),
            Err(e) => tool_error(&e),
        })
    }
}

/// Adds what MCP 2026-07-28 requires on every result.
fn modern(mut result: Value) -> Value {
    result["resultType"] = json!("complete");
    result["_meta"] = json!({ META_SERVER_INFO: server_info() });
    result
}

/// A successful tool result: the summary, the structured value, the value as
/// JSON text for clients that do not read `structuredContent`, and the
/// picture, if there is one.
fn tool_result(output: Output) -> Value {
    let text = serde_json::to_string_pretty(&output.structured).unwrap_or_default();
    let mut content = vec![
        json!({ "type": "text", "text": output.summary }),
        json!({ "type": "text", "text": text }),
    ];
    if let Some(png) = output.image {
        content.push(json!({ "type": "image", "data": png, "mimeType": "image/png" }));
    }
    json!({
        "content": content,
        "structuredContent": output.structured,
        "isError": false,
    })
}

fn tool_error(e: &ToolError) -> Value {
    json!({
        "content": [{ "type": "text", "text": e.message }],
        "isError": true,
    })
}

/// What a running tool sees of its MCP session.
pub trait Session {
    /// Whether the agent cancelled request `id` (`notifications/cancelled`)
    /// or went away.
    fn cancelled(&mut self, id: &Value) -> bool;
    /// Sends a notification to the agent.
    fn notify(&mut self, message: Value);
}

/// A session that never cancels and drops notifications.
pub struct Detached;

impl Session for Detached {
    fn cancelled(&mut self, _id: &Value) -> bool {
        false
    }

    fn notify(&mut self, _message: Value) {}
}

/// Writes one message per line. Serialized JSON has no raw newlines.
fn send(output: &mut impl Write, message: &Value) -> io::Result<()> {
    let mut text = serde_json::to_string(message).map_err(io::Error::other)?;
    text.push('\n');
    output.write_all(text.as_bytes())?;
    output.flush()
}

/// The request a `notifications/cancelled` message names, if it is one.
fn cancelled_request(line: &str) -> Option<Value> {
    let v: Value = serde_json::from_str(line).ok()?;
    (v["method"] == "notifications/cancelled" && v.get("id").is_none())
        .then(|| v["params"]["requestId"].clone())
        .filter(|id| !id.is_null())
}

/// The session of [`serve`]: messages that arrive while a tool runs are
/// read here; cancellations are noted, everything else waits its turn.
struct Live<'a, W: Write> {
    incoming: &'a Receiver<Line>,
    pending: &'a mut VecDeque<Line>,
    output: &'a mut W,
    cancelled: HashSet<String>,
    /// stdin ended: the agent is gone.
    closed: bool,
    failed: Option<io::Error>,
}

impl<W: Write> Session for Live<'_, W> {
    fn cancelled(&mut self, id: &Value) -> bool {
        loop {
            match self.incoming.try_recv() {
                Ok(Line::Message(m)) => match cancelled_request(&m) {
                    Some(req) => {
                        self.cancelled.insert(req.to_string());
                    }
                    None => self.pending.push_back(Line::Message(m)),
                },
                Ok(Line::Eof) | Err(TryRecvError::Disconnected) => {
                    if !self.closed {
                        self.closed = true;
                        self.pending.push_back(Line::Eof);
                    }
                    break;
                }
                Ok(other) => self.pending.push_back(other),
                Err(TryRecvError::Empty) => break,
            }
        }
        // A cancellation read while an earlier call ran waits in `pending`.
        let id_text = id.to_string();
        let waiting = self.pending.iter().any(
            |l| matches!(l, Line::Message(m) if cancelled_request(m).is_some_and(|r| r == *id)),
        );
        if waiting {
            self.cancelled.insert(id_text.clone());
        }
        self.closed || self.cancelled.contains(&id_text)
    }

    fn notify(&mut self, message: Value) {
        if self.failed.is_none()
            && let Err(e) = send(self.output, &message)
        {
            self.failed = Some(e);
        }
    }
}

/// Serves messages from `input` until it ends. Only MCP messages are
/// written to `output`. A reader thread takes `input`, so that a long tool
/// call sees the agent's `notifications/cancelled` while it runs. Requests
/// are answered one at a time, in order; the answer to a cancelled request
/// is not sent (MCP: the agent no longer waits for it).
pub fn serve<A: Avmd>(
    input: impl BufRead + Send + 'static,
    mut output: impl Write,
    server: &mut Server<A>,
) -> io::Result<()> {
    let (tx, incoming) = mpsc::channel();
    std::thread::Builder::new()
        .name("mcp-stdin".into())
        .spawn(move || {
            let mut input = input;
            loop {
                let line = read_line(&mut input, MAX_MESSAGE_BYTES).unwrap_or_else(|e| {
                    eprintln!("avm-mcp: stdin: {e}");
                    Line::Eof
                });
                let end = matches!(line, Line::Eof);
                if tx.send(line).is_err() || end {
                    return;
                }
            }
        })?;
    let mut pending = VecDeque::new();
    loop {
        let line = match pending.pop_front() {
            Some(line) => line,
            None => incoming.recv().unwrap_or(Line::Eof),
        };
        let response = match line {
            Line::Eof => return Ok(()),
            Line::Message(line) if line.trim().is_empty() => continue,
            Line::Message(line) => {
                let mut live = Live {
                    incoming: &incoming,
                    pending: &mut pending,
                    output: &mut output,
                    cancelled: HashSet::new(),
                    closed: false,
                    failed: None,
                };
                let response = server.handle_in(&line, &mut live);
                if let Some(e) = live.failed {
                    return Err(e);
                }
                let id = response.as_ref().map(|r| r["id"].to_string());
                if id.is_some_and(|id| live.cancelled.contains(&id)) {
                    None
                } else {
                    response
                }
            }
            Line::TooLong => Some(error_response(
                Value::Null,
                &Error::new(
                    codes::INVALID_REQUEST,
                    format!("message longer than {MAX_MESSAGE_BYTES} bytes"),
                ),
            )),
            Line::NotUtf8 => Some(error_response(
                Value::Null,
                &Error::new(codes::PARSE_ERROR, "message is not UTF-8"),
            )),
        };
        if let Some(response) = response {
            send(&mut output, &response)?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_goes_to_the_agent_as_an_image_only() {
        let result = tool_result(Output {
            summary: "the screen".into(),
            structured: json!({ "width": 1280 }),
            image: Some("iVBORw0KGgo=".into()),
        });
        let content = result["content"].as_array().unwrap();
        assert_eq!(
            content[2],
            json!({ "type": "image", "data": "iVBORw0KGgo=", "mimeType": "image/png" })
        );
        assert_eq!(result["structuredContent"], json!({ "width": 1280 }));
        assert!(!content[1]["text"].as_str().unwrap().contains("iVBOR"));
        let plain = tool_result(Output {
            summary: "x".into(),
            structured: json!({}),
            image: None,
        });
        assert_eq!(plain["content"].as_array().unwrap().len(), 2);
    }
}
