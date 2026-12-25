// SPDX-License-Identifier: Apache-2.0

//! Steps that use the screen: `login`, `open`, `input`, and `when_still`.

use super::*;
use crate::check::MAX_PICTURES;
use crate::input::{ScreenAction, TypedText, parse_step_actions};

const HEAD: &str = "schema: 4\nname: t\ntargets: [{template: win11}]\n";

fn issues(rest: &str) -> Vec<(String, String)> {
    issues_of(&format!("{HEAD}{rest}"))
        .into_iter()
        .map(|i| (i.path, i.message))
        .collect()
}

/// The one issue of a suite with this step.
fn wrong(step: &str) -> (String, String) {
    let all = issues(&format!("steps: [{{{step}}}]\n"));
    assert_eq!(all.len(), 1, "{step}: {all:?}");
    all[0].clone()
}

const NOTEPAD: &str = "\
schema: 4
name: notepad
targets: [{template: win11}]
env:
  PIN: {value: 'Se cret#1', secret: true}
steps:
  - login: desktop
  - open: [notepad.exe, notes.txt]
    cwd: C:/work
    env: {LANG: en}
  - input:
      - click: [500, 300]
      - type: Hello
      - type: {secret: PIN}
      - keys: [ctrl-s]
    when_still: true
  - screenshot: saved
    when_still: true
";

#[test]
fn steps_for_the_screen_are_read_and_written() {
    let suite = parse(NOTEPAD).unwrap();
    assert_eq!(check(&suite), []);
    assert_eq!(check_targets(&suite, family_of), []);
    assert_eq!(suite.steps[0].login, Some(LoginTo::Desktop));
    assert_eq!(
        suite.steps[1].open.as_deref().unwrap(),
        ["notepad.exe", "notes.txt"]
    );
    assert!(suite.steps[3].when_still);
    assert_eq!(parse(&to_yaml(&suite)).unwrap(), suite);
    // The stored form names the secret, and nothing else.
    let stored = canonical_json(&suite);
    assert!(stored.contains(r#"{"type":{"secret":"PIN"}}"#), "{stored}");
    assert!(!stored.contains("cret#1"), "{stored}");
    let again: Suite = serde_json::from_str(&stored).unwrap();
    assert_eq!(again.steps, suite.steps);
}

#[test]
fn a_secret_becomes_the_text_that_is_typed() {
    let suite = parse(NOTEPAD).unwrap();
    let step = &suite.steps[2];
    let values = step.input.as_deref().unwrap();
    let env = |name: &str| suite.secret(step, name).map(str::to_owned);
    let actions = parse_step_actions(values, &env).unwrap();
    assert_eq!(actions[2], ScreenAction::Type(TypedText::new("Se cret#1")));
    // Without a suite there are no secrets.
    let refused = crate::input::parse_actions(values).unwrap_err();
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0].0, 2);
    assert!(refused[0].1.contains("test suite"), "{refused:?}");
}

#[test]
fn a_secret_is_an_entry_that_is_marked_as_one() {
    let secret = |env: &str, step_env: &str| {
        issues(&format!(
            "env: {{{env}}}\nsteps: [{{input: [{{type: {{secret: PIN}}}}], env: {{{step_env}}}}}]\n"
        ))
    };
    assert_eq!(secret("PIN: {value: abc, secret: true}", ""), []);
    assert_eq!(secret("", "PIN: {value: abc, secret: true}"), []);
    for (env, step_env) in [
        ("", ""),
        ("PIN: abc", ""),
        // The step's own value wins, and it is no secret.
        ("PIN: {value: abc, secret: true}", "PIN: abc"),
    ] {
        let all = secret(env, step_env);
        assert_eq!(all.len(), 1, "{all:?}");
        assert_eq!(all[0].0, "steps[0].input[0]");
        let why = &all[0].1;
        assert!(
            why.contains("\"PIN\"") && why.contains("secret: true"),
            "{why}"
        );
    }
    // What cannot be typed is told without telling what it is.
    for (value, says) in [("Straße", "character 5"), ("''", "empty")] {
        let all = secret(&format!("PIN: {{value: {value}, secret: true}}"), "");
        assert_eq!(all.len(), 1, "{all:?}");
        let why = &all[0].1;
        assert!(why.contains("\"PIN\"") && why.contains(says), "{why}");
        assert!(!why.contains("Stra") && !why.contains('ß'), "{why}");
    }
}

#[test]
fn what_makes_no_sense_names_its_field() {
    for (step, path, says) in [
        ("open: []", "steps[0].open", "program first"),
        ("open: ['']", "steps[0].open[0]", "empty"),
        ("open: [a], cwd: ''", "steps[0].cwd", "empty"),
        ("open: [a], env: {A-B: x}", "steps[0].env.A-B", "name"),
        ("open: [a], shell: sh", "steps[0].shell", "`script`"),
        ("open: [a], expect: {exit_code: 0}", "steps[0].expect", ""),
        (
            "open: [a], when_still: true",
            "steps[0].when_still",
            "`input`",
        ),
        ("login: desktop, cwd: x", "steps[0].cwd", "`open`"),
        ("login: desktop, env: {A: x}", "steps[0].env", "`input`"),
        ("input: []", "steps[0].input[0]", "at least one"),
        ("input: [{click: [1]}]", "steps[0].input[0]", "[x, y]"),
        ("input: [{wait: 1}, {typ: x}]", "steps[0].input[1]", "typ"),
        ("input: [{type: 2026}]", "steps[0].input[0]", "quotes"),
        ("input: [{wait: 1}], cwd: x", "steps[0].cwd", ""),
        ("input: [{wait: 1}], keys: [ret]", "steps[0]", "use one"),
        ("login: desktop, run: [x]", "steps[0]", "use one"),
        (
            "login: desktop, timeout_secs: 0",
            "steps[0].timeout_secs",
            "",
        ),
    ] {
        let (at, why) = wrong(step);
        assert_eq!(at, path, "{step}: {why}");
        assert!(why.contains(says), "{step}: {why}");
    }
    let nowhere = parse(&format!("{HEAD}steps: [{{login: console}}]\n")).unwrap_err();
    assert!(nowhere.message.contains("desktop"), "{nowhere}");
    // A command is as long as `run` may be.
    let long = "x".repeat(MAX_COMMAND_BYTES);
    assert_eq!(wrong(&format!("open: [a, {long}]")).0, "steps[0]");
}

#[test]
fn steps_for_the_screen_need_schema_4() {
    for (step, field) in [
        ("login: desktop", "login"),
        ("open: [a]", "open"),
        ("input: [{wait: 1}]", "input"),
        ("screenshot: a, when_still: true", "when_still"),
        ("shows: a.png", "shows"),
    ] {
        let all = issues_of(&format!(
            "schema: 3\nname: t\ntargets: [{{template: win11}}]\nsteps: [{{{step}}}]\n"
        ));
        assert_eq!(paths(&all), [format!("steps[0].{field}")], "{all:?}");
        assert!(all[0].message.contains("schema: 4"), "{}", all[0]);
    }
}

#[test]
fn a_vm_without_power_has_no_screen_to_use() {
    for step in [
        "login: desktop",
        "open: [a]",
        "input: [{wait: 1}]",
        "shows: a.png",
    ] {
        let all = issues(&format!("steps: [{{power: cut}}, {{{step}}}]\n"));
        assert_eq!(all.len(), 1, "{all:?}");
        assert_eq!(all[0].0, "steps[1]");
        assert!(all[0].1.contains("is off"), "{}", all[0].1);
    }
}

#[test]
fn an_installed_system_has_a_screen_but_no_login() {
    let after = |step: &str| issues(&format!("steps: [{{boot: disk}}, {{{step}}}]\n"));
    assert_eq!(after("input: [{keys: [ret]}], when_still: true"), []);
    assert_eq!(after("shows: a.png"), []);
    for step in ["login: desktop", "open: [a]"] {
        let all = after(step);
        assert_eq!(all.len(), 1, "{all:?}");
        assert_eq!(all[0].0, "steps[1]");
        let why = &all[0].1;
        assert!(why.contains("`input`") && why.contains("`shows`"), "{why}");
    }
}

#[test]
fn desktops_open_in_windows_guests_only() {
    let of = |targets: &str, steps: &str| {
        let suite = parse(&format!(
            "schema: 4\nname: t\ntargets: [{targets}]\nhelpers: [{{name: db, template: deb}}]\n\
             steps: [{steps}]\n"
        ))
        .unwrap();
        assert_eq!(check(&suite), []);
        check_targets(&suite, family_of)
    };
    for step in ["login: desktop", "open: [a]"] {
        let field = step.split(':').next().unwrap();
        let all = of("{template: deb}", &format!("{{{step}}}"));
        assert_eq!(paths(&all), [format!("steps[0].{field}")]);
        let why = &all[0].message;
        assert!(
            why.contains("\"deb\"") && why.contains("add `when: windows`"),
            "{why}"
        );
        let both = "{template: deb}, {template: win11}";
        let limited = format!("{{{step}, when: windows}}, {{run: [x]}}");
        assert_eq!(of(both, &limited), []);
        let helper = of("{template: win11}", &format!("{{{step}, on: db}}"));
        assert_eq!(paths(&helper), [format!("steps[0].{field}")]);
        assert!(helper[0].message.contains("helper \"db\""));
    }
    // The mouse and the keyboard work everywhere.
    assert_eq!(of("{template: deb}", "{input: [{wait: 1}]}"), []);
}

#[test]
fn a_vm_needs_a_screen_when_a_step_uses_it() {
    let needs = |step: &str, target, helper| {
        parse(&format!(
            "{HEAD}helpers: [{{name: db, template: deb}}]\nsteps: [{{run: [x]}}, {{{step}}}]\n"
        ))
        .unwrap()
        .needs_screen(target, helper)
    };
    for step in [
        "login: desktop",
        "open: [a]",
        "input: [{wait: 1}]",
        "keys: [ret]",
        "screenshot: a",
        "shows: a.png",
    ] {
        assert!(needs(step, Family::Linux, None), "{step}");
        assert!(!needs(step, Family::Linux, Some("db")), "{step}");
        let on = format!("{step}, on: db");
        assert!(needs(&on, Family::Linux, Some("db")), "{step}");
        assert!(!needs(&on, Family::Linux, None), "{step}");
        let limited = format!("{step}, when: windows");
        assert!(!needs(&limited, Family::Linux, None), "{step}");
        assert!(needs(&limited, Family::Windows, None), "{step}");
    }
    assert!(!needs("serial: up", Family::Linux, None));
    let setup = "setup: [{screenshot: a}]\nsteps: [{run: [x]}]\n";
    let suite = parse(&format!("{HEAD}{setup}")).unwrap();
    assert!(suite.needs_screen(Family::Windows, None));
}

/// The exported schema and the checks agree on what is a step.
#[test]
fn the_exported_schema_knows_the_steps_for_the_screen() {
    let schema = jsonschema::draft202012::new(&json_schema()).unwrap();
    let valid = |step: &str| {
        let text = format!("{HEAD}steps: [{{{step}}}]\n");
        let doc: serde_json::Value = serde_saphyr::from_str(&text).unwrap();
        schema.is_valid(&doc)
    };
    let whole: serde_json::Value = serde_saphyr::from_str(NOTEPAD).unwrap();
    assert!(schema.is_valid(&whole));
    for step in [
        "input: [{click: {at: [1, 2], button: right, count: 2, hold: [ctrl]}}]",
        "input: [{move: [1, 2]}, {drag: {from: [1, 2], to: [3, 4]}}]",
        "input: [{scroll: {at: [1, 2], up: 3}}, {wait: 500}, {keys: [ctrl-s]}]",
        "shows: pictures/a.png, timeout_secs: 20",
        "input: [{click: {picture: a.png, button: right, count: 2, hold: [ctrl]}}]",
    ] {
        assert!(valid(step), "{step}");
        assert_eq!(issues(&format!("steps: [{{{step}}}]\n")), [], "{step}");
    }
    for step in [
        "login: console",
        "login: desktop, keys: [ret]",
        "open: []",
        "open: ['']",
        "input: []",
        "input: [{}]",
        "input: [{click: [1]}]",
        "input: [{click: [1, 2], wait: 3}]",
        "input: [{click: {at: [1, 2], count: 4}}]",
        "input: [{scroll: {at: [1, 2]}}]",
        "input: [{type: ''}]",
        "input: [{type: {secret: 'a b'}}]",
        "input: [{keys: []}]",
        "input: [{wait: 60001}]",
        "input: [{jump: 1}]",
        "shows: ''",
        "shows: a.png, keys: [ret]",
        "input: [{click: {button: right}}]",
        "input: [{click: {picture: ''}}]",
        "input: [{click: {at: [1, 2], picture: a.png}}]",
    ] {
        assert!(!valid(step), "{step}");
    }
}

/// What users are told to write is a suite.
#[test]
fn the_suites_in_the_glossary_are_valid() {
    let text = include_str!("../../../../docs/GLOSSARY.md").replace("\r\n", "\n");
    let suites: Vec<_> = text
        .split("```yaml\n")
        .skip(1)
        .map(|block| block.split("```").next().unwrap())
        .filter(|block| block.starts_with("schema:"))
        .collect();
    assert!(suites.len() >= 2);
    for yaml in suites {
        load(yaml).unwrap_or_else(|e| panic!("{e:?}\n{yaml}"));
    }
}

/// A suite has steps, not calls.
#[test]
fn the_limits_are_those_of_a_step() {
    let long = "x".repeat(600);
    for (step, text) in [
        (
            format!("input: [{{type: {long}}}, {{type: {long}}}]"),
            "1000",
        ),
        ("input: [{wait: 40000}, {wait: 40000}]".into(), "60 s"),
        (format!("input: [{}]", ["{wait: 1}"; 65].join(", ")), "64"),
    ] {
        let (_, why) = wrong(&step);
        assert!(why.contains(text), "{why}");
        assert!(why.contains("step") && !why.contains("call"), "{why}");
    }
}

/// The check and the exported schema agree.
#[test]
fn a_click_may_hold_no_key() {
    let step = "steps: [{input: [{click: {at: [1, 2], hold: []}}]}]\n";
    assert_eq!(issues(step), []);
    let schema = jsonschema::draft202012::new(&json_schema()).unwrap();
    let suite: serde_json::Value = serde_saphyr::from_str(&format!("{HEAD}{step}")).unwrap();
    assert!(schema.is_valid(&suite));
}

#[test]
fn a_step_can_name_an_excerpt_of_the_screen() {
    for (step, path, says) in [
        ("shows: ''", "steps[0].shows", "PNG"),
        ("shows: \"a\\0b\"", "steps[0].shows", "NUL"),
        (
            "shows: a.png, when_still: true",
            "steps[0].when_still",
            "`input`",
        ),
        ("shows: a.png, env: {A: x}", "steps[0].env", "`input`"),
        ("shows: a.png, cwd: x", "steps[0].cwd", "`open`"),
        (
            "shows: a.png, expect: {exit_code: 0}",
            "steps[0].expect",
            "",
        ),
        ("shows: a.png, screenshot: a", "steps[0]", "`shows`"),
        (
            "input: [{click: {picture: a.png, at: [1, 2]}}]",
            "steps[0].input[0]",
            "either",
        ),
        ("input: [{click: {picture: 5}}]", "steps[0].input[0]", "PNG"),
        (
            "input: [{move: {picture: a.png}}]",
            "steps[0].input[0]",
            "[x, y]",
        ),
    ] {
        let (at, why) = wrong(step);
        assert_eq!(at, path, "{step}: {why}");
        assert!(why.contains(says), "{step}: {why}");
    }
}

const LOOKS: &str = "\
schema: 4
name: looks
targets: [{template: win11}]
setup:
  - {shows: ready.png}
steps:
  - {run: [x]}
  - {shows: pictures/a.png, timeout_secs: 20}
  - input:
      - click: [1, 2]
      - click: {picture: pictures/a.png}
      - click: {picture: b.png, count: 2}
";

#[test]
fn a_suite_knows_its_excerpts() {
    let suite = parse(LOOKS).unwrap();
    assert_eq!(check(&suite), []);
    assert_eq!(parse(&to_yaml(&suite)).unwrap(), suite);
    let found = suite.pictures();
    let found: Vec<_> = found.iter().map(|(p, f)| (p.as_str(), *f)).collect();
    assert_eq!(
        found,
        [
            ("setup[0].shows", "ready.png"),
            ("steps[1].shows", "pictures/a.png"),
            ("steps[2].input[1].click.picture", "pictures/a.png"),
            ("steps[2].input[2].click.picture", "b.png"),
        ]
    );
    assert!(parse(NOTEPAD).unwrap().pictures().is_empty());
}

#[test]
fn a_suite_has_a_limit_of_excerpts() {
    let steps = |n: usize| -> String {
        let all: Vec<_> = (0..n).map(|i| format!("{{shows: {i}.png}}")).collect();
        format!("steps: [{}, {{shows: 0.png}}]\n", all.join(", "))
    };
    assert_eq!(issues(&steps(MAX_PICTURES)), []);
    let all = issues(&steps(MAX_PICTURES + 1));
    assert_eq!(all.len(), 1, "{all:?}");
    assert_eq!(all[0].0, format!("steps[{MAX_PICTURES}].shows"));
    assert!(all[0].1.contains("64"), "{all:?}");
}
