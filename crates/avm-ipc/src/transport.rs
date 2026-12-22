// SPDX-License-Identifier: Apache-2.0

//! AF_UNIX stream sockets on Linux and Windows (ADR-0008, ADR-0014).
//! Nothing is ever exposed over TCP.

use std::io;
use std::path::Path;

/// A connected local stream.
#[cfg(unix)]
pub type Stream = std::os::unix::net::UnixStream;
/// A connected local stream.
#[cfg(windows)]
pub type Stream = socket2::Socket;

/// Connects to the socket at `path`.
pub fn connect(path: &Path) -> io::Result<Stream> {
    #[cfg(unix)]
    {
        Stream::connect(path)
    }
    #[cfg(windows)]
    {
        use socket2::{Domain, SockAddr, Socket, Type};
        let addr = SockAddr::unix(path)?;
        let socket = Socket::new(Domain::UNIX, Type::STREAM, None)?;
        socket.connect(&addr)?;
        Ok(socket)
    }
}

/// A listening socket.
pub struct Listener {
    #[cfg(unix)]
    inner: std::os::unix::net::UnixListener,
    #[cfg(windows)]
    inner: socket2::Socket,
}

impl Listener {
    /// Binds `path`, which must not exist.
    pub fn bind(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        {
            Ok(Listener {
                inner: std::os::unix::net::UnixListener::bind(path)?,
            })
        }
        #[cfg(windows)]
        {
            use socket2::{Domain, SockAddr, Socket, Type};
            let addr = SockAddr::unix(path)?;
            let socket = Socket::new(Domain::UNIX, Type::STREAM, None)?;
            socket.bind(&addr)?;
            socket.listen(16)?;
            Ok(Listener { inner: socket })
        }
    }

    pub fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        self.inner.set_nonblocking(nonblocking)
    }

    /// Accepts one connection. The returned stream is always blocking, also
    /// on Windows, where accepted sockets inherit the listener's mode.
    pub fn accept(&self) -> io::Result<Stream> {
        let stream = self.inner.accept()?.0;
        stream.set_nonblocking(false)?;
        Ok(stream)
    }
}
