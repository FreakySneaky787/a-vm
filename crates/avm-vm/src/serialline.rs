// SPDX-License-Identifier: Apache-2.0

//! The second serial line of an ISO VM with a serial console login (ISO
//! templates, slice 2). QEMU serves it on a socket; A-VM holds the one
//! connection, keeps what the guest sends in a buffer and in
//! `console.log`, and lets one user at a time ([`SerialLine::claim`]) log
//! in and run commands.
//!
//! Only what the guest sends is logged, never what A-VM sends. Secrets
//! sent with [`SerialLine::send_secret`] are also replaced by `***` in the
//! log, in case a guest echoes one back.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The log of the second serial port, in the VM's directory.
pub const CONSOLE_LOG: &str = "console.log";
/// How much of the guest's output is kept in memory per boot.
pub const MAX_BUFFER_BYTES: usize = 4 << 20;
/// What replaces a secret in the log.
const REDACTED: &[u8] = b"***";

/// A connection's two halves.
pub type Halves = (Box<dyn Read + Send>, Box<dyn Write + Send>);
/// Opens the connection to the serial port; called again after it breaks
/// (QEMU relaunched for a guest reboot).
pub type Connector = Box<dyn Fn() -> io::Result<Halves> + Send + Sync>;

/// The serial line of one running VM.
pub struct SerialLine {
    connect: Connector,
    log: PathBuf,
    state: Mutex<State>,
    claimed: AtomicBool,
    stopped: AtomicBool,
    boots: AtomicU32,
    /// Whether the guest's output goes to the log.
    logging: AtomicBool,
}

#[derive(Default)]
struct State {
    writer: Option<Box<dyn Write + Send>>,
    /// The guest's output of this boot (its tail, at most
    /// [`MAX_BUFFER_BYTES`]) and the offset of its first byte.
    buffer: Vec<u8>,
    offset: u64,
    secrets: Vec<Vec<u8>>,
}

/// The exclusive use of a [`SerialLine`]; ends when dropped.
pub struct SerialClaim {
    line: Arc<SerialLine>,
}

impl SerialClaim {
    pub fn line(&self) -> &Arc<SerialLine> {
        &self.line
    }
}

impl Drop for SerialClaim {
    fn drop(&mut self) {
        self.line.claimed.store(false, Ordering::SeqCst);
    }
}

impl SerialLine {
    /// Starts reading from the port in the background; `log` is created
    /// (or appended to).
    pub fn start(log: PathBuf, connect: Connector) -> Arc<SerialLine> {
        let line = Arc::new(SerialLine {
            connect,
            log,
            state: Mutex::new(State::default()),
            claimed: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            boots: AtomicU32::new(1),
            logging: AtomicBool::new(true),
        });
        let reader = Arc::clone(&line);
        std::thread::spawn(move || reader.read_loop());
        line
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Connects, reads until the connection ends, connects again; until
    /// stopped. The log gets whole lines, redacted.
    fn read_loop(&self) {
        let mut log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log)
            .ok();
        let mut line_buf = Vec::new();
        let mut chunk = [0u8; 4096];
        while !self.stopped.load(Ordering::SeqCst) {
            let Ok((mut reader, writer)) = (self.connect)() else {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            };
            self.state().writer = Some(writer);
            while !self.stopped.load(Ordering::SeqCst) {
                match reader.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        self.keep(&chunk[..n]);
                        line_buf.extend_from_slice(&chunk[..n]);
                        while let Some(end) = line_buf.iter().position(|b| *b == b'\n') {
                            let rest = line_buf.split_off(end + 1);
                            self.write_log(&mut log, &line_buf);
                            line_buf = rest;
                        }
                        if line_buf.len() > 4096 {
                            self.write_log(&mut log, &line_buf);
                            line_buf.clear();
                        }
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock
                                | io::ErrorKind::TimedOut
                                | io::ErrorKind::Interrupted
                        ) => {}
                    Err(_) => break,
                }
            }
            self.state().writer = None;
        }
        self.write_log(&mut log, &line_buf);
    }

    fn keep(&self, bytes: &[u8]) {
        let mut s = self.state();
        s.buffer.extend_from_slice(bytes);
        if s.buffer.len() > MAX_BUFFER_BYTES {
            let drop = s.buffer.len() - MAX_BUFFER_BYTES;
            s.buffer.drain(..drop);
            s.offset += drop as u64;
        }
    }

    fn write_log(&self, log: &mut Option<File>, bytes: &[u8]) {
        if bytes.is_empty() || !self.logging.load(Ordering::SeqCst) {
            return;
        }
        let mut out = bytes.to_vec();
        for secret in &self.state().secrets {
            out = redact(&out, secret);
        }
        if let Some(f) = log.as_mut() {
            let _ = f.write_all(&out);
        }
    }

    /// The guest's output since the last boot, and the offset of its first
    /// byte within that boot's output.
    pub fn received(&self) -> (u64, Vec<u8>) {
        let s = self.state();
        (s.offset, s.buffer.clone())
    }

    /// The guest's output of this boot from offset `pos` on, and the
    /// offset after it. What the buffer no longer holds is left out.
    pub fn received_since(&self, pos: u64) -> (u64, Vec<u8>) {
        let s = self.state();
        let start = usize::try_from(pos.saturating_sub(s.offset))
            .unwrap_or(usize::MAX)
            .min(s.buffer.len());
        (s.offset + s.buffer.len() as u64, s.buffer[start..].to_vec())
    }

    /// Turns the log off and on again: a file on its way out of the guest
    /// is megabytes of base64, which would bury what the log is for.
    pub fn set_logging(&self, on: bool) {
        self.logging.store(on, Ordering::SeqCst);
    }

    /// Sends bytes to the guest.
    pub fn send(&self, bytes: &[u8]) -> io::Result<()> {
        let mut s = self.state();
        let writer = s.writer.as_mut().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotConnected,
                "the serial line is not connected",
            )
        })?;
        writer.write_all(bytes)?;
        writer.flush()
    }

    /// Sends a secret: like [`SerialLine::send`], and from now on it is
    /// replaced by `***` wherever the guest's output in the log holds it.
    pub fn send_secret(&self, secret: &[u8]) -> io::Result<()> {
        let bare = secret.strip_suffix(b"\n").unwrap_or(secret);
        let bare = bare.strip_suffix(b"\r").unwrap_or(bare);
        if !bare.is_empty() {
            let mut s = self.state();
            if !s.secrets.iter().any(|x| x == bare) {
                s.secrets.push(bare.to_vec());
            }
        }
        self.send(secret)
    }

    /// The line for one user at a time.
    pub fn claim(self: &Arc<Self>) -> Result<SerialClaim, String> {
        if self.claimed.swap(true, Ordering::SeqCst) {
            return Err("the serial console is in use".into());
        }
        Ok(SerialClaim {
            line: Arc::clone(self),
        })
    }

    /// How many boots this VM run has had (1 at the start).
    pub fn boots(&self) -> u32 {
        self.boots.load(Ordering::SeqCst)
    }

    /// The guest rebooted: its output starts anew.
    pub fn new_boot(&self) {
        self.boots.fetch_add(1, Ordering::SeqCst);
        let mut s = self.state();
        s.buffer.clear();
        s.offset = 0;
    }

    /// Ends the background reading.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
    }
}

/// `bytes` with every occurrence of `secret` replaced by [`REDACTED`].
fn redact(bytes: &[u8], secret: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i..].starts_with(secret) {
            out.extend_from_slice(REDACTED);
            i += secret.len();
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

/// An in-memory serial port, for tests here and in the controller.
pub mod memory {
    use super::*;
    use std::sync::mpsc::{Receiver, Sender, channel};

    /// The guest's side of an in-memory serial port.
    #[derive(Clone)]
    pub struct GuestEnd {
        to_avm: Arc<Mutex<Option<Sender<Vec<u8>>>>>,
        from_avm: Arc<Mutex<Vec<u8>>>,
        pending: Arc<Mutex<Option<Receiver<Vec<u8>>>>>,
    }

    impl GuestEnd {
        /// The guest writes `bytes` to A-VM.
        pub fn write(&self, bytes: &[u8]) {
            if let Some(tx) = self.to_avm.lock().unwrap().as_ref() {
                let _ = tx.send(bytes.to_vec());
            }
        }

        /// Whether A-VM is connected. Like QEMU, the port drops what the
        /// guest writes while nobody is.
        pub fn connected(&self) -> bool {
            self.to_avm.lock().unwrap().is_some() && self.pending.lock().unwrap().is_none()
        }

        /// Everything A-VM has sent so far.
        pub fn sent(&self) -> Vec<u8> {
            self.from_avm.lock().unwrap().clone()
        }

        /// Takes what A-VM has sent so far.
        pub fn take_sent(&self) -> Vec<u8> {
            std::mem::take(&mut *self.from_avm.lock().unwrap())
        }

        /// Breaks the connection; the next connect gets a fresh one.
        pub fn hang_up(&self) {
            *self.to_avm.lock().unwrap() = None;
        }
    }

    struct MemReader {
        rx: Receiver<Vec<u8>>,
        pending: Vec<u8>,
    }

    impl Read for MemReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.pending.is_empty() {
                match self.rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(bytes) => self.pending = bytes,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        return Err(io::ErrorKind::WouldBlock.into());
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Ok(0),
                }
            }
            let n = buf.len().min(self.pending.len());
            buf[..n].copy_from_slice(&self.pending[..n]);
            self.pending.drain(..n);
            Ok(n)
        }
    }

    struct MemWriter(Arc<Mutex<Vec<u8>>>);

    impl Write for MemWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// A connector to a fresh in-memory port, and the guest's end of it.
    pub fn port() -> (Connector, GuestEnd) {
        let guest = GuestEnd {
            to_avm: Arc::new(Mutex::new(None)),
            from_avm: Arc::new(Mutex::new(Vec::new())),
            pending: Arc::new(Mutex::new(None)),
        };
        let g = guest.clone();
        let connect: Connector =
            Box::new(move || {
                let mut slot = g.to_avm.lock().unwrap();
                if slot.is_none() {
                    let (tx, rx) = channel();
                    *slot = Some(tx);
                    *g.pending.lock().unwrap() = Some(rx);
                }
                let rx =
                    g.pending.lock().unwrap().take().ok_or_else(|| {
                        io::Error::new(io::ErrorKind::AddrInUse, "already connected")
                    })?;
                Ok((
                    Box::new(MemReader {
                        rx,
                        pending: Vec::new(),
                    }) as Box<dyn Read + Send>,
                    Box::new(MemWriter(Arc::clone(&g.from_avm))) as Box<dyn Write + Send>,
                ))
            });
        (connect, guest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn log_path(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("avm-serialline-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d.join("console.log")
    }

    fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !f() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn log_of(path: &std::path::Path) -> String {
        String::from_utf8_lossy(&std::fs::read(path).unwrap_or_default()).into_owned()
    }

    #[test]
    fn received_bytes_are_logged_and_sent_ones_are_not() {
        let log = log_path("log");
        let (connect, guest) = memory::port();
        let line = SerialLine::start(log.clone(), connect);
        wait_until("the connection", || guest.connected());
        guest.write(b"debian login: ");
        wait_until("the prompt", || line.received().1.ends_with(b"login: "));
        line.send(b"user\n").unwrap();
        assert_eq!(guest.sent(), b"user\n");
        guest.write(b"\r\n");
        line.stop();
        wait_until("the log", || log_of(&log).contains("login: "));
        assert!(!log_of(&log).contains("user"), "{}", log_of(&log));
        let _ = std::fs::remove_dir_all(log.parent().unwrap());
    }

    #[test]
    fn a_password_never_reaches_the_log() {
        let log = log_path("pw");
        let (connect, guest) = memory::port();
        let line = SerialLine::start(log.clone(), connect);
        wait_until("the connection", || guest.connected());
        guest.write(b"Password: ");
        wait_until("the prompt", || line.received().1.ends_with(b"Password: "));
        line.send_secret(b"s3cr3t-pw\n").unwrap();
        // A guest that echoes it, split over two writes.
        guest.write(b"s3cr");
        guest.write(b"3t-pw\r\nLogin incorrect\r\n");
        wait_until("the echo", || line.received().1.ends_with(b"incorrect\r\n"));
        line.stop();
        wait_until("the log", || log_of(&log).contains("incorrect"));
        let logged = log_of(&log);
        assert!(!logged.contains("s3cr"), "{logged}");
        assert!(logged.contains("***"), "{logged}");
        let _ = std::fs::remove_dir_all(log.parent().unwrap());
    }

    #[test]
    fn output_is_read_from_an_offset_and_can_stay_out_of_the_log() {
        let log = log_path("since");
        let (connect, guest) = memory::port();
        let line = SerialLine::start(log.clone(), connect);
        wait_until("the connection", || guest.connected());
        guest.write(b"one\n");
        wait_until("one", || line.received_since(0) == (4, b"one\n".to_vec()));
        wait_until("the log", || log_of(&log) == "one\n");
        line.set_logging(false);
        guest.write(b"QUJD\n");
        wait_until("two", || line.received_since(4) == (9, b"QUJD\n".to_vec()));
        assert_eq!(line.received_since(9), (9, Vec::new()));
        assert_eq!(line.received_since(99), (9, Vec::new()));
        // The reader logs right after it keeps; let it pass the last line.
        std::thread::sleep(Duration::from_millis(200));
        line.set_logging(true);
        guest.write(b"three\n");
        wait_until("three", || log_of(&log) == "one\nthree\n");
        line.stop();
        let _ = std::fs::remove_dir_all(log.parent().unwrap());
    }

    #[test]
    fn only_one_claim_at_a_time() {
        let (connect, _guest) = memory::port();
        let line = SerialLine::start(log_path("claim"), connect);
        let first = line.claim().unwrap();
        assert_eq!(
            line.claim().err().as_deref(),
            Some("the serial console is in use")
        );
        drop(first);
        assert!(line.claim().is_ok());
        line.stop();
    }

    #[test]
    fn a_new_boot_starts_the_output_anew() {
        let (connect, guest) = memory::port();
        let line = SerialLine::start(log_path("boot"), connect);
        assert_eq!(line.boots(), 1);
        wait_until("the connection", || guest.connected());
        guest.write(b"first boot\n");
        wait_until("output", || !line.received().1.is_empty());
        line.new_boot();
        assert_eq!(line.boots(), 2);
        assert_eq!(line.received(), (0, Vec::new()));
        // After a relaunch the port is new: A-VM connects again.
        guest.hang_up();
        wait_until("the reconnection", || guest.connected());
        guest.write(b"second\n");
        wait_until("output after reconnect", || {
            line.received().1 == b"second\n"
        });
        line.stop();
    }
}
