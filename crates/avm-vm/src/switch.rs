// SPDX-License-Identifier: Apache-2.0

//! The private network between the VMs of one test target (ADR-0041).
//!
//! QEMU serves the frames of a VM's second network card on a local socket
//! (`-netdev stream`). The switch connects to the socket of every VM and
//! passes each frame on to all the others. Nothing of it is reachable from
//! the host's network, and two switches never meet.
//!
//! It is also where a test breaks that network ([`Fault`], ADR-0042).

use std::collections::BTreeMap;
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use avm_qemu::ipc::{self, LocalStream, POLL_INTERVAL};

/// Where QEMU serves the frames of a VM whose sockets are in `run_dir`.
pub fn socket(run_dir: &Path) -> PathBuf {
    run_dir.join("net.sock")
}

/// The longest frame that is passed on. QEMU sends up to 64 KiB and a
/// header; more is no frame.
const MAX_FRAME_BYTES: usize = 128 << 10;
/// Frames that wait for a VM. When it does not keep up (it may be paused),
/// further ones are dropped, as by any switch.
const QUEUED_FRAMES: usize = 256;
/// Frames that are held back for a VM because its connection is slow, in
/// bytes. Further ones are dropped.
const MAX_HELD_BYTES: usize = 16 << 20;
/// Between two attempts to reach a VM's QEMU.
const RETRY: Duration = Duration::from_millis(100);

/// A frame as it goes over a socket: its length, then its bytes.
type Framed = Arc<[u8]>;

/// What is wrong with a VM's connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Fault {
    #[default]
    None,
    /// Nothing gets through, and the VM is not told.
    Cut,
    /// Each frame from and to the VM waits for `delay`, and `loss_percent`
    /// of them never arrive. The same ones every time, so that a test that
    /// fails can fail again.
    Slow { delay: Duration, loss_percent: u8 },
}

/// The switch; it ends when dropped.
#[derive(Default)]
pub struct Switch {
    ports: Arc<Ports>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

#[derive(Default)]
struct Ports {
    ended: AtomicBool,
    links: Mutex<Vec<Link>>,
}

/// One VM's connection.
#[derive(Default)]
struct Link {
    /// Where the frames for the VM go; `None` while it is not connected.
    queue: Option<SyncSender<Waiting>>,
    fault: Fault,
    /// Which frames get lost, from the VM and to it.
    from: Luck,
    to: Luck,
}

/// A frame, and when it may arrive at the earliest.
struct Waiting {
    due: Option<Instant>,
    /// The port of the VM that sent it.
    from: usize,
    framed: Framed,
}

/// A fixed sequence of numbers without a visible pattern (xorshift32).
struct Luck(u32);

impl Default for Luck {
    fn default() -> Luck {
        Luck(0x2545_f491)
    }
}

impl Luck {
    /// Whether this one of a hundred is among the first `percent`.
    fn hits(&mut self, percent: u8) -> bool {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 % 100 < percent.into()
    }
}

impl Fault {
    /// How long a frame waits at this end of its way; `None`: it is lost.
    fn delay(self, luck: &mut Luck) -> Option<Duration> {
        match self {
            Fault::None => Some(Duration::ZERO),
            Fault::Cut => None,
            Fault::Slow {
                delay,
                loss_percent,
            } => (!luck.hits(loss_percent)).then_some(delay),
        }
    }
}

impl Switch {
    /// Adds the VM whose QEMU serves its network at `socket`, at the next
    /// port, from 0. It is connected as soon as QEMU is there, and again
    /// when a new QEMU follows, as at a guest reboot under WHPX.
    pub fn plug(&self, socket: PathBuf) {
        let port = {
            let mut links = self.ports.links();
            links.push(Link::default());
            links.len() - 1
        };
        let ports = Arc::clone(&self.ports);
        let thread = std::thread::spawn(move || ports.serve(port, &socket));
        self.threads
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(thread);
    }

    /// Breaks or repairs the connection of the VM at `port`, in place of
    /// what was wrong with it before.
    pub fn set_fault(&self, port: usize, fault: Fault) {
        if let Some(link) = self.ports.links().get_mut(port) {
            link.fault = fault;
            link.from = Luck::default();
            link.to = Luck::default();
        }
    }
}

impl Drop for Switch {
    fn drop(&mut self) {
        self.ports.ended.store(true, Ordering::SeqCst);
        let threads = std::mem::take(&mut *self.threads.lock().unwrap_or_else(|e| e.into_inner()));
        for t in threads {
            let _ = t.join();
        }
    }
}

impl Ports {
    fn links(&self) -> MutexGuard<'_, Vec<Link>> {
        self.links.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn ended(&self) -> bool {
        self.ended.load(Ordering::SeqCst)
    }

    fn serve(&self, port: usize, socket: &Path) {
        while !self.ended() {
            if let Ok(stream) = ipc::connect(socket) {
                // However the connection ends, it is made again.
                let _ = self.carry(port, stream);
                self.links()[port].queue = None;
            }
            std::thread::sleep(RETRY);
        }
    }

    /// Passes frames on in both directions until the connection ends.
    fn carry(&self, port: usize, stream: LocalStream) -> io::Result<()> {
        let mut out = stream.try_clone()?;
        out.set_write_timeout(Some(POLL_INTERVAL))?;
        let (queue, waiting) = sync_channel(QUEUED_FRAMES);
        self.links()[port].queue = Some(queue);
        let gone = AtomicBool::new(false);
        std::thread::scope(|s| {
            let over = || gone.load(Ordering::SeqCst) || self.ended();
            s.spawn(move || {
                let _ = send_frames(&waiting, &mut out, &over, &|from| self.is_cut(from, port));
            });
            let result = self.receive_frames(port, stream);
            gone.store(true, Ordering::SeqCst);
            result
        })
    }

    /// Whether nothing gets from one of the VMs to the other.
    fn is_cut(&self, from: usize, to: usize) -> bool {
        let links = self.links();
        [from, to]
            .iter()
            .any(|port| links.get(*port).is_some_and(|l| l.fault == Fault::Cut))
    }

    fn receive_frames(&self, port: usize, stream: LocalStream) -> io::Result<()> {
        let mut stream = BufReader::with_capacity(MAX_FRAME_BYTES, stream);
        loop {
            let mut head = [0u8; 4];
            self.fill(&mut stream, &mut head)?;
            let len = u32::from_be_bytes(head) as usize;
            if len > MAX_FRAME_BYTES {
                return Err(io::Error::other("no frame is that long"));
            }
            let mut framed = vec![0u8; head.len() + len];
            framed[..head.len()].copy_from_slice(&head);
            self.fill(&mut stream, &mut framed[head.len()..])?;
            self.pass_on(port, &framed.into());
        }
    }

    fn pass_on(&self, port: usize, framed: &Framed) {
        let mut links = self.links();
        let sender = &mut links[port];
        let Some(first) = sender.fault.delay(&mut sender.from) else {
            return;
        };
        for (other, link) in links.iter_mut().enumerate() {
            if other == port {
                continue;
            }
            let Some(second) = link.fault.delay(&mut link.to) else {
                continue;
            };
            let delay = first + second;
            if let Some(queue) = &link.queue {
                let _ = queue.try_send(Waiting {
                    due: (!delay.is_zero()).then(|| Instant::now() + delay),
                    from: port,
                    framed: Arc::clone(framed),
                });
            }
        }
    }

    /// `read_exact` over the socket's short read timeout.
    fn fill(&self, stream: &mut impl Read, mut buf: &mut [u8]) -> io::Result<()> {
        while !buf.is_empty() {
            if self.ended() {
                return Err(io::Error::other("the switch ended"));
            }
            match stream.read(buf) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(n) => buf = &mut buf[n..],
                Err(e) if is_pause(&e) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

/// Frames that wait for their time, the next one first.
#[derive(Default)]
struct Held {
    frames: BTreeMap<(Instant, u64), (usize, Framed)>,
    bytes: usize,
    count: u64,
}

impl Held {
    fn add(&mut self, due: Instant, from: usize, framed: Framed) {
        if self.bytes + framed.len() <= MAX_HELD_BYTES {
            self.bytes += framed.len();
            self.count += 1;
            self.frames.insert((due, self.count), (from, framed));
        }
    }

    /// The next frame and the port it comes from, if its time has come.
    fn take(&mut self) -> Option<(usize, Framed)> {
        let next = self.frames.first_entry()?;
        if next.key().0 > Instant::now() {
            return None;
        }
        let (from, framed) = next.remove();
        self.bytes -= framed.len();
        Some((from, framed))
    }

    /// How long there is nothing to do.
    fn pause(&self) -> Duration {
        let next = self.frames.first_key_value().map(|((due, _), _)| *due);
        next.map_or(POLL_INTERVAL, |due| {
            due.saturating_duration_since(Instant::now())
                .min(POLL_INTERVAL)
        })
    }
}

fn send_frames(
    waiting: &Receiver<Waiting>,
    out: &mut impl Write,
    over: &dyn Fn() -> bool,
    cut_off: &dyn Fn(usize) -> bool,
) -> io::Result<()> {
    let mut held = Held::default();
    while !over() {
        let framed = match held.take() {
            // What was on its way when the connection was cut is lost.
            Some((from, _)) if cut_off(from) => continue,
            Some((_, framed)) => framed,
            None => match waiting.recv_timeout(held.pause()) {
                Ok(Waiting {
                    due: None, framed, ..
                }) => framed,
                Ok(Waiting {
                    due: Some(due),
                    from,
                    framed,
                }) => {
                    held.add(due, from, framed);
                    continue;
                }
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => break,
            },
        };
        // Not `write_all`: after a timeout it would lose its place in the
        // frame, and every later length would be read at the wrong place.
        let mut left = &framed[..];
        while !left.is_empty() && !over() {
            match out.write(left) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => left = &left[n..],
                Err(e) if is_pause(&e) => {}
                Err(e) => return Err(e),
            }
        }
    }
    Ok(())
}

/// Nothing to read, or no room to write, for the moment.
fn is_pause(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
    )
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use avm_ipc::transport::{Listener, Stream};

    use super::*;

    /// QEMU's side of one VM.
    struct Guest {
        listener: Listener,
        socket: PathBuf,
    }

    impl Guest {
        fn new(dir: &std::path::Path, name: &str) -> Guest {
            let socket = dir.join(name);
            let _ = std::fs::remove_file(&socket);
            Guest {
                listener: Listener::bind(&socket).unwrap(),
                socket,
            }
        }

        fn accept(&self) -> Stream {
            let stream = self.listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            stream
        }
    }

    fn send(stream: &mut Stream, frame: &[u8]) {
        let len = u32::try_from(frame.len()).unwrap().to_be_bytes();
        stream.write_all(&[&len, frame].concat()).unwrap();
    }

    /// The next frame that is not one of [`until_linked`]'s.
    fn receive(stream: &mut Stream) -> Vec<u8> {
        loop {
            let mut len = [0u8; 4];
            stream.read_exact(&mut len).unwrap();
            let mut frame = vec![0u8; u32::from_be_bytes(len) as usize];
            stream.read_exact(&mut frame).unwrap();
            if frame != b"?" {
                return frame;
            }
        }
    }

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("asw-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Sends from `from` until `to` has something: a frame that comes before
    /// the other side is connected is lost, as on a real cable.
    fn until_linked(from: &mut Stream, to: &mut Stream) {
        to.set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut byte = [0u8; 1];
        loop {
            send(from, b"?");
            if to.read(&mut byte).is_ok_and(|n| n == 1) {
                break;
            }
            assert!(Instant::now() < deadline, "the ports are not linked");
        }
        // The rest of that frame, and those that came after it.
        while to.read(&mut byte).is_ok_and(|n| n == 1) {}
        to.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    }

    #[test]
    fn a_frame_reaches_every_other_vm_and_not_its_sender() {
        let dir = scratch("all");
        let guests = ["a", "b", "c"].map(|n| Guest::new(&dir, n));
        let switch = Switch::default();
        for g in &guests {
            switch.plug(g.socket.clone());
        }
        let [mut a, mut b, mut c] = guests.each_ref().map(Guest::accept);
        until_linked(&mut a, &mut b);
        until_linked(&mut b, &mut c);
        until_linked(&mut c, &mut a);
        // In pieces, as a socket may give them.
        let frame: Vec<u8> = (0..=255u8).cycle().take(1514).collect();
        let bytes = [&1514u32.to_be_bytes()[..], &frame].concat();
        for piece in [&bytes[..2], &bytes[2..700], &bytes[700..]] {
            a.write_all(piece).unwrap();
            std::thread::sleep(Duration::from_millis(5));
        }
        send(&mut a, b"second");
        for other in [&mut b, &mut c] {
            assert_eq!(receive(other), frame);
            assert_eq!(receive(other), b"second");
        }
        // The next frame the sender gets is one of another VM.
        send(&mut b, b"from b");
        assert_eq!(receive(&mut a), b"from b");
        drop(switch);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_vm_that_reads_nothing_does_not_hold_up_the_others() {
        let dir = scratch("slow");
        let guests = ["a", "b", "c"].map(|n| Guest::new(&dir, n));
        let switch = Switch::default();
        for g in &guests {
            switch.plug(g.socket.clone());
        }
        let [mut a, mut b, _paused] = guests.each_ref().map(Guest::accept);
        until_linked(&mut a, &mut b);
        // Far more than the sockets and queues hold.
        let frame = vec![7u8; 60_000];
        let started = Instant::now();
        for _ in 0..500 {
            send(&mut a, &frame);
            assert_eq!(receive(&mut b).len(), frame.len());
        }
        assert!(started.elapsed() < Duration::from_secs(10));
        // It ends although one side never read.
        let started = Instant::now();
        drop(switch);
        assert!(started.elapsed() < Duration::from_secs(3));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_vm_that_comes_back_is_connected_again() {
        let dir = scratch("back");
        let guests = ["a", "b"].map(|n| Guest::new(&dir, n));
        let switch = Switch::default();
        // Its QEMU is not up yet.
        let late = dir.join("late");
        switch.plug(late.clone());
        for g in &guests {
            switch.plug(g.socket.clone());
        }
        let [mut a, mut b] = guests.each_ref().map(Guest::accept);
        until_linked(&mut a, &mut b);
        // A guest reboot under WHPX is a new QEMU on the same socket path.
        drop(b);
        let mut b = guests[1].accept();
        until_linked(&mut a, &mut b);
        send(&mut b, b"here again");
        assert_eq!(receive(&mut a), b"here again");
        let c = Guest::new(&dir, "late");
        let mut c = c.accept();
        until_linked(&mut a, &mut c);
        drop(switch);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_length_no_frame_has_ends_the_connection() {
        let dir = scratch("len");
        let g = Guest::new(&dir, "a");
        let switch = Switch::default();
        switch.plug(g.socket.clone());
        let mut a = g.accept();
        a.write_all(&u32::MAX.to_be_bytes()).unwrap();
        // It hangs up instead of waiting for 4 GiB, and calls again.
        assert_eq!(a.read(&mut [0u8; 1]).unwrap_or(0), 0);
        g.accept();
        drop(switch);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Three linked VMs on a switch.
    fn linked(tag: &str) -> (Switch, [Stream; 3], PathBuf) {
        let dir = scratch(tag);
        let guests = ["a", "b", "c"].map(|n| Guest::new(&dir, n));
        let switch = Switch::default();
        for g in &guests {
            switch.plug(g.socket.clone());
        }
        let [mut a, mut b, mut c] = guests.each_ref().map(Guest::accept);
        until_linked(&mut a, &mut b);
        until_linked(&mut b, &mut c);
        until_linked(&mut c, &mut a);
        (switch, [a, b, c], dir)
    }

    #[test]
    fn a_vm_that_is_cut_off_neither_sends_nor_receives() {
        let (switch, [mut a, mut b, mut c], dir) = linked("cut");
        switch.set_fault(1, Fault::Cut);
        send(&mut a, b"to all");
        send(&mut b, b"from b");
        // The others still have each other, and nothing of b.
        assert_eq!(receive(&mut c), b"to all");
        send(&mut c, b"from c");
        assert_eq!(receive(&mut a), b"from c");
        std::thread::sleep(Duration::from_millis(100));
        // What was lost stays lost.
        switch.set_fault(1, Fault::None);
        send(&mut a, b"again");
        assert_eq!(receive(&mut b), b"again");
        send(&mut b, b"here");
        assert_eq!(receive(&mut a), b"here");
        drop(switch);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_slow_vm_gets_and_sends_late_and_in_order() {
        let (switch, [mut a, mut b, mut c], dir) = linked("late");
        let delay = Duration::from_millis(300);
        let slow = Fault::Slow {
            delay,
            loss_percent: 0,
        };
        switch.set_fault(1, slow);
        let sent = Instant::now();
        for frame in [&b"1"[..], b"2", b"3"] {
            send(&mut a, frame);
        }
        // Not for the others.
        assert_eq!(receive(&mut c), b"1");
        assert!(sent.elapsed() < delay, "{:?}", sent.elapsed());
        assert_eq!(receive(&mut b), b"1");
        assert!(sent.elapsed() >= delay, "{:?}", sent.elapsed());
        assert_eq!(receive(&mut b), b"2");
        assert_eq!(receive(&mut b), b"3");
        // And back.
        let sent = Instant::now();
        send(&mut b, b"4");
        assert_eq!(receive(&mut a), b"4");
        assert!(sent.elapsed() >= delay, "{:?}", sent.elapsed());
        assert!(sent.elapsed() < delay * 3, "{:?}", sent.elapsed());
        drop(switch);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_cut_loses_what_was_still_on_its_way() {
        let (switch, [mut a, mut b, mut c], dir) = linked("way");
        let slow = Fault::Slow {
            delay: Duration::from_millis(300),
            loss_percent: 0,
        };
        switch.set_fault(1, slow);
        send(&mut a, b"to all");
        send(&mut b, b"from b");
        assert_eq!(receive(&mut c), b"to all");
        std::thread::sleep(Duration::from_millis(50));
        switch.set_fault(1, Fault::Cut);
        std::thread::sleep(Duration::from_millis(500));
        switch.set_fault(1, Fault::None);
        send(&mut a, b"end");
        assert_eq!(receive(&mut b), b"end");
        send(&mut b, b"end");
        assert_eq!(receive(&mut a), b"end");
        drop(switch);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Which of 200 numbered frames get through to a VM that loses some.
    fn survivors(tag: &str, loss_percent: u8) -> Vec<Vec<u8>> {
        let (switch, [mut a, mut b, _c], dir) = linked(tag);
        switch.set_fault(
            1,
            Fault::Slow {
                delay: Duration::ZERO,
                loss_percent,
            },
        );
        let mut got = Vec::new();
        for n in 0..200u8 {
            send(&mut a, &[b'n', n]);
        }
        std::thread::sleep(Duration::from_millis(200));
        switch.set_fault(1, Fault::None);
        send(&mut a, b"end");
        loop {
            match receive(&mut b) {
                f if f == b"end" => break,
                f => got.push(f),
            }
        }
        drop(switch);
        let _ = std::fs::remove_dir_all(&dir);
        got
    }

    #[test]
    fn a_bad_connection_loses_the_same_frames_every_time() {
        let first = survivors("lose1", 30);
        assert!((120..=160).contains(&first.len()), "{}", first.len());
        assert_eq!(first, survivors("lose2", 30));
    }
}
