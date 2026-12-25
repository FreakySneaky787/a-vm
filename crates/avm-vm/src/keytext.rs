// SPDX-License-Identifier: Apache-2.0

//! Typing text through QEMU key presses: one chord (QEMU `QKeyCode` names
//! joined with `-`, as `Qmp::send_key` takes them) per character, on a US
//! keyboard layout, as boot loaders read it. Every printable ASCII
//! character has a key there, and so have tab and line break.

/// The keys with a sign: what they type alone, what with Shift, and their
/// name. The digits are here for what they type with Shift.
const SIGNS: [(char, char, &str); 21] = [
    ('1', '!', "1"),
    ('2', '@', "2"),
    ('3', '#', "3"),
    ('4', '$', "4"),
    ('5', '%', "5"),
    ('6', '^', "6"),
    ('7', '&', "7"),
    ('8', '*', "8"),
    ('9', '(', "9"),
    ('0', ')', "0"),
    ('-', '_', "minus"),
    ('=', '+', "equal"),
    ('[', '{', "bracket_left"),
    (']', '}', "bracket_right"),
    ('\\', '|', "backslash"),
    (';', ':', "semicolon"),
    ('\'', '"', "apostrophe"),
    (',', '<', "comma"),
    ('.', '>', "dot"),
    ('/', '?', "slash"),
    ('`', '~', "grave_accent"),
];

/// The chords that type `text`, or the first character that cannot be
/// typed.
pub fn keys_for(text: &str) -> Result<Vec<String>, char> {
    text.chars()
        .map(|c| {
            Ok(match c {
                'a'..='z' => c.to_string(),
                'A'..='Z' => format!("shift-{}", c.to_ascii_lowercase()),
                ' ' => "spc".into(),
                '\n' => "ret".into(),
                '\t' => "tab".into(),
                _ => match SIGNS
                    .iter()
                    .find(|(plain, shifted, _)| [*plain, *shifted].contains(&c))
                {
                    Some((plain, _, key)) if *plain == c => (*key).to_owned(),
                    Some((_, _, key)) => format!("shift-{key}"),
                    None => return Err(c),
                },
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

    #[test]
    fn everything_a_us_keyboard_has_can_be_typed() {
        let all: String = (' '..='~').chain(['\t', '\n']).collect();
        let keys = keys_for(&all).unwrap();
        let unique: std::collections::HashSet<_> = keys.iter().collect();
        assert_eq!(unique.len(), 97, "two characters share a key: {keys:?}");
        for (text, key) in [
            ("\n", "ret"),
            ("\t", "tab"),
            ("\"", "shift-apostrophe"),
            ("\\", "backslash"),
            ("|", "shift-backslash"),
            ("?", "shift-slash"),
            ("^", "shift-6"),
            ("`", "grave_accent"),
            ("}", "shift-bracket_right"),
        ] {
            assert_eq!(keys_for(text).unwrap(), [key]);
        }
    }
}
