// SPDX-License-Identifier: Apache-2.0

//! The minimal HTTP/1.1 the console bridge needs: GET only, no request
//! bodies. A connection serves one request after the other, because the
//! viewer page consists of more than fifty files.

use std::io::{self, Read, Write};

/// Largest request head accepted.
pub const MAX_HEAD: usize = 16 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub method: String,
    /// The request target as sent, e.g. `/<token>/novnc/core/rfb.js`.
    pub target: String,
    /// Header names in lowercase, in the order received.
    pub headers: Vec<(String, String)>,
}

impl Request {
    /// The first header with this (lowercase) name.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    /// Whether a comma-separated header contains `token` (case-insensitive).
    pub fn header_has(&self, name: &str, token: &str) -> bool {
        self.header(name)
            .is_some_and(|v| v.split(',').any(|t| t.trim().eq_ignore_ascii_case(token)))
    }

    /// Whether another request may follow on the same connection. Not after
    /// a request with a body: nobody reads it, so its bytes would be taken
    /// for the next request.
    pub fn may_be_followed(&self) -> bool {
        !self.header_has("connection", "close")
            && self.header("content-length").is_none()
            && self.header("transfer-encoding").is_none()
    }
}

/// Reads a request head and nothing past it. `None`: the client closed the
/// connection or stayed quiet for the socket's read timeout before it sent
/// a first byte, which is how a kept connection ends.
pub fn read_request(r: &mut impl Read) -> io::Result<Option<Request>> {
    let mut head = Vec::with_capacity(1024);
    let mut byte = [0u8; 1];
    // Byte by byte: the head is small, and nothing past it may be consumed.
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() >= MAX_HEAD {
            return Err(bad("request head too large"));
        }
        match r.read(&mut byte) {
            Ok(0) if head.is_empty() => return Ok(None),
            Ok(0) => return Err(bad("connection closed in the request head")),
            Ok(_) => head.push(byte[0]),
            Err(e)
                if head.is_empty()
                    && matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
            {
                return Ok(None);
            }
            Err(e) => return Err(e),
        }
    }
    let text = std::str::from_utf8(&head).map_err(|_| bad("request head is not UTF-8"))?;
    let mut lines = text.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(bad("malformed request line"));
    };
    if version != "HTTP/1.1" {
        return Err(bad("only HTTP/1.1 is supported"));
    }
    let mut headers = Vec::new();
    for line in lines.filter(|l| !l.is_empty()) {
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| bad("malformed header line"))?;
        headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
    }
    Ok(Some(Request {
        method: method.to_owned(),
        target: target.to_owned(),
        headers,
    }))
}

/// Headers sent with every response.
const COMMON_HEADERS: &str = "Cache-Control: no-store\r\n\
     Referrer-Policy: no-referrer\r\n\
     X-Content-Type-Options: nosniff\r\n";

/// Writes a complete response. `keep`: the connection stays open for the
/// next request; otherwise the caller closes it.
pub fn respond(
    w: &mut impl Write,
    keep: bool,
    status: u16,
    reason: &str,
    extra_headers: &[(&str, &str)],
    body: &[u8],
) -> io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\n{COMMON_HEADERS}Connection: {}\r\nContent-Length: {}\r\n",
        if keep { "keep-alive" } else { "close" },
        body.len()
    );
    for (name, value) in extra_headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    // In one piece: on a kept connection, a second small write would wait
    // for the client's delayed acknowledgement of the first.
    let mut whole = head.into_bytes();
    whole.extend_from_slice(body);
    w.write_all(&whole)?;
    w.flush()
}

/// A plain-text error response; the connection ends with it.
pub fn respond_error(w: &mut impl Write, status: u16, reason: &str) -> io::Result<()> {
    respond(
        w,
        false,
        status,
        reason,
        &[("Content-Type", "text/plain; charset=utf-8")],
        format!("{status} {reason}\n").as_bytes(),
    )
}

fn bad(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_websocket_upgrade() {
        let raw = b"GET /abc/websockify HTTP/1.1\r\nHost: 127.0.0.1:5\r\n\
                    Upgrade: websocket\r\nConnection: keep-alive, Upgrade\r\n\
                    Sec-WebSocket-Key: k\r\n\r\n";
        let r = read_request(&mut raw.as_slice()).unwrap().unwrap();
        assert_eq!(
            (r.method.as_str(), r.target.as_str()),
            ("GET", "/abc/websockify")
        );
        assert_eq!(r.header("host"), Some("127.0.0.1:5"));
        assert!(r.header_has("connection", "upgrade"));
        assert!(!r.header_has("connection", "close"));
    }

    #[test]
    fn a_request_with_a_body_or_close_is_the_last_one() {
        let last = |header: &str| {
            let raw = format!("GET / HTTP/1.1\r\nHost: h\r\n{header}\r\n");
            let r = read_request(&mut raw.as_bytes()).unwrap().unwrap();
            !r.may_be_followed()
        };
        assert!(!last(""));
        assert!(!last("Connection: keep-alive\r\n"));
        assert!(last("Connection: close\r\n"));
        assert!(last("Content-Length: 5\r\n"));
        assert!(last("Transfer-Encoding: chunked\r\n"));
    }

    #[test]
    fn rejects_malformed_requests() {
        for raw in [
            &b"GET / HTTP/1.0\r\n\r\n"[..],
            b"GET /\r\n\r\n",
            b"GET / HTTP/1.1\r\nno colon\r\n\r\n",
            b"GET / HTTP/1.1\r\n",
        ] {
            assert!(read_request(&mut &raw[..]).is_err(), "{raw:?}");
        }
        // Closed, or quiet for too long, between two requests: no error.
        assert_eq!(read_request(&mut &b""[..]).unwrap(), None);
        let huge = vec![b'a'; MAX_HEAD + 10];
        assert!(read_request(&mut huge.as_slice()).is_err());
    }
}
