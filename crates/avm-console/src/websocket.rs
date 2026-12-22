// SPDX-License-Identifier: Apache-2.0

//! The small part of RFC 6455 the console bridge needs: the opening
//! handshake key and binary framing. No extensions, no compression.
//! Frames from a client must be masked; frames from the server are not.

use std::io::{self, Read, Write};

use sha1::{Digest, Sha1};

/// Appended to the client key before hashing (RFC 6455 §1.3).
const ACCEPT_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// Largest frame payload accepted. VNC client messages are tiny; the limit
/// only bounds memory.
pub const MAX_PAYLOAD: u64 = 16 << 20;

pub const OP_CONTINUATION: u8 = 0x0;
pub const OP_TEXT: u8 = 0x1;
pub const OP_BINARY: u8 = 0x2;
pub const OP_CLOSE: u8 = 0x8;
pub const OP_PING: u8 = 0x9;
pub const OP_PONG: u8 = 0xA;

/// The `Sec-WebSocket-Accept` value for a client's `Sec-WebSocket-Key`.
pub fn accept_key(key: &str) -> String {
    let mut sha = Sha1::new();
    sha.update(key.trim().as_bytes());
    sha.update(ACCEPT_GUID.as_bytes());
    base64(&sha.finalize())
}

/// Standard base64 with padding.
pub fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// One received frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub fin: bool,
    pub opcode: u8,
    pub payload: Vec<u8>,
}

/// Reads one frame. `require_mask`: the reader is a server, so the frame
/// must be masked (RFC 6455 §5.1); a client reads unmasked frames.
/// `Ok(None)` at a clean end of stream before a frame starts.
pub fn read_frame(r: &mut impl Read, require_mask: bool) -> io::Result<Option<Frame>> {
    let mut head = [0u8; 2];
    match r.read(&mut head[..1])? {
        0 => return Ok(None),
        _ => r.read_exact(&mut head[1..])?,
    }
    let fin = head[0] & 0x80 != 0;
    if head[0] & 0x70 != 0 {
        return Err(protocol("reserved bits set (no extension was negotiated)"));
    }
    let opcode = head[0] & 0x0F;
    let masked = head[1] & 0x80 != 0;
    if masked != require_mask {
        return Err(protocol(if require_mask {
            "client frame is not masked"
        } else {
            "server frame is masked"
        }));
    }
    let len = match head[1] & 0x7F {
        126 => {
            let mut b = [0u8; 2];
            r.read_exact(&mut b)?;
            u64::from(u16::from_be_bytes(b))
        }
        127 => {
            let mut b = [0u8; 8];
            r.read_exact(&mut b)?;
            u64::from_be_bytes(b)
        }
        n => u64::from(n),
    };
    if len > MAX_PAYLOAD {
        return Err(protocol("frame too large"));
    }
    if opcode >= OP_CLOSE && (len > 125 || !fin) {
        return Err(protocol("invalid control frame"));
    }
    let mut mask = [0u8; 4];
    if masked {
        r.read_exact(&mut mask)?;
    }
    // MAX_PAYLOAD fits in usize on every supported target.
    let mut payload = vec![0u8; len as usize];
    r.read_exact(&mut payload)?;
    if masked {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= mask[i % 4];
        }
    }
    Ok(Some(Frame {
        fin,
        opcode,
        payload,
    }))
}

/// Writes one final frame. With `mask` (a client), the payload is masked.
pub fn write_frame(
    w: &mut impl Write,
    opcode: u8,
    payload: &[u8],
    mask: Option<[u8; 4]>,
) -> io::Result<()> {
    let mut out = Vec::with_capacity(payload.len() + 14);
    out.push(0x80 | (opcode & 0x0F));
    let mask_bit = if mask.is_some() { 0x80 } else { 0 };
    match payload.len() {
        n if n < 126 => out.push(mask_bit | n as u8),
        n if n <= usize::from(u16::MAX) => {
            out.push(mask_bit | 126);
            out.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            out.push(mask_bit | 127);
            out.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    match mask {
        Some(m) => {
            out.extend_from_slice(&m);
            out.extend(payload.iter().enumerate().map(|(i, b)| b ^ m[i % 4]));
        }
        None => out.extend_from_slice(payload),
    }
    w.write_all(&out)?;
    w.flush()
}

fn protocol(what: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("WebSocket protocol error: {what}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc_6455_handshake_example() {
        // RFC 6455 §1.3.
        assert_eq!(
            accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn base64_matches_rfc_4648_vectors() {
        for (input, out) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(input.as_bytes()), out, "{input:?}");
        }
    }

    #[test]
    fn frames_round_trip_with_all_length_forms() {
        for len in [0usize, 5, 125, 126, 65535, 65536, 200_000] {
            let payload: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            // Client to server: masked.
            let mut wire = Vec::new();
            write_frame(&mut wire, OP_BINARY, &payload, Some([1, 2, 3, 4])).unwrap();
            let f = read_frame(&mut wire.as_slice(), true).unwrap().unwrap();
            assert_eq!((f.fin, f.opcode, f.payload.len()), (true, OP_BINARY, len));
            assert_eq!(f.payload, payload);
            // Server to client: unmasked.
            let mut wire = Vec::new();
            write_frame(&mut wire, OP_BINARY, &payload, None).unwrap();
            let f = read_frame(&mut wire.as_slice(), false).unwrap().unwrap();
            assert_eq!(f.payload, payload);
        }
    }

    #[test]
    fn rejects_bad_frames() {
        // A server must refuse an unmasked client frame, and vice versa.
        let mut wire = Vec::new();
        write_frame(&mut wire, OP_BINARY, b"x", None).unwrap();
        assert!(read_frame(&mut wire.as_slice(), true).is_err());
        let mut wire = Vec::new();
        write_frame(&mut wire, OP_BINARY, b"x", Some([9; 4])).unwrap();
        assert!(read_frame(&mut wire.as_slice(), false).is_err());
        // Oversized length.
        let mut wire = vec![0x82, 0xFF];
        wire.extend_from_slice(&(MAX_PAYLOAD + 1).to_be_bytes());
        assert!(read_frame(&mut wire.as_slice(), true).is_err());
        // Reserved bits.
        assert!(read_frame(&mut [0xC2u8, 0x80, 0, 0, 0, 0].as_slice(), true).is_err());
        // A control frame with a long payload.
        let mut wire = Vec::new();
        write_frame(&mut wire, OP_PING, &[0; 126], Some([0; 4])).unwrap();
        assert!(read_frame(&mut wire.as_slice(), true).is_err());
        // Clean end of stream.
        assert_eq!(read_frame(&mut [].as_slice(), true).unwrap(), None);
    }
}
