// SPDX-License-Identifier: Apache-2.0

//! The minimal HTTP/1.1 the console bridge needs: one request per
//! connection, GET only, no request bodies, `Connection: close`.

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
}

/// Reads a request head. Bytes after the head (none are expected: clients
/// wait for the response) are an error.
pub fn read_request(r: &mut impl Read) -> io::Result<Request> {
    let mut head = Vec::with_capacity(1024);
    let mut byte = [0u8; 1];
    // Byte by byte: the head is small, and nothing past it may be consumed.
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() >= MAX_HEAD {
            return Err(bad("request head too large"));
        }
        match r.read(&mut byte)? {
            0 => return Err(bad("connection closed in the request head")),
            _ => head.push(byte[0]),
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
    Ok(Request {
        method: method.to_owned(),
        target: target.to_owned(),
        headers,
    })
}

/// Headers sent with every response.
const COMMON_HEADERS: &str = "Cache-Control: no-store\r\n\
     Referrer-Policy: no-referrer\r\n\
     X-Content-Type-Options: nosniff\r\n";

/// Writes a complete response and asks the client to close the connection.
pub fn respond(
    w: &mut impl Write,
    status: u16,
    reason: &str,
    extra_headers: &[(&str, &str)],
    body: &[u8],
) -> io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\n{COMMON_HEADERS}Connection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (name, value) in extra_headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    w.write_all(head.as_bytes())?;
    w.write_all(body)?;
    w.flush()
}

/// A plain-text error response.
pub fn respond_error(w: &mut impl Write, status: u16, reason: &str) -> io::Result<()> {
    respond(
        w,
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
        let r = read_request(&mut raw.as_slice()).unwrap();
        assert_eq!(
            (r.method.as_str(), r.target.as_str()),
            ("GET", "/abc/websockify")
        );
        assert_eq!(r.header("host"), Some("127.0.0.1:5"));
        assert!(r.header_has("connection", "upgrade"));
        assert!(!r.header_has("connection", "close"));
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
        let huge = vec![b'a'; MAX_HEAD + 10];
        assert!(read_request(&mut huge.as_slice()).is_err());
    }
}
