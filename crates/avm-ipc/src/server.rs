// SPDX-License-Identifier: Apache-2.0

//! Server side of one connection: enforces the handshake, then dispatches
//! requests to a [`Handler`].

use std::io::{self, BufReader};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use avm_domain::ClientKind;
use serde_json::{Value, json};

use crate::framing::{read_message, write_message, write_server_message};
use crate::protocol::{
    AgentInfo, HANDSHAKE_METHOD, HandshakeParams, HandshakeResult, Notification, PROTOCOL_MAJOR,
    Request, Response, RpcError, codes, parse_protocol_version, protocol_version,
};
use crate::token::Token;
use crate::transport::Stream;

/// A client must complete the handshake within this time.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// A write to a client that takes longer fails, and the client is treated as
/// gone: one that stops reading cannot block `avmd` for good. It is long
/// enough that a client that only reads slowly (a pager, a busy agent) is
/// back-pressured rather than dropped: a dropped client cancels its run or
/// guest command. A client that really leaves is noticed at once, because a
/// write to a closed socket fails without waiting.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(60);

/// An authenticated connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    /// Assigned by the server, unique per process run.
    pub connection_id: u64,
    pub client: ClientKind,
    pub client_version: String,
    /// MCP clients: the project directory they reported (ADR-0027).
    pub project_dir: Option<String>,
    /// MCP clients: the agent behind them, sanitized.
    pub agent: Option<AgentInfo>,
}

/// Sends notifications to one client. Clones share the connection; writes
/// are serialised with the responses on it.
#[derive(Clone)]
pub struct Notifier {
    writer: Arc<Mutex<Stream>>,
    closed: Arc<AtomicBool>,
}

impl Notifier {
    fn new(writer: Arc<Mutex<Stream>>) -> Self {
        Notifier {
            writer,
            closed: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Sends one notification. Fails once the connection has ended.
    pub fn notify(&self, method: &str, params: Value) -> io::Result<()> {
        self.send(&Notification::new(method, params))
    }

    /// Writes one message. A failed write may have sent part of a line (and
    /// after a timeout a Windows socket is in an undefined state), so the
    /// connection ends there: it is marked closed and shut down, and the
    /// client sees the end of the stream instead of a broken line.
    fn send<T: serde::Serialize>(&self, msg: &T) -> io::Result<()> {
        let mut writer = self.writer.lock().unwrap_or_else(|p| p.into_inner());
        if self.is_closed() {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        let written = write_server_message(&mut *writer, msg);
        // Too large to send: nothing was written, the connection is fine.
        if let Err(e) = &written
            && e.kind() != io::ErrorKind::InvalidInput
        {
            self.close();
            let _ = writer.shutdown(std::net::Shutdown::Both);
        }
        written
    }

    /// Whether the connection has ended.
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
    }
}

/// Serves methods other than `handshake`. `notifier` reaches this client;
/// a handler may keep a clone to send notifications later.
pub trait Handler: Send + Sync {
    /// Decides whether an authenticated client may use this server, before
    /// the handshake is answered. An error refuses the connection with it.
    fn admit(&self, session: &Session) -> Result<(), RpcError> {
        let _ = session;
        Ok(())
    }

    fn handle(
        &self,
        session: &Session,
        notifier: &Notifier,
        method: &str,
        params: Value,
    ) -> Result<Value, RpcError>;
}

/// Identity of the serving process, returned by the handshake.
#[derive(Debug, Clone)]
pub struct ServerIdentity {
    pub server_version: String,
    pub pid: u32,
}

/// Why a connection ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The client closed the connection after a successful handshake.
    Closed(Session),
    /// The connection was refused or dropped before or during the handshake.
    Rejected(String),
    /// A protocol violation after the handshake ended the connection.
    Aborted(Session, String),
}

/// Serves one connection until the client disconnects or violates the
/// protocol. Errors are answered on the connection where possible; the
/// returned [`Outcome`] is meant for the server log and never contains the
/// token.
pub fn serve_connection(
    stream: Stream,
    token: &Token,
    identity: &ServerIdentity,
    connection_id: u64,
    handler: &dyn Handler,
) -> Outcome {
    match serve(stream, token, identity, connection_id, handler) {
        Ok(outcome) => outcome,
        Err(e) => Outcome::Rejected(format!("I/O error: {e}")),
    }
}

fn serve(
    stream: Stream,
    token: &Token,
    identity: &ServerIdentity,
    connection_id: u64,
    handler: &dyn Handler,
) -> io::Result<Outcome> {
    stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut writer = stream;

    let session = match handshake(
        &mut reader,
        &mut writer,
        token,
        identity,
        connection_id,
        handler,
    )? {
        Ok(session) => session,
        Err(why) => return Ok(Outcome::Rejected(why)),
    };
    // Clear the handshake timeout on the reading handle itself: on Windows a
    // cloned socket keeps its own timeouts, so clearing it on `writer` alone
    // would drop every client that stays quiet for longer than the
    // handshake timeout (found with event subscribers in slice 5).
    reader.get_ref().set_read_timeout(None)?;
    writer.set_read_timeout(None)?;
    writer.set_write_timeout(Some(WRITE_TIMEOUT))?;
    let notifier = Notifier::new(Arc::new(Mutex::new(writer)));
    let outcome = serve_requests(&mut reader, &notifier, &session, handler);
    notifier.close();
    outcome
}

fn serve_requests(
    reader: &mut BufReader<Stream>,
    notifier: &Notifier,
    session: &Session,
    handler: &dyn Handler,
) -> io::Result<Outcome> {
    let send = |response: &Response| notifier.send(response);
    let session = session.clone();
    loop {
        let line = match read_message(reader) {
            Ok(Some(line)) => line,
            Ok(None) => return Ok(Outcome::Closed(session)),
            Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                let err = RpcError::new(codes::INVALID_REQUEST, e.to_string());
                let _ = send(&Response::err(None, err));
                return Ok(Outcome::Aborted(session, e.to_string()));
            }
            Err(e) => return Ok(Outcome::Aborted(session, format!("I/O error: {e}"))),
        };
        let request = match parse_request(&line) {
            Ok(request) => request,
            Err((id, err)) => {
                if let Err(e) = send(&Response::err(id, err)) {
                    return Ok(Outcome::Aborted(session, format!("I/O error: {e}")));
                }
                continue;
            }
        };
        let response = if request.method == HANDSHAKE_METHOD {
            Response::err(
                Some(request.id),
                RpcError::new(codes::INVALID_REQUEST, "handshake already completed"),
            )
        } else {
            match handler.handle(&session, notifier, &request.method, request.params) {
                Ok(result) => Response::ok(request.id, result),
                Err(err) => Response::err(Some(request.id), err),
            }
        };
        if let Err(e) = send(&response) {
            return Ok(Outcome::Aborted(session, format!("I/O error: {e}")));
        }
    }
}

/// Returns `Ok(Err(reason))` if the client was refused (the refusal has been
/// sent to it).
fn handshake(
    reader: &mut BufReader<Stream>,
    writer: &mut Stream,
    token: &Token,
    identity: &ServerIdentity,
    connection_id: u64,
    handler: &dyn Handler,
) -> io::Result<Result<Session, String>> {
    let line = match read_message(reader) {
        Ok(Some(line)) => line,
        Ok(None) => return Ok(Err("closed before the handshake".into())),
        Err(e) => {
            let why = format!("no valid handshake: {e}");
            if e.kind() == io::ErrorKind::InvalidData {
                let err = RpcError::new(codes::INVALID_REQUEST, e.to_string());
                let _ = write_message(writer, &Response::err(None, err));
            }
            return Ok(Err(why));
        }
    };
    let refuse = |writer: &mut Stream, id: Option<u64>, err: RpcError| {
        let why = err.message.clone();
        write_message(writer, &Response::err(id, err)).map(|()| Err(why))
    };
    let request = match parse_request(&line) {
        Ok(request) => request,
        Err((id, err)) => return refuse(writer, id, err),
    };
    let id = Some(request.id);
    if request.method != HANDSHAKE_METHOD {
        let err = RpcError::new(
            codes::HANDSHAKE_REQUIRED,
            "the first request must be \"handshake\"",
        );
        return refuse(writer, id, err);
    }
    let params: HandshakeParams = match serde_json::from_value(request.params) {
        Ok(params) => params,
        Err(e) => {
            let err = RpcError::new(
                codes::INVALID_PARAMS,
                format!("invalid handshake parameters: {e}"),
            );
            return refuse(writer, id, err);
        }
    };
    match parse_protocol_version(&params.protocol) {
        Some((major, _)) if major == PROTOCOL_MAJOR => {}
        _ => {
            let err = RpcError::new(
                codes::UNSUPPORTED_PROTOCOL,
                format!(
                    "unsupported protocol {:?}; this avmd speaks {}",
                    params.protocol,
                    protocol_version()
                ),
            );
            return refuse(writer, id, err);
        }
    }
    if !token.matches(&params.token) {
        let err = RpcError::new(codes::UNAUTHORIZED, "invalid instance token");
        return refuse(writer, id, err);
    }
    let session = Session {
        connection_id,
        client: params.client,
        client_version: params.client_version,
        project_dir: params.project_dir,
        agent: params
            .agent
            .map(|a| AgentInfo::sanitized(&a.name, &a.version))
            .filter(|a| !a.name.is_empty()),
    };
    if let Err(err) = handler.admit(&session) {
        return refuse(writer, id, err);
    }
    let result = HandshakeResult {
        protocol: protocol_version(),
        server: "avmd".into(),
        server_version: identity.server_version.clone(),
        pid: identity.pid,
    };
    write_message(writer, &Response::ok(request.id, json!(result)))?;
    Ok(Ok(session))
}

/// Parses a request line; on failure returns the id (if recoverable) and the
/// error to send.
fn parse_request(line: &str) -> Result<Request, (Option<u64>, RpcError)> {
    let value: Value = serde_json::from_str(line).map_err(|e| {
        (
            None,
            RpcError::new(codes::PARSE_ERROR, format!("invalid JSON: {e}")),
        )
    })?;
    let id = value.get("id").and_then(Value::as_u64);
    let request: Request = serde_json::from_value(value).map_err(|e| {
        (
            id,
            RpcError::new(codes::INVALID_REQUEST, format!("invalid request: {e}")),
        )
    })?;
    if request.jsonrpc != crate::protocol::JSONRPC_VERSION {
        return Err((
            id,
            RpcError::new(codes::INVALID_REQUEST, "jsonrpc must be \"2.0\""),
        ));
    }
    Ok(request)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_request_reports_ids_when_possible() {
        assert!(parse_request(r#"{"jsonrpc":"2.0","id":1,"method":"m"}"#).is_ok());
        let (id, err) = parse_request("nope").unwrap_err();
        assert_eq!((id, err.code), (None, codes::PARSE_ERROR));
        let (id, err) = parse_request(r#"{"jsonrpc":"2.0","id":4}"#).unwrap_err();
        assert_eq!((id, err.code), (Some(4), codes::INVALID_REQUEST));
        let (id, err) = parse_request(r#"{"jsonrpc":"1.0","id":5,"method":"m"}"#).unwrap_err();
        assert_eq!((id, err.code), (Some(5), codes::INVALID_REQUEST));
    }

    /// A connected pair of local streams.
    fn pair(tag: &str) -> (Stream, Stream) {
        let dir = std::env::temp_dir().join(format!("avm-ipc-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.sock");
        let listener = crate::transport::Listener::bind(&path).unwrap();
        let client = crate::transport::connect(&path).unwrap();
        let server = listener.accept().unwrap();
        drop(listener);
        let _ = std::fs::remove_dir_all(&dir);
        (server, client)
    }

    #[test]
    fn a_failed_write_ends_the_connection_cleanly() {
        let (server, client) = pair("nfy");
        let notifier = Notifier::new(Arc::new(Mutex::new(server)));
        // Too large: refused before anything is written; the connection
        // stays usable.
        let big = "x".repeat(crate::protocol::MAX_SERVER_MESSAGE_BYTES + 1);
        let e = notifier.notify("n", json!(big)).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidInput);
        assert!(!notifier.is_closed());
        notifier.notify("n", json!(1)).unwrap();
        // The client leaves: a write fails, and from then on the notifier
        // is closed without trying again.
        drop(client);
        let failed = (0..1000).any(|_| notifier.notify("n", json!("payload")).is_err());
        assert!(failed);
        assert!(notifier.is_closed());
        let e = notifier.notify("n", json!(1)).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::BrokenPipe);
    }
}
