// SPDX-License-Identifier: Apache-2.0

//! The console bridge against a fake VNC server on a local socket: nothing
//! is reachable without the token, the right `Host` and, for the WebSocket,
//! the session's `Origin`; the token works once; the session ends.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use avm_console::websocket::{self, OP_BINARY, OP_CLOSE};
use avm_console::{NovncAssets, SessionEnd, open_session, open_session_framed};
use avm_ipc::transport::Listener;

struct FakeVnc {
    dir: PathBuf,
    socket: PathBuf,
}

impl FakeVnc {
    /// Sends the RFB banner, then echoes what it receives.
    fn start(tag: &str) -> FakeVnc {
        let dir = std::env::temp_dir().join(format!("avm-cons-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("vnc.sock");
        let listener = Listener::bind(&socket).unwrap();
        std::thread::spawn(move || {
            while let Ok(mut s) = listener.accept() {
                std::thread::spawn(move || {
                    if s.write_all(b"RFB 003.008\n").is_err() {
                        return;
                    }
                    let mut buf = [0u8; 4096];
                    while let Ok(n) = s.read(&mut buf) {
                        if n == 0 || s.write_all(&buf[..n]).is_err() {
                            break;
                        }
                    }
                });
            }
        });
        FakeVnc { dir, socket }
    }
}

impl Drop for FakeVnc {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn assets() -> Arc<NovncAssets> {
    let mut files = BTreeMap::new();
    files.insert(
        "core/rfb.js".to_owned(),
        b"export default class RFB {}".to_vec(),
    );
    files.insert("vendor/pako/LICENSE".to_owned(), b"MIT".to_vec());
    Arc::new(NovncAssets::unverified(files))
}

struct Reply {
    status: u16,
    head: String,
    body: Vec<u8>,
}

/// One raw HTTP/1.1 request; `host` defaults to the session's.
fn request(port: u16, method: &str, path: &str, host: Option<&str>, extra: &[&str]) -> Reply {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let host = host.map_or_else(|| format!("127.0.0.1:{port}"), str::to_owned);
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\n");
    if !extra.iter().any(|h| h.starts_with("Connection:")) {
        req.push_str("Connection: close\r\n");
    }
    for h in extra {
        req.push_str(h);
        req.push_str("\r\n");
    }
    req.push_str("\r\n");
    s.write_all(req.as_bytes()).unwrap();
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).unwrap();
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("response head");
    let head = String::from_utf8(raw[..split].to_vec()).unwrap();
    let status = head[9..12].parse().unwrap();
    Reply {
        status,
        head,
        body: raw[split + 4..].to_vec(),
    }
}

/// Reads a response head byte by byte, so that no frame byte is consumed.
fn read_head(s: &mut TcpStream) -> String {
    let mut head = Vec::new();
    let mut b = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        assert_eq!(s.read(&mut b).unwrap(), 1, "closed in the head");
        head.push(b[0]);
    }
    String::from_utf8(head).unwrap()
}

fn token_of(url: &str) -> String {
    url.trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap()
        .to_owned()
}

const UPGRADE: [&str; 4] = [
    "Upgrade: websocket",
    "Connection: Upgrade",
    "Sec-WebSocket-Version: 13",
    "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==",
];

/// Opens the WebSocket and returns the stream after the 101 response.
fn open_ws(port: u16, token: &str) -> TcpStream {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let mut req = format!("GET /{token}/websockify HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n");
    for h in UPGRADE {
        req.push_str(h);
        req.push_str("\r\n");
    }
    req.push_str(&format!(
        "Origin: http://127.0.0.1:{port}\r\nSec-WebSocket-Protocol: binary\r\n\r\n"
    ));
    s.write_all(req.as_bytes()).unwrap();
    let head = read_head(&mut s);
    assert!(head.starts_with("HTTP/1.1 101"), "{head}");
    assert!(
        head.contains("Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo="),
        "{head}"
    );
    assert!(head.contains("Sec-WebSocket-Protocol: binary"), "{head}");
    s
}

#[test]
fn nothing_is_reachable_without_token_host_and_origin() {
    let vnc = FakeVnc::start("guard");
    let (tx, rx) = mpsc::channel::<SessionEnd>();
    let session = open_session(
        vnc.socket.clone(),
        assets(),
        Duration::from_secs(30),
        move |e| {
            let _ = tx.send(e);
        },
    )
    .unwrap();
    let port = session.port;
    let token = token_of(&session.url);
    assert_eq!(token.len(), 64);
    assert!(
        !format!("{session:?}").contains(&token),
        "Debug hides the token"
    );

    // Without the token, or with a wrong one: nothing.
    let wrong = "0".repeat(64);
    for path in [
        "/".to_owned(),
        format!("/{wrong}/"),
        format!("/{wrong}/novnc/core/rfb.js"),
        format!("/{}/", &token[..63]),
    ] {
        assert_eq!(request(port, "GET", &path, None, &[]).status, 404, "{path}");
    }
    // A foreign Host (DNS rebinding) or another method: refused.
    let page = format!("/{token}/");
    assert_eq!(
        request(port, "GET", &page, Some(&format!("localhost:{port}")), &[]).status,
        403
    );
    assert_eq!(request(port, "POST", &page, None, &[]).status, 405);

    // With the token: the page, its script, noVNC scripts only.
    let r = request(port, "GET", &page, None, &[]);
    assert_eq!(r.status, 200);
    assert!(
        r.head
            .contains("Content-Security-Policy: default-src 'none'"),
        "{}",
        r.head
    );
    assert!(r.head.contains("Referrer-Policy: no-referrer"));
    assert!(String::from_utf8_lossy(&r.body).contains("start.js"));
    assert_eq!(
        request(port, "GET", &format!("/{token}"), None, &[]).status,
        301
    );
    assert_eq!(
        request(port, "GET", &format!("/{token}/viewer.js"), None, &[]).status,
        200
    );
    let r = request(
        port,
        "GET",
        &format!("/{token}/novnc/core/rfb.js"),
        None,
        &[],
    );
    assert_eq!(
        (r.status, r.body.as_slice()),
        (200, &b"export default class RFB {}"[..])
    );
    for path in [
        "novnc/vendor/pako/LICENSE",
        "novnc/../Cargo.toml",
        "novnc/core/x.js",
    ] {
        assert_eq!(
            request(port, "GET", &format!("/{token}/{path}"), None, &[]).status,
            404,
            "{path}"
        );
    }

    // The WebSocket needs the session's Origin.
    let ws = format!("/{token}/websockify");
    assert_eq!(
        request(port, "GET", &ws, None, &UPGRADE).status,
        403,
        "no Origin"
    );
    let mut evil = UPGRADE.to_vec();
    evil.push("Origin: http://evil.example");
    assert_eq!(request(port, "GET", &ws, None, &evil).status, 403);
    assert_eq!(
        request(port, "GET", &ws, None, &[]).status,
        400,
        "not an upgrade"
    );

    // The first proper WebSocket relays to the VNC socket.
    let mut s = open_ws(port, &token);
    let banner = websocket::read_frame(&mut s, false).unwrap().unwrap();
    assert_eq!(
        (banner.opcode, banner.payload.as_slice()),
        (OP_BINARY, &b"RFB 003.008\n"[..])
    );
    websocket::write_frame(&mut s, OP_BINARY, b"hello", Some([7, 1, 2, 3])).unwrap();
    let echo = websocket::read_frame(&mut s, false).unwrap().unwrap();
    assert_eq!(echo.payload, b"hello");

    // The token is used up.
    let mut origin = UPGRADE.to_vec();
    let own = format!("Origin: http://127.0.0.1:{port}");
    origin.push(&own);
    assert_eq!(request(port, "GET", &ws, None, &origin).status, 410);
    let r = request(port, "GET", &page, None, &[]);
    assert_eq!(r.status, 410, "a reload gets a clear answer");
    assert!(String::from_utf8_lossy(&r.body).contains("avm console"));

    // Closing ends the session and the listener.
    websocket::write_frame(&mut s, OP_CLOSE, &[0x03, 0xE8], Some([0; 4])).unwrap();
    let end = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(end.connected, "{end:?}");
    assert_eq!((end.bytes_to_guest, end.bytes_to_viewer), (5, 12 + 5));
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        TcpStream::connect(("127.0.0.1", port)).is_err(),
        "listener closed"
    );
}

/// The page needs more than fifty files. A connection for each made it
/// likely that one failed, and without it the page never starts.
#[test]
fn a_browser_loads_all_files_over_one_connection() {
    let vnc = FakeVnc::start("keep");
    let session = open_session(
        vnc.socket.clone(),
        assets(),
        Duration::from_secs(30),
        |_| {},
    )
    .unwrap();
    let (port, token) = (session.port, token_of(&session.url));
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut get = |path: &str| {
        write!(
            s,
            "GET /{token}/{path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"
        )
        .unwrap();
        let head = read_head(&mut s);
        let length = head
            .lines()
            .find_map(|l| l.strip_prefix("Content-Length: "))
            .expect("a length");
        let mut body = vec![0; length.parse().unwrap()];
        s.read_exact(&mut body).unwrap();
        (head, String::from_utf8(body).unwrap())
    };
    let (head, page) = get("");
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert!(head.contains("Connection: keep-alive"), "{head}");
    assert!(page.contains("start.js"), "{page}");
    for file in ["start.js", "viewer.js", "novnc/core/rfb.js"] {
        let (head, _) = get(file);
        assert!(head.starts_with("HTTP/1.1 200"), "{file}: {head}");
    }
    // A refusal ends the connection, as before.
    let (head, _) = get("novnc/core/x.js");
    assert!(head.starts_with("HTTP/1.1 404"), "{head}");
    assert!(head.contains("Connection: close"), "{head}");
    assert_eq!(s.read(&mut [0]).unwrap(), 0);
}

/// A connection from before the end of the session must not outlive it.
#[test]
fn a_kept_connection_ends_with_the_session() {
    let vnc = FakeVnc::start("late");
    let (tx, rx) = mpsc::channel::<SessionEnd>();
    let session = open_session(
        vnc.socket.clone(),
        assets(),
        Duration::from_millis(500),
        move |e| {
            let _ = tx.send(e);
        },
    )
    .unwrap();
    let (port, token) = (session.port, token_of(&session.url));
    let kept = || {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        write!(
            s,
            "GET /{token}/start.js HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"
        )
        .unwrap();
        let head = read_head(&mut s);
        assert!(head.contains("Connection: keep-alive"), "{head}");
        let length = head
            .lines()
            .find_map(|l| l.strip_prefix("Content-Length: "))
            .unwrap();
        let mut body = vec![0; length.parse().unwrap()];
        s.read_exact(&mut body).unwrap();
        s
    };
    let mut streams = [kept(), kept()];
    let end = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(!end.connected, "{end:?}");
    let own = format!("Origin: http://127.0.0.1:{port}");
    let mut upgrade = UPGRADE.to_vec();
    upgrade.push(&own);
    for (s, (path, headers)) in streams
        .iter_mut()
        .zip([("start.js", &[][..]), ("websockify", &upgrade[..])])
    {
        let mut req = format!("GET /{token}/{path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n");
        for h in headers {
            req.push_str(h);
            req.push_str("\r\n");
        }
        s.write_all(format!("{req}\r\n").as_bytes()).unwrap();
        let head = read_head(s);
        assert!(head.starts_with("HTTP/1.1 410"), "{path}: {head}");
        assert!(head.contains("Connection: close"), "{path}: {head}");
    }
}

#[test]
fn a_session_nobody_opens_expires() {
    let vnc = FakeVnc::start("expire");
    let (tx, rx) = mpsc::channel::<SessionEnd>();
    let session = open_session(
        vnc.socket.clone(),
        assets(),
        Duration::from_millis(300),
        move |e| {
            let _ = tx.send(e);
        },
    )
    .unwrap();
    let end = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(!end.connected);
    assert!(end.reason.contains("in time"), "{end:?}");
    std::thread::sleep(Duration::from_millis(100));
    assert!(TcpStream::connect(("127.0.0.1", session.port)).is_err());
}

#[test]
fn a_missing_vnc_socket_is_a_bad_gateway() {
    let vnc = FakeVnc::start("gone");
    let socket = vnc.dir.join("nothing.sock");
    let (tx, rx) = mpsc::channel::<SessionEnd>();
    let session = open_session(socket, assets(), Duration::from_secs(30), move |e| {
        let _ = tx.send(e);
    })
    .unwrap();
    let port = session.port;
    let token = token_of(&session.url);
    let mut headers = UPGRADE.to_vec();
    let own = format!("Origin: http://127.0.0.1:{port}");
    headers.push(&own);
    let r = request(port, "GET", &format!("/{token}/websockify"), None, &headers);
    assert_eq!(r.status, 502);
    let end = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(
        !end.connected && end.reason.contains("VNC socket"),
        "{end:?}"
    );
}

#[test]
fn a_closing_vnc_server_ends_the_session_with_its_reason() {
    let dir = std::env::temp_dir().join(format!("avm-cons-quit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let socket = dir.join("vnc.sock");
    let listener = Listener::bind(&socket).unwrap();
    std::thread::spawn(move || {
        // Like a QEMU that exits: the banner, then the connection closes.
        if let Ok(mut s) = listener.accept() {
            let _ = s.write_all(b"RFB 003.008\n");
        }
    });
    let (tx, rx) = mpsc::channel::<SessionEnd>();
    let session = open_session(socket, assets(), Duration::from_secs(30), move |e| {
        let _ = tx.send(e);
    })
    .unwrap();
    let mut s = open_ws(session.port, &token_of(&session.url));
    let banner = websocket::read_frame(&mut s, false).unwrap().unwrap();
    assert_eq!(banner.payload, b"RFB 003.008\n");
    let close = websocket::read_frame(&mut s, false).unwrap().unwrap();
    assert_eq!(
        (close.opcode, close.payload.as_slice()),
        (OP_CLOSE, &[0x03, 0xE9][..])
    );
    let end = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(end.reason.contains("VNC server closed"), "{end:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn only_a_framed_session_may_be_framed_and_only_by_its_origin() {
    let vnc = FakeVnc::start("frame");
    let plain = open_session(
        vnc.socket.clone(),
        assets(),
        Duration::from_secs(30),
        |_| {},
    )
    .unwrap();
    let framed = open_session_framed(
        vnc.socket.clone(),
        assets(),
        Duration::from_secs(30),
        Some("http://tauri.localhost"),
        |_| {},
    )
    .unwrap();
    let page = |s: &avm_console::Session| {
        let r = request(s.port, "GET", &format!("/{}/", token_of(&s.url)), None, &[]);
        assert_eq!(r.status, 200);
        r.head
    };
    assert!(
        page(&plain).contains("frame-ancestors 'none'"),
        "{}",
        page(&plain)
    );
    let head = page(&framed);
    assert!(
        head.contains("frame-ancestors http://tauri.localhost"),
        "{head}"
    );
    assert!(!head.contains("frame-ancestors 'none'"), "{head}");

    // Anything but one origin is refused before a listener opens.
    for bad in [
        "",
        "tauri.localhost",
        "http://a http://b",
        "http://a;script-src *",
        "'self'",
        "http://a,b",
    ] {
        let e = open_session_framed(
            vnc.socket.clone(),
            assets(),
            Duration::from_secs(30),
            Some(bad),
            |_| {},
        )
        .unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput, "{bad}");
    }
}
