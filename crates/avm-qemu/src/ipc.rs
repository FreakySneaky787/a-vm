// SPDX-License-Identifier: Apache-2.0

//! Local IPC transport for QEMU control channels (QMP, QEMU Guest Agent).
//!
//! QEMU serves both channels on UNIX-domain sockets (`-chardev socket,path=…,
//! server=on,wait=off`) inside the per-run directory. Linux uses
//! `std::os::unix::net::UnixStream`. Windows 10 1803+ also supports AF_UNIX
//! stream sockets, but Rust `std` has no Windows type for them, so `socket2`
//! provides the socket there. Named pipes were rejected because QEMU blocks
//! its startup until a client connects to every `-chardev pipe` and does not
//! accept reconnects (ADR-0008). Nothing is ever exposed over TCP.

use std::path::Path;
use std::time::{Duration, Instant};

/// Read timeout applied to every control stream. Readers treat the resulting
/// `WouldBlock`/`TimedOut` as "no data yet" and re-check their own deadline.
pub const POLL_INTERVAL: Duration = Duration::from_millis(200);

/// The local stream type used for QEMU control channels on this platform.
#[cfg(unix)]
pub type LocalStream = std::os::unix::net::UnixStream;
/// The local stream type used for QEMU control channels on this platform.
#[cfg(windows)]
pub type LocalStream = socket2::Socket;

/// Connects once to the UNIX-domain socket at `path` and applies the poll
/// read timeout.
pub fn connect(path: &Path) -> Result<LocalStream, String> {
    let stream =
        connect_raw(path).map_err(|e| format!("cannot connect to {}: {e}", path.display()))?;
    stream
        .set_read_timeout(Some(POLL_INTERVAL))
        .map_err(|e| format!("cannot set read timeout on {}: {e}", path.display()))?;
    Ok(stream)
}

/// Like [`connect`], but retries until QEMU has created the socket or
/// `deadline` passes.
pub fn connect_with_retry(path: &Path, deadline: Instant) -> Result<LocalStream, String> {
    loop {
        match connect(path) {
            Ok(stream) => return Ok(stream),
            Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(e),
        }
    }
}

#[cfg(unix)]
fn connect_raw(path: &Path) -> std::io::Result<LocalStream> {
    LocalStream::connect(path)
}

#[cfg(windows)]
fn connect_raw(path: &Path) -> std::io::Result<LocalStream> {
    use socket2::{Domain, SockAddr, Socket, Type};
    // Fails cleanly if the path exceeds the 108-byte `sun_path` limit.
    let addr = SockAddr::unix(path)?;
    let socket = Socket::new(Domain::UNIX, Type::STREAM, None)?;
    socket.connect(&addr)?;
    Ok(socket)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_socket_reports_path() {
        let path = std::env::temp_dir().join(format!("avm-no-such-{}.sock", std::process::id()));
        let err = connect(&path).unwrap_err();
        assert!(err.contains("avm-no-such-"), "{err}");
    }

    #[test]
    fn retry_gives_up_at_deadline() {
        let path = std::env::temp_dir().join(format!("avm-no-such-r-{}.sock", std::process::id()));
        let started = Instant::now();
        assert!(connect_with_retry(&path, started + Duration::from_millis(200)).is_err());
        assert!(started.elapsed() >= Duration::from_millis(200));
    }

    #[test]
    fn round_trips_over_a_local_listener() {
        use std::io::{BufRead, BufReader, Write};

        let dir = std::env::temp_dir().join(format!("avm-ipc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.sock");
        let _ = std::fs::remove_file(&path);
        let listener = listen(&path);
        let server = std::thread::spawn(move || accept_and_echo(listener));

        let mut client = connect(&path).unwrap();
        client.write_all(b"ping\n").unwrap();
        let mut line = String::new();
        let mut reader = BufReader::new(client.try_clone().unwrap());
        reader.read_line(&mut line).unwrap();
        assert_eq!(line, "ping\n");

        // An idle read reports a timeout instead of blocking forever.
        let mut more = String::new();
        let err = reader.read_line(&mut more).unwrap_err();
        assert!(matches!(
            err.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
        ));
        drop(reader);
        drop(client);
        server.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    fn listen(path: &Path) -> std::os::unix::net::UnixListener {
        std::os::unix::net::UnixListener::bind(path).unwrap()
    }

    #[cfg(unix)]
    fn accept_and_echo(listener: std::os::unix::net::UnixListener) {
        echo(listener.accept().unwrap().0);
    }

    #[cfg(windows)]
    fn listen(path: &Path) -> socket2::Socket {
        use socket2::{Domain, SockAddr, Socket, Type};
        let socket = Socket::new(Domain::UNIX, Type::STREAM, None).unwrap();
        socket.bind(&SockAddr::unix(path).unwrap()).unwrap();
        socket.listen(1).unwrap();
        socket
    }

    #[cfg(windows)]
    fn accept_and_echo(listener: socket2::Socket) {
        echo(listener.accept().unwrap().0);
    }

    fn echo<S: std::io::Read + std::io::Write>(mut stream: S) {
        let mut buf = [0u8; 5];
        stream.read_exact(&mut buf).unwrap();
        stream.write_all(&buf).unwrap();
        // Keep the connection open until the client hangs up.
        let _ = stream.read(&mut buf);
    }
}
