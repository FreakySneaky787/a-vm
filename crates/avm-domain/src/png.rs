// SPDX-License-Identifier: Apache-2.0

//! What A-VM has to know about a PNG file, without decoding it.

/// Width and height, from the header.
pub fn png_size(png: &[u8]) -> Option<(u32, u32)> {
    if !png.starts_with(b"\x89PNG\r\n\x1a\n") || png.get(12..16)? != b"IHDR" {
        return None;
    }
    let number = |at: usize| Some(u32::from_be_bytes(png.get(at..at + 4)?.try_into().ok()?));
    Some((number(16)?, number(20)?)).filter(|(w, h)| *w > 0 && *h > 0)
}

/// Whether the file has its beginning and its end. QEMU writes a picture of
/// the screen where it stays, so one can be cut off.
pub fn is_whole_png(png: &[u8]) -> bool {
    png_size(png).is_some() && png.ends_with(b"IEND\xaeB`\x82")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_has_a_size_and_an_end() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend([0, 0, 5, 0, 0, 0, 3, 32]);
        assert_eq!(png_size(&png), Some((1280, 800)));
        assert!(!is_whole_png(&png));
        png.extend(b"IEND\xaeB`\x82");
        assert!(is_whole_png(&png));
        assert_eq!(png_size(b"GIF89a"), None);
        png[19] = 0;
        png[18] = 0;
        assert_eq!(png_size(&png), None, "no width");
    }
}
