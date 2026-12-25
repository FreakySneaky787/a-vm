// SPDX-License-Identifier: Apache-2.0

use serde_json::{Value, json};

use super::*;

fn one(v: Value) -> Result<ScreenAction, String> {
    match parse_actions(&[v]) {
        Ok(mut a) => Ok(a.remove(0)),
        Err(e) => {
            assert_eq!(e.len(), 1, "{e:?}");
            assert_eq!(e[0].0, 0);
            Err(e[0].1.clone())
        }
    }
}

fn at(x: u32, y: u32) -> Point {
    Point { x, y }
}

#[test]
fn every_form_of_an_action_is_read() {
    let yaml = "\
- click: [512, 300]
- click: {at: [512, 300], button: right, count: 2, hold: [ctrl]}
- move: [1, 2]
- drag: {from: [400, 78], to: [600, 200]}
- scroll: {at: [512, 300], down: 3}
- type: \"Hello\"
- keys: [ctrl-s, ret]
- wait: 500
- click: {picture: a/b.png, button: right}
";
    let values = actions_from_yaml(yaml).unwrap();
    let actions = parse_actions(&values).unwrap();
    let click = |button, count, hold: &[&str]| ScreenAction::Click {
        on: ClickOn::At(at(512, 300)),
        button,
        count,
        hold: hold.iter().map(|h| (*h).to_owned()).collect(),
    };
    assert_eq!(
        actions,
        [
            click(MouseButton::Left, 1, &[]),
            click(MouseButton::Right, 2, &["ctrl"]),
            ScreenAction::Move(at(1, 2)),
            ScreenAction::Drag {
                from: at(400, 78),
                to: at(600, 200)
            },
            ScreenAction::Scroll {
                at: at(512, 300),
                direction: ScrollDirection::Down,
                notches: 3
            },
            ScreenAction::Type(TypedText::new("Hello")),
            ScreenAction::Keys(vec!["ctrl-s".into(), "ret".into()]),
            ScreenAction::Wait(500),
            ScreenAction::Click {
                on: ClickOn::Picture("a/b.png".into()),
                button: MouseButton::Right,
                count: 1,
                hold: Vec::new()
            },
        ]
    );
    assert_eq!(actions[3].points(), [at(400, 78), at(600, 200)]);
    assert_eq!(actions[5].points(), []);
    assert_eq!(actions[8].points(), []);
    assert_eq!(actions[8].picture(), Some("a/b.png"));
    assert_eq!(actions[0].picture(), None);
    // JSON is YAML, too.
    assert_eq!(
        actions_from_yaml(r#"[{"wait": 5}]"#).unwrap(),
        [json!({"wait": 5})]
    );
    assert!(actions_from_yaml("click: [1, 2]").is_err(), "not a list");
}

#[test]
fn what_nobody_meant_is_refused_with_a_reason() {
    for (value, part) in [
        (json!({"click": [1]}), "[x, y]"),
        (json!({"click": [-1, 2]}), "[x, y]"),
        (json!({"click": [1.5, 2]}), "[x, y]"),
        (json!({"click": {}}), "`at`"),
        (json!({"click": {}}), "`picture`"),
        (
            json!({"click": {"at": [1, 2], "picture": "a.png"}}),
            "either",
        ),
        (json!({"click": {"picture": ""}}), "PNG"),
        (
            json!({"click": {"at": [1, 2], "buton": "left"}}),
            "\"buton\"",
        ),
        (
            json!({"click": {"at": [1, 2], "button": "up"}}),
            "left, right or middle",
        ),
        (json!({"click": {"at": [1, 2], "count": 4}}), "1 to 3"),
        (json!({"click": {"at": [1, 2], "count": 0}}), "1 to 3"),
        (
            json!({"click": {"at": [1, 2], "hold": ["strg"]}}),
            "\"strg\"",
        ),
        (json!({"drag": {"from": [1, 2]}}), "`to`"),
        (json!({"scroll": {"at": [1, 2]}}), "either up or down"),
        (
            json!({"scroll": {"at": [1, 2], "up": 1, "down": 1}}),
            "either up or down",
        ),
        // QEMU's mouse has no such wheel, and QEMU does not say so.
        (
            json!({"scroll": {"at": [1, 2], "right": 3}}),
            "either up or down",
        ),
        (json!({"scroll": {"at": [1, 2], "down": 0}}), "1 to 50"),
        (json!({"scroll": {"at": [1, 2], "down": 51}}), "1 to 50"),
        (json!({"type": ""}), "empty"),
        (json!({"type": 5}), "text"),
        (json!({"keys": []}), "at least one"),
        (json!({"keys": "ret"}), "list"),
        (json!({"wait": 0}), "1 to 60000"),
        (json!({"wait": 60001}), "1 to 60000"),
        (json!({"click": [1, 2], "wait": 5}), "one action"),
        (json!({}), "one action"),
        (json!({"tap": [1, 2]}), "\"tap\""),
        (json!("click"), "one action"),
    ] {
        let e = one(value.clone()).unwrap_err();
        assert!(e.contains(part), "{value}: {e}");
    }
    // The place of the entry is known.
    let e =
        parse_actions(&[json!({"wait": 1}), json!({"wait": 0}), json!({"tap": 1})]).unwrap_err();
    assert_eq!(e.iter().map(|(i, _)| *i).collect::<Vec<_>>(), [1, 2]);
}

#[test]
fn a_wrong_key_name_is_answered_with_the_right_one() {
    for (wrong, right) in [
        ("Enter", "\"ret\""),
        ("return", "\"ret\""),
        ("ctrl+s", "\"ctrl-s\""),
        ("CTRL+Shift+Escape", "\"ctrl-shift-esc\""),
        ("win", "\"meta_l\""),
        ("super-r", "\"meta_l-r\""),
        ("space", "\"spc\""),
        ("escape", "\"esc\""),
        ("PageDown", "\"pgdn\""),
        ("A", "\"a\""),
    ] {
        let e = one(json!({"keys": [wrong]})).unwrap_err();
        assert!(e.contains(right), "{wrong}: {e}");
    }
    for ok in ["ret", "ctrl-alt-delete", "f12", "kp_enter", "a", "meta_l"] {
        one(json!({"keys": [ok]})).unwrap();
    }
    for bad in ["", "-", "ctrl-", "nokey", "unmapped"] {
        one(json!({"keys": [bad]})).unwrap_err();
    }
}

#[test]
fn a_character_no_key_types_is_named_by_its_place() {
    one(json!({"type": "tab\tline\nend ~"})).unwrap();
    let e = one(json!({"type": "geheim-ü"})).unwrap_err();
    assert!(e.contains("character 8"), "{e}");
    assert!(!e.contains("geheim") && !e.contains('ü'), "{e}");
}

#[test]
fn a_call_has_its_limits() {
    let many = vec![json!({"move": [1, 1]}); MAX_ACTIONS];
    parse_actions(&many).unwrap();
    let more = vec![json!({"move": [1, 1]}); MAX_ACTIONS + 1];
    assert!(parse_actions(&more).unwrap_err()[0].1.contains("64"));
    assert!(
        parse_actions(&[]).unwrap_err()[0]
            .1
            .contains("at least one")
    );
    let half = json!({"type": "x".repeat(MAX_TYPED_CHARS / 2)});
    parse_actions(&[half.clone(), half.clone()]).unwrap();
    let e = parse_actions(&[half.clone(), half, json!({"type": "x"})]).unwrap_err();
    assert_eq!(e[0].0, 2);
    assert!(e[0].1.contains("1000"), "{e:?}");
    let wait = json!({"wait": MAX_WAIT_MS / 2});
    parse_actions(&[wait.clone(), wait.clone()]).unwrap();
    let e = parse_actions(&[wait.clone(), wait, json!({"wait": 1})]).unwrap_err();
    assert!(e[0].1.contains("60"), "{e:?}");
}

#[test]
fn what_was_typed_shows_nowhere() {
    let actions = parse_actions(&[
        json!({"click": [1, 2]}),
        json!({"click": [3, 4]}),
        json!({"type": "hunter2"}),
        json!({"type": "again"}),
        json!({"keys": ["s", "e"]}),
        json!({"wait": 5}),
    ])
    .unwrap();
    let debug = format!("{actions:?}");
    assert!(!debug.contains("hunter2"), "{debug}");
    assert!(!debug.contains("\"s\""), "{debug}");
    assert_eq!(
        summary(&actions),
        "2 clicks, 12 typed characters, 2 key presses, 1 wait"
    );
    let one = parse_actions(&[json!({"type": "x"}), json!({"move": [1, 1]})]).unwrap();
    assert_eq!(summary(&one), "1 typed character, 1 move");
}
