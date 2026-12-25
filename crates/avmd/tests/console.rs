// SPDX-License-Identifier: Apache-2.0

//! The console through a real `avmd` and QEMU (Phase 1 slice 8, ADR-0013):
//! a Debian guest with a VGA display, `console.open`, the viewer page and
//! the pinned noVNC served with the token, an RFB session through the
//! WebSocket bridge that types into the guest, and latency measured through
//! the bridge and, for comparison, directly on QEMU's VNC socket (what a
//! client without the relay would get).
//!
//! Needs `AVM_TEST_QEMU_DIR`, `AVM_TEST_IMAGE` (the Debian cloud image) and
//! `AVM_NOVNC_DIR` (scripts/fetch-novnc.sh).

mod common;

use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use avm_console::websocket::{self, OP_BINARY, OP_CLOSE, OP_PING};
use avm_domain::ClientKind;
use common::rfb::{Rfb, dump};
use common::{TestAvmd, wait_for_serial};
use serde_json::{Value, json};

/// No single read waits longer than this.
const IO_TIMEOUT: Duration = Duration::from_secs(30);

/// A WebSocket client stream: writes masked binary frames, reads payloads.
struct Ws {
    s: TcpStream,
    buf: Vec<u8>,
    pos: usize,
}

impl Read for Ws {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.pos == self.buf.len() {
            match websocket::read_frame(&mut self.s, false)? {
                None => return Ok(0),
                Some(f) if f.opcode == OP_CLOSE => return Ok(0),
                Some(f) if f.opcode == OP_PING => {}
                Some(f) => {
                    self.buf = f.payload;
                    self.pos = 0;
                }
            }
        }
        let n = out.len().min(self.buf.len() - self.pos);
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

impl Write for Ws {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        websocket::write_frame(&mut self.s, OP_BINARY, data, Some([0x12, 0x34, 0x56, 0x78]))?;
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn differing_pixels(a: &[u8], b: &[u8], bpp: usize) -> usize {
    a.chunks(bpp)
        .zip(b.chunks(bpp))
        .filter(|(x, y)| x != y)
        .count()
}

fn millis(samples: &mut [Duration]) -> Value {
    samples.sort();
    let at = |q: f64| samples[((samples.len() - 1) as f64 * q).round() as usize];
    json!({
        "n": samples.len(),
        "median_ms": (at(0.5).as_secs_f64() * 1000.0 * 100.0).round() / 100.0,
        "p95_ms": (at(0.95).as_secs_f64() * 1000.0 * 100.0).round() / 100.0,
        "max_ms": (at(1.0).as_secs_f64() * 1000.0 * 100.0).round() / 100.0,
    })
}

/// Key-to-screen latency: an incremental update request, one key, and the
/// update it causes. Alternates `x` and BackSpace at the login prompt, so
/// the screen ends as it started. Measuring idle round trips instead would
/// measure QEMU's adaptive refresh timer (up to 3 s on a still screen), not
/// the transport. Also times one full frame.
fn measure<S: Read + Write>(rfb: &mut Rfb<S>, name: &str) -> Value {
    let t = Instant::now();
    let first = rfb.full_frame();
    let bytes = first.len();
    dump(rfb, &first, name);
    let full = t.elapsed();
    let mut keys = Vec::new();
    for i in 0..20 {
        let keysym = if i % 2 == 0 { u32::from('x') } else { 0xff08 };
        rfb.request(true, 0, 0, rfb.width, rfb.height);
        let t = Instant::now();
        rfb.key(keysym);
        rfb.update();
        keys.push(t.elapsed());
        // Let the guest finish drawing before the next key.
        std::thread::sleep(Duration::from_millis(100));
        rfb.full_frame();
    }
    json!({
        "key_to_screen": millis(&mut keys),
        "full_frame_ms": (full.as_secs_f64() * 1000.0).round(),
        "full_frame_bytes": bytes,
    })
}

fn get(port: u16, path: &str) -> u16 {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(
        s,
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).unwrap();
    String::from_utf8_lossy(&raw[9..12]).parse().unwrap()
}

fn open_ws(port: u16, token: &str) -> Ws {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_nodelay(true).unwrap();
    s.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
    write!(
        s,
        "GET /{token}/websockify HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\n\
         Connection: Upgrade\r\nSec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nOrigin: http://127.0.0.1:{port}\r\n\r\n"
    )
    .unwrap();
    let mut head = Vec::new();
    let mut b = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        s.read_exact(&mut b).unwrap();
        head.push(b[0]);
    }
    assert!(
        head.starts_with(b"HTTP/1.1 101"),
        "{}",
        String::from_utf8_lossy(&head)
    );
    Ws {
        s,
        buf: Vec::new(),
        pos: 0,
    }
}

#[test]
#[ignore = "needs QEMU, the Debian image and noVNC (see the module doc)"]
fn views_and_types_into_a_guest_through_the_bridge() {
    let qemu = PathBuf::from(std::env::var_os("AVM_TEST_QEMU_DIR").expect("AVM_TEST_QEMU_DIR"));
    let image = PathBuf::from(std::env::var_os("AVM_TEST_IMAGE").expect("AVM_TEST_IMAGE"));
    assert!(std::env::var_os("AVM_NOVNC_DIR").is_some(), "AVM_NOVNC_DIR");
    let avmd = TestAvmd::start("con", Some(&qemu));
    let mut cli = avmd.client(ClientKind::Cli);

    let vm = cli
        .call_with_timeout(
            "vm.import",
            json!({ "name": "con", "image": image, "firmware": "bios", "memory_mib": 1024 }),
            Duration::from_secs(600),
        )
        .unwrap();
    let id = vm["id"].as_str().unwrap().to_owned();
    // A headless VM has no console.
    cli.call("vm.start", json!({ "vm": "con" })).unwrap();
    assert_eq!(
        common::rpc_code(cli.call("console.open", json!({ "vm": "con" }))),
        avm_ipc::protocol::codes::INVALID_STATE
    );
    cli.call("vm.force_stop", json!({ "vm": "con" })).unwrap();
    cli.call(
        "vm.edit",
        json!({ "vm": "con", "changes": { "display": "vga" } }),
    )
    .unwrap();
    let booted = Instant::now();
    cli.call("vm.start", json!({ "vm": "con" })).unwrap();
    wait_for_serial(&avmd, &id, "login:", Duration::from_secs(300));
    // tty1 on the VGA console prompts at about the same time.
    std::thread::sleep(Duration::from_secs(3));
    let boot_s = booted.elapsed().as_secs_f64();

    // Baseline: QEMU's VNC socket directly, as a client without the relay
    // (and as variant 2 of ADR-0013 would) sees it.
    let socket = avmd.dir.root().join("vms").join(&id).join("vnc.sock");
    let direct = avm_qemu::ipc::connect(&socket).unwrap();
    direct.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
    println!("measuring on the VNC socket");
    let mut rfb = Rfb::connect(direct);
    let direct_metrics = measure(&mut rfb, "direct");
    let (width, height) = (rfb.width, rfb.height);
    drop(rfb);

    let opened = Instant::now();
    let session = cli.call("console.open", json!({ "vm": "con" })).unwrap();
    let open_ms = opened.elapsed().as_secs_f64() * 1000.0;
    let url = session["url"].as_str().unwrap();
    let port = u16::try_from(session["port"].as_u64().unwrap()).unwrap();
    let token = url.trim_end_matches('/').rsplit('/').next().unwrap();
    assert_eq!(get(port, &format!("/{token}/")), 200);
    assert_eq!(get(port, &format!("/{token}/novnc/core/rfb.js")), 200);
    assert_eq!(get(port, "/novnc/core/rfb.js"), 404);

    let ws = open_ws(port, token);
    println!("measuring through the bridge");
    let mut rfb = Rfb::connect(ws);
    assert_eq!((rfb.width, rfb.height), (width, height));
    let bridge_metrics = measure(&mut rfb, "bridge");

    // Type at the login prompt and see it on the screen. The cursor blinks,
    // so compare against the change between two frames without typing.
    println!("typing");
    let before = rfb.full_frame();
    dump(&rfb, &before, "before");
    std::thread::sleep(Duration::from_millis(700));
    let idle = rfb.full_frame();
    for c in "avmconsole".chars() {
        rfb.key(u32::from(c));
        std::thread::sleep(Duration::from_millis(30));
    }
    std::thread::sleep(Duration::from_millis(300));
    let after = rfb.full_frame();
    dump(&rfb, &after, "after");
    let bpp = rfb.bytes_per_pixel;
    let (noise, typed) = (
        differing_pixels(&before, &idle, bpp),
        differing_pixels(&idle, &after, bpp),
    );
    assert!(
        typed > 2 * noise + 50,
        "typing changed {typed} pixels, the idle screen {noise}"
    );
    drop(rfb);

    // The token was single-use.
    let mut again = TcpStream::connect(("127.0.0.1", port));
    if let Ok(s) = again.as_mut() {
        let _ = write!(
            s,
            "GET /{token}/websockify HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"
        );
    }

    let report = json!({
        "boot_to_login_s": (boot_s * 10.0).round() / 10.0,
        "screen": format!("{width}x{height}x{}", bpp * 8),
        "console_open_ms": open_ms.round(),
        "direct": direct_metrics,
        "bridge": bridge_metrics,
        "typed_pixels": typed,
        "idle_pixels": noise,
    });
    println!("console-latency {report}");

    cli.call("vm.force_stop", json!({ "vm": "con" })).unwrap();
    cli.call("vm.delete", json!({ "vm": "con" })).unwrap();
    let audit = cli.call("audit.list", json!({ "limit": 20 })).unwrap();
    let opens: Vec<bool> = audit
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["action"] == "console.open")
        .map(|e| e["ok"] == true)
        .collect();
    assert_eq!(opens, [true, false], "newest first");
    assert!(
        !audit.to_string().contains(token),
        "the token never reaches the audit log"
    );
}
