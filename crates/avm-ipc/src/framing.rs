// SPDX-License-Identifier: Apache-2.0

//! Line framing: one JSON message per `\n`-terminated line.

use std::io::{self, BufRead, Read, Write};

use serde::Serialize;

use crate::protocol::{MAX_MESSAGE_BYTES, MAX_SERVER_MESSAGE_BYTES};

/// Reads one line of at most `max` bytes (without the newline). Returns
/// `Ok(None)` at a clean end of stream. A longer line, a line cut off by the
/// end of the stream, or invalid UTF-8 is an `InvalidData` error; the
/// connection cannot be resynchronised after that.
pub fn read_line<R: BufRead>(reader: &mut R, max: usize) -> io::Result<Option<String>> {
    let mut buf = Vec::new();
    let limit = u64::try_from(max).unwrap_or(u64::MAX).saturating_add(1);
    (&mut *reader).take(limit).read_until(b'\n', &mut buf)?;
    if buf.is_empty() {
        return Ok(None);
    }
    if buf.last() != Some(&b'\n') {
        let why = if buf.len() > max {
            format!("message exceeds {max} bytes")
        } else {
            "connection closed in the middle of a message".to_owned()
        };
        return Err(io::Error::new(io::ErrorKind::InvalidData, why));
    }
    buf.pop();
    if buf.last() == Some(&b'\r') {
        buf.pop();
    }
    if buf.len() > max {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("message exceeds {max} bytes"),
        ));
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "message is not UTF-8"))
}

/// Reads one message line with the protocol limit.
pub fn read_message<R: BufRead>(reader: &mut R) -> io::Result<Option<String>> {
    read_line(reader, MAX_MESSAGE_BYTES)
}

/// Reads one message line from `avmd` (client side), with the larger limit
/// of messages the server sends.
pub fn read_server_message<R: BufRead>(reader: &mut R) -> io::Result<Option<String>> {
    read_line(reader, MAX_SERVER_MESSAGE_BYTES)
}

/// Serialises `msg` as one line and flushes it.
pub fn write_message<W: Write, T: Serialize>(writer: &mut W, msg: &T) -> io::Result<()> {
    write_line_max(writer, msg, MAX_MESSAGE_BYTES)
}

/// Like [`write_message`], for messages `avmd` sends.
pub fn write_server_message<W: Write, T: Serialize>(writer: &mut W, msg: &T) -> io::Result<()> {
    write_line_max(writer, msg, MAX_SERVER_MESSAGE_BYTES)
}

fn write_line_max<W: Write, T: Serialize>(writer: &mut W, msg: &T, max: usize) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(msg).map_err(io::Error::other)?;
    if bytes.len() > max {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("message exceeds {max} bytes"),
        ));
    }
    bytes.push(b'\n');
    writer.write_all(&bytes)?;
    writer.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn reads_lines_and_eof() {
        let mut r = Cursor::new(b"{\"a\":1}\n{\"b\":2}\r\n".to_vec());
        assert_eq!(read_line(&mut r, 100).unwrap().unwrap(), "{\"a\":1}");
        assert_eq!(read_line(&mut r, 100).unwrap().unwrap(), "{\"b\":2}");
        assert_eq!(read_line(&mut r, 100).unwrap(), None);
    }

    #[test]
    fn rejects_oversized_and_truncated_lines() {
        let mut r = Cursor::new(b"0123456789\n".to_vec());
        assert_eq!(read_line(&mut r, 10).unwrap().unwrap(), "0123456789");
        let mut r = Cursor::new(b"0123456789A\n".to_vec());
        let e = read_line(&mut r, 10).unwrap_err();
        assert!(e.to_string().contains("exceeds"), "{e}");
        let mut r = Cursor::new(b"{\"partial\"".to_vec());
        let e = read_line(&mut r, 100).unwrap_err();
        assert!(e.to_string().contains("middle"), "{e}");
    }

    #[test]
    fn rejects_invalid_utf8() {
        let mut r = Cursor::new(vec![0xff, 0xfe, b'\n']);
        assert_eq!(
            read_line(&mut r, 10).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn writes_one_line() {
        let mut out = Vec::new();
        write_message(&mut out, &serde_json::json!({"x": "a\nb"})).unwrap();
        assert_eq!(out, b"{\"x\":\"a\\nb\"}\n");
    }
}
