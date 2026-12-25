// SPDX-License-Identifier: Apache-2.0

//! One console session: a loopback HTTP listener on an ephemeral port that
//! serves the viewer page and noVNC and relays one WebSocket to the VM's
//! VNC socket (ADR-0013, variant 1).
//!
//! Every request must carry the session token as its first path segment
//! and the exact `Host` the session was opened for (no DNS rebinding). The
//! WebSocket also needs the session's own `Origin`, so no other web page
//! can open it. The token is single-use: the first WebSocket consumes it.
//! The listener closes when that WebSocket ends, or when nobody connected
//! within the time limit. Nothing here is reachable without the token, and
//! the token is never logged.
//!
//! The viewer page may not be framed (`frame-ancestors 'none'`), except by
//! the one origin a session was opened for with [`open_session_framed`]:
//! the desktop application's own page (ADR-0013, amendment of Phase 5
//! slice 5). The checks above stay the same for a framed page, whose
//! WebSocket still comes from the session's own origin.

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use avm_ipc::Token;

use crate::http::{self, Request};
use crate::novnc::NovncAssets;
use crate::websocket::{self, OP_BINARY, OP_CLOSE, OP_CONTINUATION, OP_PING, OP_PONG, OP_TEXT};

const VIEWER_HTML: &[u8] = include_bytes!("../assets/viewer.html");
const START_JS: &[u8] = include_bytes!("../assets/start.js");
const VIEWER_JS: &[u8] = include_bytes!("../assets/viewer.js");

const USED_UP: &[u8] = b"This console link has been used. Each link works once: run \
`avm console <vm>` again for a new one.\n";

/// How long a client may take to send its request head, and how long a
/// connection may stay quiet before the next one.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// Connections served at the same time (the browser loads noVNC's modules
/// in parallel); further connections are closed.
const MAX_CONNECTIONS: usize = 32;
const ACCEPT_POLL: Duration = Duration::from_millis(20);

/// A console session as handed to the client.
#[derive(Clone, PartialEq, Eq)]
pub struct Session {
    /// The viewer URL. It contains the token: give it to the user, never
    /// log it.
    pub url: String,
    pub port: u16,
    /// The session ends if no viewer connects within this time.
    pub connect_within: Duration,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("url", &"<contains the token>")
            .field("port", &self.port)
            .field("connect_within", &self.connect_within)
            .finish()
    }
}

/// How a session ended, for the controller's log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionEnd {
    /// A viewer connected to the VNC socket.
    pub connected: bool,
    pub duration: Duration,
    pub bytes_to_guest: u64,
    pub bytes_to_viewer: u64,
    pub reason: String,
}

type OnEnd = Box<dyn FnOnce(SessionEnd) + Send>;

struct Shared {
    token: Token,
    port: u16,
    vnc_socket: PathBuf,
    assets: Arc<NovncAssets>,
    /// The one origin that may frame the viewer page, if any.
    frame_ancestor: Option<String>,
    used: AtomicBool,
    ended: AtomicBool,
    connections: AtomicUsize,
    started: Instant,
    to_guest: AtomicU64,
    to_viewer: AtomicU64,
    on_end: Mutex<Option<OnEnd>>,
}

impl Shared {
    fn host(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }

    fn finish(&self, connected: bool, reason: String) {
        self.ended.store(true, Ordering::SeqCst);
        let on_end = self.on_end.lock().unwrap_or_else(|p| p.into_inner()).take();
        if let Some(on_end) = on_end {
            on_end(SessionEnd {
                connected,
                duration: self.started.elapsed(),
                bytes_to_guest: self.to_guest.load(Ordering::SeqCst),
                bytes_to_viewer: self.to_viewer.load(Ordering::SeqCst),
                reason,
            });
        }
    }
}

/// Opens a session for the VNC server at `vnc_socket`. `on_end` runs once,
/// when the session is over. Its viewer page cannot be framed.
pub fn open_session(
    vnc_socket: PathBuf,
    assets: Arc<NovncAssets>,
    connect_within: Duration,
    on_end: impl FnOnce(SessionEnd) + Send + 'static,
) -> io::Result<Session> {
    open_session_framed(vnc_socket, assets, connect_within, None, on_end)
}

/// Like [`open_session`], but the viewer page may be framed by
/// `frame_ancestor`, one origin such as `http://tauri.localhost`. The
/// caller decides which origins are acceptable; this only refuses values
/// that are not a single CSP source.
pub fn open_session_framed(
    vnc_socket: PathBuf,
    assets: Arc<NovncAssets>,
    connect_within: Duration,
    frame_ancestor: Option<&str>,
    on_end: impl FnOnce(SessionEnd) + Send + 'static,
) -> io::Result<Session> {
    if let Some(origin) = frame_ancestor {
        let single = !origin.is_empty()
            && origin.contains("://")
            && !origin
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || matches!(c, ';' | ',' | '\''));
        if !single {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("not a single origin: {origin:?}"),
            ));
        }
    }
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    let token = Token::generate()?;
    let url = format!("http://127.0.0.1:{port}/{}/", token.as_str());
    let shared = Arc::new(Shared {
        token,
        port,
        vnc_socket,
        assets,
        frame_ancestor: frame_ancestor.map(str::to_owned),
        used: AtomicBool::new(false),
        ended: AtomicBool::new(false),
        connections: AtomicUsize::new(0),
        started: Instant::now(),
        to_guest: AtomicU64::new(0),
        to_viewer: AtomicU64::new(0),
        on_end: Mutex::new(Some(Box::new(on_end))),
    });
    let deadline = Instant::now() + connect_within;
    let accept = Arc::clone(&shared);
    std::thread::Builder::new()
        .name(format!("console-{port}"))
        .spawn(move || accept_loop(&listener, &accept, deadline))?;
    Ok(Session {
        url,
        port,
        connect_within,
    })
}

fn accept_loop(listener: &TcpListener, shared: &Arc<Shared>, deadline: Instant) {
    loop {
        if shared.ended.load(Ordering::SeqCst) {
            return;
        }
        if !shared.used.load(Ordering::SeqCst) && Instant::now() >= deadline {
            shared.finish(false, "no viewer connected in time".into());
            return;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                if shared.connections.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                    shared.connections.fetch_sub(1, Ordering::SeqCst);
                    continue;
                }
                let s = Arc::clone(shared);
                let spawned = std::thread::Builder::new()
                    .name(format!("console-{}-conn", shared.port))
                    .spawn(move || {
                        handle(&s, stream);
                        s.connections.fetch_sub(1, Ordering::SeqCst);
                    });
                if spawned.is_err() {
                    shared.connections.fetch_sub(1, Ordering::SeqCst);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => std::thread::sleep(ACCEPT_POLL),
            Err(e) => {
                if !shared.used.load(Ordering::SeqCst) {
                    shared.finish(false, format!("accept failed: {e}"));
                }
                return;
            }
        }
    }
}

/// Only the session's own scripts and WebSocket; framing only by the
/// session's one `frame_ancestor`.
fn page_csp(host: &str, frame_ancestor: Option<&str>) -> String {
    format!(
        "default-src 'none'; script-src 'self'; style-src 'unsafe-inline'; \
         img-src data: blob:; connect-src 'self' ws://{host}; base-uri 'none'; \
         form-action 'none'; frame-ancestors {}",
        frame_ancestor.unwrap_or("'none'")
    )
}

fn handle(shared: &Arc<Shared>, mut stream: TcpStream) {
    // The accepted socket may inherit non-blocking mode on some platforms.
    if stream.set_nonblocking(false).is_err()
        || stream.set_read_timeout(Some(REQUEST_TIMEOUT)).is_err()
    {
        return;
    }
    loop {
        let req = match http::read_request(&mut stream) {
            Ok(Some(req)) => req,
            Ok(None) => return,
            Err(_) => {
                let _ = http::respond_error(&mut stream, 400, "Bad Request");
                return;
            }
        };
        match answer(shared, &mut stream, &req) {
            Ok(Next::Request) => {}
            Ok(Next::WebSocket) => return websocket(shared, stream, &req),
            Ok(Next::Close) | Err(_) => return,
        }
    }
}

/// What follows a request on its connection.
enum Next {
    Request,
    WebSocket,
    Close,
}

/// Checks one request and answers it, unless it is for the WebSocket. A
/// refusal ends the connection.
fn answer(shared: &Shared, stream: &mut TcpStream, req: &Request) -> io::Result<Next> {
    let mut refuse =
        |status, reason| http::respond_error(&mut *stream, status, reason).map(|()| Next::Close);
    if req.header("host") != Some(shared.host().as_str()) {
        return refuse(403, "Forbidden");
    }
    if req.method != "GET" {
        return refuse(405, "Method Not Allowed");
    }
    let path = req.target.split(['?', '#']).next().unwrap_or_default();
    let Some(path) = path.strip_prefix('/') else {
        return refuse(404, "Not Found");
    };
    let (presented, rest) = match path.split_once('/') {
        Some((t, rest)) => (t, Some(rest)),
        None => (path, None),
    };
    if !shared.token.matches(presented) {
        return refuse(404, "Not Found");
    }
    // A viewer has connected: the page and its scripts were loaded before
    // that, so nothing is served any more. A reload gets a clear answer
    // instead of a page whose scripts can no longer load.
    if shared.used.load(Ordering::SeqCst) {
        let text = [("Content-Type", "text/plain; charset=utf-8")];
        http::respond(stream, false, 410, "Gone", &text, USED_UP)?;
        return Ok(Next::Close);
    }
    // Nobody connected in time. The listener is closed, but a connection
    // from before may still be there.
    if shared.ended.load(Ordering::SeqCst) {
        return refuse(410, "Gone");
    }
    let keep = req.may_be_followed();
    match rest {
        None => http::respond(
            stream,
            keep,
            301,
            "Moved Permanently",
            &[("Location", &format!("/{}/", shared.token.as_str()))],
            b"",
        )?,
        Some("") => http::respond(
            stream,
            keep,
            200,
            "OK",
            &[
                ("Content-Type", "text/html; charset=utf-8"),
                (
                    "Content-Security-Policy",
                    &page_csp(&shared.host(), shared.frame_ancestor.as_deref()),
                ),
            ],
            VIEWER_HTML,
        )?,
        Some("websockify") => return Ok(Next::WebSocket),
        Some(file) => {
            let body = match file {
                "start.js" => Some(START_JS),
                "viewer.js" => Some(VIEWER_JS),
                other => other
                    .strip_prefix("novnc/")
                    .and_then(|p| shared.assets.script(p)),
            };
            let Some(body) = body else {
                return refuse(404, "Not Found");
            };
            let kind = [("Content-Type", "text/javascript; charset=utf-8")];
            http::respond(stream, keep, 200, "OK", &kind, body)?;
        }
    }
    Ok(if keep { Next::Request } else { Next::Close })
}

fn websocket(shared: &Arc<Shared>, mut stream: TcpStream, req: &Request) {
    let key = req.header("sec-websocket-key");
    let valid = req.header_has("upgrade", "websocket")
        && req.header_has("connection", "upgrade")
        && req.header("sec-websocket-version") == Some("13")
        && key.is_some();
    let Some(key) = key.filter(|_| valid) else {
        let _ = http::respond_error(&mut stream, 400, "Bad Request");
        return;
    };
    let origin = format!("http://{}", shared.host());
    if req.header("origin") != Some(origin.as_str()) {
        let _ = http::respond_error(&mut stream, 403, "Forbidden");
        return;
    }
    if shared.used.swap(true, Ordering::SeqCst) {
        let _ = http::respond_error(&mut stream, 410, "Gone");
        return;
    }
    let vnc = match avm_qemu::ipc::connect(&shared.vnc_socket) {
        Ok(vnc) => vnc,
        Err(e) => {
            let _ = http::respond_error(&mut stream, 502, "Bad Gateway");
            shared.finish(false, format!("VNC socket: {e}"));
            return;
        }
    };
    let mut head = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
         Sec-WebSocket-Accept: {}\r\n",
        websocket::accept_key(key)
    );
    if req.header_has("sec-websocket-protocol", "binary") {
        head.push_str("Sec-WebSocket-Protocol: binary\r\n");
    }
    head.push_str("\r\n");
    let ready = stream
        .write_all(head.as_bytes())
        .and_then(|()| stream.set_read_timeout(None))
        .and_then(|()| stream.set_nodelay(true))
        .and_then(|()| vnc.set_read_timeout(None));
    let reason = match ready {
        Ok(()) => relay(shared, stream, vnc),
        Err(e) => format!("WebSocket setup: {e}"),
    };
    shared.finish(true, reason);
}

/// How often a blocked relay read checks whether the other side ended. On
/// Windows, shutting a socket down does not wake a read that is blocked on
/// a cloned handle of it, so each direction polls a stop flag instead.
const RELAY_POLL: Duration = Duration::from_millis(250);

/// A reader that retries timeouts until `stop` is set, so a timeout in the
/// middle of a frame never cuts it.
struct Stoppable<'a, R> {
    inner: R,
    stop: &'a AtomicBool,
}

impl<R: Read> Read for Stoppable<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            match self.inner.read(buf) {
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    if self.stop.load(Ordering::SeqCst) {
                        return Err(io::Error::other("stopped"));
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                other => return other,
            }
        }
    }
}

/// Copies VNC bytes into binary frames and frame payloads into the VNC
/// socket until either side ends. Returns why it ended.
fn relay(shared: &Arc<Shared>, ws: TcpStream, vnc: avm_qemu::ipc::LocalStream) -> String {
    let (Ok(ws_read), Ok(vnc_read)) = (ws.try_clone(), vnc.try_clone()) else {
        return "cannot clone the sockets".into();
    };
    // Timeouts are per handle on Windows: set them on the reading handles.
    if ws_read.set_read_timeout(Some(RELAY_POLL)).is_err()
        || vnc_read.set_read_timeout(Some(RELAY_POLL)).is_err()
    {
        return "cannot set socket timeouts".into();
    }
    let ws_write = Arc::new(Mutex::new(ws));
    let mut vnc_write = vnc;
    // Set by the side that ends first; the other side then stops.
    let ended = Arc::new(AtomicBool::new(false));

    let to_viewer = {
        let ws_write = Arc::clone(&ws_write);
        let ended = Arc::clone(&ended);
        let shared = Arc::clone(shared);
        std::thread::Builder::new()
            .name(format!("console-{}-out", shared.port))
            .spawn(move || {
                let mut vnc_read = Stoppable {
                    inner: vnc_read,
                    stop: &ended,
                };
                let mut buf = vec![0u8; 64 * 1024];
                let reason = loop {
                    let n = match vnc_read.read(&mut buf) {
                        Ok(0) => break "the VM's VNC server closed the connection".to_owned(),
                        Ok(n) => n,
                        Err(e) => break format!("VNC read: {e}"),
                    };
                    let mut ws = ws_write.lock().unwrap_or_else(|p| p.into_inner());
                    if let Err(e) = websocket::write_frame(&mut *ws, OP_BINARY, &buf[..n], None) {
                        break format!("viewer write: {e}");
                    }
                    shared.to_viewer.fetch_add(n as u64, Ordering::SeqCst);
                };
                let first = !ended.swap(true, Ordering::SeqCst);
                if first {
                    // 1001 "going away": tell the viewer before closing.
                    let mut ws = ws_write.lock().unwrap_or_else(|p| p.into_inner());
                    let _ =
                        websocket::write_frame(&mut *ws, OP_CLOSE, &1001u16.to_be_bytes(), None);
                }
                (first, reason)
            })
    };

    let mut ws_read = Stoppable {
        inner: ws_read,
        stop: &ended,
    };
    let viewer_reason = loop {
        let frame = match websocket::read_frame(&mut ws_read, true) {
            Ok(Some(frame)) => frame,
            Ok(None) => break "the viewer closed the connection".to_owned(),
            Err(e) => break format!("viewer read: {e}"),
        };
        match frame.opcode {
            OP_BINARY | OP_TEXT | OP_CONTINUATION => {
                if let Err(e) = vnc_write.write_all(&frame.payload) {
                    break format!("VNC write: {e}");
                }
                shared
                    .to_guest
                    .fetch_add(frame.payload.len() as u64, Ordering::SeqCst);
            }
            OP_PING => {
                let mut ws = ws_write.lock().unwrap_or_else(|p| p.into_inner());
                if websocket::write_frame(&mut *ws, OP_PONG, &frame.payload, None).is_err() {
                    break "viewer write failed".to_owned();
                }
            }
            OP_PONG => {}
            OP_CLOSE => {
                let mut ws = ws_write.lock().unwrap_or_else(|p| p.into_inner());
                let _ = websocket::write_frame(&mut *ws, OP_CLOSE, &frame.payload, None);
                break "the viewer closed the session".to_owned();
            }
            other => break format!("unknown WebSocket opcode {other:#x}"),
        }
    };
    ended.store(true, Ordering::SeqCst);
    let vnc_side = to_viewer.ok().and_then(|h| h.join().ok());
    let _ = vnc_write.shutdown(Shutdown::Both);
    let _ = ws_write
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .shutdown(Shutdown::Both);
    match vnc_side {
        Some((true, reason)) => reason,
        _ => viewer_reason,
    }
}
