// SPDX-License-Identifier: Apache-2.0

//! Typing text through QEMU key presses: one chord (QEMU `QKeyCode` names
//! joined with `-`, as `Qmp::send_key` takes them) per character, on a US
//! keyboard layout, as boot loaders read it.

/// The chords that type `text`, or the first character that cannot be
/// typed.
pub fn keys_for(text: &str) -> Result<Vec<String>, char> {
    text.chars()
        .map(|c| {
            Ok(match c {
                'a'..='z' | '0'..='9' => c.to_string(),
                'A'..='Z' => format!("shift-{}", c.to_ascii_lowercase()),
                ' ' => "spc".into(),
                '.' => "dot".into(),
                ',' => "comma".into(),
                '-' => "minus".into(),
                '=' => "equal".into(),
                '/' => "slash".into(),
                ':' => "shift-semicolon".into(),
                '@' => "shift-2".into(),
                '_' => "shift-minus".into(),
                _ => return Err(c),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_becomes_chords() {
        let keys = keys_for(" systemd.wants=serial-getty@ttyS1.service").unwrap();
        assert_eq!(keys[..4], ["spc", "s", "y", "s"]);
        for k in ["dot", "equal", "minus", "shift-2", "shift-s", "1"] {
            assert!(keys.iter().any(|x| x == k), "{k} in {keys:?}");
        }
        assert_eq!(
            keys.len(),
            " systemd.wants=serial-getty@ttyS1.service".len()
        );
        assert_eq!(
            keys_for("A_:/,").unwrap(),
            [
                "shift-a",
                "shift-minus",
                "shift-semicolon",
                "slash",
                "comma"
            ]
        );
        assert_eq!(keys_for("é"), Err('é'));
    }
}
