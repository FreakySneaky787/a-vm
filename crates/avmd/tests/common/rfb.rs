// SPDX-License-Identifier: Apache-2.0

//! A minimal RFB 3.8 client (RFC 6143) for tests that look at a guest's
//! screen, on QEMU's VNC socket or through the console bridge.

use std::io::{Read, Write};
use std::path::PathBuf;

/// The few RFB 3.8 messages the test needs (RFC 6143), raw encoding only.
pub struct Rfb<S: Read + Write> {
    s: S,
    pub width: u16,
    pub height: u16,
    pub bytes_per_pixel: usize,
    /// Shifts of red, green and blue in a little-endian pixel.
    pub shifts: [u8; 3],
}

pub type Rect = (u16, u16, u16, u16, Vec<u8>);

impl<S: Read + Write> Rfb<S> {
    fn u8(&mut self) -> u8 {
        let mut b = [0u8; 1];
        self.s.read_exact(&mut b).unwrap();
        b[0]
    }

    fn u16(&mut self) -> u16 {
        let mut b = [0u8; 2];
        self.s.read_exact(&mut b).unwrap();
        u16::from_be_bytes(b)
    }

    fn u32(&mut self) -> u32 {
        let mut b = [0u8; 4];
        self.s.read_exact(&mut b).unwrap();
        u32::from_be_bytes(b)
    }

    fn skip(&mut self, n: usize) {
        let mut b = vec![0u8; n];
        self.s.read_exact(&mut b).unwrap();
    }

    pub fn connect(mut s: S) -> Rfb<S> {
        let mut version = [0u8; 12];
        s.read_exact(&mut version).unwrap();
        assert_eq!(&version, b"RFB 003.008\n");
        s.write_all(b"RFB 003.008\n").unwrap();
        let mut rfb = Rfb {
            s,
            width: 0,
            height: 0,
            bytes_per_pixel: 0,
            shifts: [0; 3],
        };
        let n = rfb.u8();
        let mut types = vec![0u8; usize::from(n)];
        rfb.s.read_exact(&mut types).unwrap();
        assert!(
            types.contains(&1),
            "QEMU offers security type None: {types:?}"
        );
        rfb.s.write_all(&[1]).unwrap();
        assert_eq!(rfb.u32(), 0, "security result");
        rfb.s.write_all(&[1]).unwrap(); // ClientInit, shared
        rfb.width = rfb.u16();
        rfb.height = rfb.u16();
        let mut format = [0u8; 16];
        rfb.s.read_exact(&mut format).unwrap();
        rfb.bytes_per_pixel = usize::from(format[0] / 8);
        assert_eq!(
            (format[0], format[2], format[3]),
            (32, 0, 1),
            "32-bit little-endian true colour"
        );
        rfb.shifts = [format[10], format[11], format[12]];
        let name_len = rfb.u32() as usize;
        rfb.skip(name_len);
        // SetEncodings: raw only.
        rfb.s.write_all(&[2, 0, 0, 1, 0, 0, 0, 0]).unwrap();
        rfb
    }

    pub fn request(&mut self, incremental: bool, x: u16, y: u16, w: u16, h: u16) {
        let mut m = vec![3, u8::from(incremental)];
        for v in [x, y, w, h] {
            m.extend_from_slice(&v.to_be_bytes());
        }
        self.s.write_all(&m).unwrap();
    }

    pub fn key(&mut self, keysym: u32) {
        for down in [1u8, 0] {
            let mut m = vec![4, down, 0, 0];
            m.extend_from_slice(&keysym.to_be_bytes());
            self.s.write_all(&m).unwrap();
        }
    }

    /// The next framebuffer update; bells and cut text are skipped.
    pub fn update(&mut self) -> Vec<Rect> {
        loop {
            match self.u8() {
                0 => {
                    self.skip(1);
                    let n = self.u16();
                    let mut rects = Vec::new();
                    for _ in 0..n {
                        let (x, y, w, h) = (self.u16(), self.u16(), self.u16(), self.u16());
                        assert_eq!(self.u32(), 0, "raw encoding");
                        let len = usize::from(w) * usize::from(h) * self.bytes_per_pixel;
                        let mut data = vec![0u8; len];
                        self.s.read_exact(&mut data).unwrap();
                        rects.push((x, y, w, h, data));
                    }
                    return rects;
                }
                2 => {}
                3 => {
                    self.skip(3);
                    let len = self.u32() as usize;
                    self.skip(len);
                }
                other => panic!("unexpected RFB server message {other}"),
            }
        }
    }

    pub fn full_frame(&mut self) -> Vec<u8> {
        let (w, h) = (self.width, self.height);
        self.request(false, 0, 0, w, h);
        let mut frame = vec![0u8; usize::from(w) * usize::from(h) * self.bytes_per_pixel];
        for (x, y, rw, rh, data) in self.update() {
            let row = usize::from(rw) * self.bytes_per_pixel;
            for r in 0..usize::from(rh) {
                let at =
                    ((usize::from(y) + r) * usize::from(w) + usize::from(x)) * self.bytes_per_pixel;
                frame[at..at + row].copy_from_slice(&data[r * row..(r + 1) * row]);
            }
        }
        frame
    }
}

/// Writes `frame` as a PPM image if `AVM_TEST_SCREEN_DIR` is set.
pub fn dump<S: Read + Write>(rfb: &Rfb<S>, frame: &[u8], name: &str) {
    let Some(dir) = std::env::var_os("AVM_TEST_SCREEN_DIR") else {
        return;
    };
    let mut out = format!("P6\n{} {}\n255\n", rfb.width, rfb.height).into_bytes();
    for px in frame.chunks(4) {
        let v = u32::from_le_bytes([px[0], px[1], px[2], px[3]]);
        for shift in rfb.shifts {
            out.push((v >> shift) as u8);
        }
    }
    std::fs::write(PathBuf::from(dir).join(format!("{name}.ppm")), out).unwrap();
}

/// Pixels of `frame` that are not black: what a screen shows at all.
pub fn lit_pixels(frame: &[u8], bytes_per_pixel: usize) -> usize {
    frame
        .chunks(bytes_per_pixel)
        .filter(|px| px.iter().take(3).any(|&c| c > 0x20))
        .count()
}
