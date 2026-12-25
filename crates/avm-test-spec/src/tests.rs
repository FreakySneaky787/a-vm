// SPDX-License-Identifier: Apache-2.0

use super::*;

mod screen;

const WORDCOUNT: &str = include_str!("../../../examples/wordcount/suite.yaml");

fn minimal() -> &'static str {
    "schema: 1\nname: t\ntargets: [{template: deb}]\nsteps:\n  - run: [true]\n"
}

fn paths(issues: &[SpecIssue]) -> Vec<&str> {
    issues.iter().map(|i| i.path.as_str()).collect()
}

/// The issues of a document that parses.
fn issues_of(yaml: &str) -> Vec<SpecIssue> {
    check(&parse(yaml).unwrap_or_else(|e| panic!("{e}")))
}

fn family_of(t: &str) -> Result<Family, String> {
    match t {
        "deb" => Ok(Family::Linux),
        "win11" => Ok(Family::Windows),
        "building" => Err("template \"building\" is still building".into()),
        _ => Err(format!("no template {t:?}")),
    }
}

#[test]
fn the_wordcount_example_is_valid() {
    let suite = load(WORDCOUNT).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(suite.name, "wordcount");
    assert_eq!(suite.targets[1].name(), "windows-11");
    assert_eq!(suite.project.as_ref().unwrap().dest(), "wordcount");
    assert_eq!(check_targets(&suite, family_of), []);
    let lin: Vec<_> = suite
        .steps
        .iter()
        .filter(|s| s.applies_to(Family::Linux))
        .collect();
    assert_eq!(lin.len(), 1);
    assert_eq!(lin[0].run.as_ref().unwrap(), &["sh", "build.sh"]);
}

#[test]
fn scalars_stay_strings_where_strings_are_expected() {
    let s = parse(
        "schema: 1\nname: t\ntargets: [{template: deb}]\nenv: {A: 1, B: no, C: true}\nsteps:\n  - run: [sleep, 5, no, on, 1.50, '007']\n",
    )
    .unwrap();
    assert_eq!(
        s.steps[0].run.as_ref().unwrap(),
        &["sleep", "5", "no", "on", "1.50", "007"]
    );
    assert_eq!(s.env["A"], EnvValue::plain("1"));
    assert_eq!(s.env["B"], EnvValue::plain("no"));
    assert_eq!(s.env["C"], EnvValue::plain("true"));
}

#[test]
fn exit_codes_take_a_value_or_a_list() {
    let one = parse(&format!("{}    expect: {{exit_code: 3}}\n", minimal())).unwrap();
    let e = one.steps[0]
        .expect
        .as_ref()
        .unwrap()
        .exit_code
        .as_ref()
        .unwrap();
    assert_eq!(e, &ExitCodes::One(3));
    assert!(e.accepts(3) && !e.accepts(0));
    let any = parse(&format!("{}    expect: {{exit_code: [0, 1]}}\n", minimal())).unwrap();
    let e = any.steps[0]
        .expect
        .as_ref()
        .unwrap()
        .exit_code
        .as_ref()
        .unwrap();
    assert!(e.accepts(1) && !e.accepts(2));
    let err = parse(&format!("{}    expect: {{exit_code: zero}}\n", minimal())).unwrap_err();
    assert!(err.message.contains("line 6"), "{err}");
}

#[test]
fn unknown_fields_duplicate_keys_and_wrong_types_are_refused_with_a_location() {
    for (yaml, needle) in [
        (format!("{}colour: red\n", minimal()), "colour"),
        (format!("{}    retries: 3\n", minimal()), "retries"),
        (
            "schema: 1\nname: a\nname: b\ntargets: []\nsteps: []\n".into(),
            "line 3",
        ),
        (
            "schema: one\nname: t\ntargets: []\nsteps: []\n".into(),
            "line 1",
        ),
        ("schema: 1\nname: t\nsteps: []\n".into(), "targets"),
        (
            format!("{}env: {{A: {{value: x, hidden: true}}}}\n", minimal()),
            "hidden",
        ),
        ("schema: 1\nname: [\n".into(), "line"),
    ] {
        let err = parse(&yaml).expect_err(&yaml);
        assert!(err.message.contains(needle), "{needle:?} not in {err}");
        assert!(!err.message.contains('\n'), "{err}");
        assert!(err.message.matches("line ").count() <= 1, "{err}");
    }
}

#[test]
fn every_static_rule_names_its_field() {
    let cases: &[(&str, &str)] = &[
        (
            "schema: 5\nname: t\ntargets: [{template: deb}]\nsteps: [{run: [x]}]\n",
            "schema",
        ),
        (
            "schema: 1\nname: ' '\ntargets: [{template: deb}]\nsteps: [{run: [x]}]\n",
            "name",
        ),
        (
            "schema: 1\nname: t\ntargets: []\nsteps: [{run: [x]}]\n",
            "targets",
        ),
        (
            "schema: 1\nname: t\ntargets: [{template: deb}, {template: deb}]\nsteps: [{run: [x]}]\n",
            "targets[1]",
        ),
        (
            "schema: 1\nname: t\ntargets: [{template: ''}]\nsteps: [{run: [x]}]\n",
            "targets[0].template",
        ),
        (
            "schema: 1\nname: t\ntargets: [{template: deb}]\nsteps: []\n",
            "steps",
        ),
        (
            "schema: 1\nname: t\ntargets: [{template: deb}]\nsteps: [{}]\n",
            "steps[0]",
        ),
        (
            "schema: 1\nname: t\ntargets: [{template: deb}]\nsteps: [{run: [x], script: y}]\n",
            "steps[0]",
        ),
        (
            "schema: 1\nname: t\ntargets: [{template: deb}]\nsteps: [{run: []}]\n",
            "steps[0].run",
        ),
        (
            "schema: 1\nname: t\ntargets: [{template: deb}]\nsteps: [{run: ['']}]\n",
            "steps[0].run[0]",
        ),
        (
            "schema: 1\nname: t\ntargets: [{template: deb}]\nsteps: [{run: [x], shell: sh}]\n",
            "steps[0].shell",
        ),
        (
            "schema: 1\nname: t\ntargets: [{template: deb}]\nsteps: [{script: '  '}]\n",
            "steps[0].script",
        ),
        (
            "schema: 1\nname: t\ntargets: [{template: deb}]\nsteps: [{script: x, shell: powershell, when: linux}]\n",
            "steps[0].shell",
        ),
        (
            "schema: 1\nname: t\ntargets: [{template: deb}]\nsteps: [{run: [x], timeout_secs: 0}]\n",
            "steps[0].timeout_secs",
        ),
        (
            "schema: 1\nname: t\ntargets: [{template: deb}]\ntimeout_secs: 86401\nsteps: [{run: [x]}]\n",
            "timeout_secs",
        ),
        (
            "schema: 1\nname: t\ntargets: [{template: deb}]\nenv: {1A: x}\nsteps: [{run: [x]}]\n",
            "env.1A",
        ),
        (
            "schema: 1\nname: t\ntargets: [{template: deb}]\nsteps: [{run: [x], env: {A-B: x}}]\n",
            "steps[0].env.A-B",
        ),
        (
            "schema: 1\nname: t\ntargets: [{template: deb}]\nsteps: [{run: [x], expect: {exit_code: []}}]\n",
            "steps[0].expect.exit_code",
        ),
        (
            "schema: 1\nname: t\ntargets: [{template: deb}]\nsteps: [{run: [x], expect: {stdout: {matches: ['(']}}}]\n",
            "steps[0].expect.stdout.matches[0]",
        ),
        (
            "schema: 1\nname: t\ntargets: [{template: deb}]\nsteps: [{run: [x], expect: {stderr: {contains: ['']}}}]\n",
            "steps[0].expect.stderr.contains[0]",
        ),
        (
            "schema: 1\nname: t\ntargets: [{template: deb}]\nsteps: [{run: [x], expect: {files: ['']}}]\n",
            "steps[0].expect.files[0]",
        ),
        (
            "schema: 1\nname: t\ntargets: [{template: deb}]\nsteps: [{run: [x], name: a}, {run: [y], name: a}]\n",
            "steps[1].name",
        ),
        (
            "schema: 1\nname: t\ntargets: [{template: deb}]\nsteps: [{run: [x]}]\nartifacts: [{path: ''}]\n",
            "artifacts[0].path",
        ),
        (
            "schema: 1\nname: t\nproject: {path: ''}\ntargets: [{template: deb}]\nsteps: [{run: [x]}]\n",
            "project.path",
        ),
        (
            "schema: 1\nname: t\nproject: {path: ., exclude: ['']}\ntargets: [{template: deb}]\nsteps: [{run: [x]}]\n",
            "project.exclude[0]",
        ),
    ];
    for (yaml, path) in cases {
        let issues = issues_of(yaml);
        assert!(
            paths(&issues).contains(path),
            "{path:?} not among {issues:?} for\n{yaml}"
        );
    }
}

#[test]
fn nul_and_oversized_commands_are_refused() {
    let mut suite = parse(minimal()).unwrap();
    suite.steps[0].run = Some(vec!["a\0b".into()]);
    assert_eq!(paths(&check(&suite)), ["steps[0].run[0]"]);
    suite.steps[0].run = Some(vec!["x".repeat(MAX_COMMAND_BYTES)]);
    assert_eq!(paths(&check(&suite)), ["steps[0]"]);
}

#[test]
fn huge_regexes_are_refused() {
    let issues = issues_of(&format!(
        "{}    expect: {{stdout: {{matches: ['\\w{{1000}}\\w{{1000}}\\w{{1000}}']}}}}\n",
        minimal()
    ));
    assert_eq!(paths(&issues), ["steps[0].expect.stdout.matches[0]"]);
    assert!(issues[0].message.contains("too large"), "{issues:?}");
}

#[test]
fn targets_are_checked_against_their_family() {
    let suite = parse(
        "schema: 1\nname: t\ntargets: [{template: deb}, {template: win11}, {template: gone}, {template: building}]\nsteps:\n  - script: echo hi\n    shell: sh\n  - run: [x]\n    when: linux\n",
    )
    .unwrap();
    assert_eq!(check(&suite), []);
    let issues = check_targets(&suite, family_of);
    assert_eq!(
        paths(&issues),
        [
            "steps[0].shell",
            "targets[2].template",
            "targets[3].template"
        ],
        "{issues:?}"
    );
    assert!(issues[0].message.contains("when: linux"), "{issues:?}");
    assert!(issues[2].message.contains("still building"));

    // A target on which no test step runs is pointless.
    let only_linux = parse(
        "schema: 1\nname: t\ntargets: [{template: win11}]\nsteps: [{run: [x], when: linux}]\n",
    )
    .unwrap();
    assert_eq!(
        paths(&check_targets(&only_linux, family_of)),
        ["targets[0]"]
    );
}

#[test]
fn a_script_without_shell_uses_the_family_default() {
    let suite = parse(
        "schema: 1\nname: t\ntargets: [{template: deb}, {template: win11}]\nsteps: [{script: echo hi}]\n",
    )
    .unwrap();
    assert_eq!(check_targets(&suite, family_of), []);
    assert_eq!(Family::Windows.default_shell(), Shell::Powershell);
    assert_eq!(Family::Linux.default_shell(), Shell::Sh);
}

#[test]
fn yaml_round_trips() {
    let suite = load(WORDCOUNT).unwrap();
    let again = load(&to_yaml(&suite)).unwrap_or_else(|e| panic!("{e:?}\n{}", to_yaml(&suite)));
    assert_eq!(again, suite);

    // Every field set, including the custom forms.
    let mut full = suite.clone();
    full.timeout_secs = Some(60);
    full.preserve_on_failure = true;
    full.env.insert(
        "TOKEN".into(),
        EnvValue {
            value: "s3cret: yes".into(),
            secret: true,
        },
    );
    full.steps[0].expect.as_mut().unwrap().exit_code = Some(ExitCodes::Any(vec![0, 2]));
    full.steps[1].script = Some("line 1\nline 2: 'q' \"d\"\n".into());
    full.steps[1].run = None;
    full.steps[1].shell = Some(Shell::Powershell);
    full.steps[1].env.insert("N".into(), EnvValue::plain("007"));
    full.steps[1].continue_on_failure = true;
    let again = load(&to_yaml(&full)).unwrap_or_else(|e| panic!("{e:?}\n{}", to_yaml(&full)));
    assert_eq!(again, full);
}

#[test]
fn the_hash_ignores_formatting_and_hides_secrets() {
    let a = parse(minimal()).unwrap();
    let b = parse(
        "# comment\nsteps:\n- run:\n  - true\ntargets:\n- template: deb\nname: t\nschema: 1\n",
    )
    .unwrap();
    assert_eq!(spec_hash(&a), spec_hash(&b));
    assert!(spec_hash(&a).starts_with("sha256:") && spec_hash(&a).len() == 7 + 64);

    let mut c = a.clone();
    c.steps[0].run = Some(vec!["false".into()]);
    assert_ne!(spec_hash(&a), spec_hash(&c));

    let mut s1 = a.clone();
    s1.env.insert(
        "K".into(),
        EnvValue {
            value: "hunter2".into(),
            secret: true,
        },
    );
    let mut s2 = s1.clone();
    s2.env.get_mut("K").unwrap().value = "other".into();
    assert!(!canonical_json(&s1).contains("hunter2"));
    assert_eq!(spec_hash(&s1), spec_hash(&s2));
}

#[test]
fn oversized_documents_are_refused_before_parsing() {
    let big = format!("{}# {}\n", minimal(), "x".repeat(MAX_DOCUMENT_BYTES));
    assert!(parse(&big).unwrap_err().message.contains("larger than"));
}

#[test]
fn bash_fits_both_families() {
    assert!(Shell::Bash.fits(Family::Linux) && Shell::Bash.fits(Family::Windows));
    assert!(Shell::Sh.fits(Family::Linux) && !Shell::Sh.fits(Family::Windows));
    assert!(Shell::Powershell.fits(Family::Windows) && !Shell::Powershell.fits(Family::Linux));
}

#[test]
fn a_bash_step_checks_on_windows_and_linux_targets() {
    let suite = parse(
        "schema: 1\nname: t\ntargets: [{template: deb}, {template: win11}]\nsteps:\n  - script: echo \"$BASH_VERSION\"\n    shell: bash\n",
    )
    .unwrap();
    assert_eq!(check(&suite), []);
    assert_eq!(check_targets(&suite, family_of), []);
    for when in ["linux", "windows"] {
        let yaml = format!(
            "schema: 1\nname: t\ntargets: [{{template: deb}}]\nsteps: [{{script: x, shell: bash, when: {when}}}]\n"
        );
        assert_eq!(issues_of(&yaml), [], "{when}");
    }
}

#[test]
fn sh_on_a_windows_target_is_still_refused() {
    let suite = parse(
        "schema: 1\nname: t\ntargets: [{template: win11}]\nsteps: [{script: x, shell: sh}]\n",
    )
    .unwrap();
    let issues = check_targets(&suite, family_of);
    assert_eq!(paths(&issues), ["steps[0].shell"], "{issues:?}");
    assert!(issues[0].message.contains("when: linux"), "{issues:?}");
}

#[test]
fn bash_round_trips() {
    let yaml =
        "schema: 1\nname: t\ntargets: [{template: deb}]\nsteps: [{script: make, shell: bash}]\n";
    let suite = parse(yaml).unwrap();
    assert_eq!(suite.steps[0].shell, Some(Shell::Bash));
    let again = parse(&to_yaml(&suite)).unwrap();
    assert_eq!(again, suite);
}

fn v2(steps: &str) -> String {
    format!("schema: 2\nname: t\ntargets: [{{template: deb}}]\nsteps: {steps}\n")
}

/// The paths and messages of a schema-2 suite's issues.
fn issues_v2(steps: &str) -> Vec<(String, String)> {
    issues_of(&v2(steps))
        .into_iter()
        .map(|i| (i.path, i.message))
        .collect()
}

fn has(issues: &[(String, String)], path: &str, needle: &str) -> bool {
    issues.iter().any(|(p, m)| p == path && m.contains(needle))
}

#[test]
fn schema_1_suites_still_check() {
    assert_eq!(issues_of(minimal()), []);
    assert_eq!(issues_of(WORDCOUNT), []);
}

#[test]
fn schema_2_suites_with_the_new_steps_check() {
    let i = issues_v2(
        "[{serial: done failed=0, timeout_secs: 420}, {serial_matches: 'state (running|degraded)'}, \
         {screenshot: desktop}, {keys: [ret, f2], when_still: true}, {run: [x]}]",
    );
    assert_eq!(i, []);
}

#[test]
fn new_step_fields_need_schema_2() {
    let yaml = "schema: 1\nname: t\ntargets: [{template: deb}]\nsteps: [{serial: hi}, {screenshot: s}, {keys: [ret]}, {serial_matches: x}]\n";
    let i: Vec<_> = issues_of(yaml)
        .into_iter()
        .map(|i| (i.path, i.message))
        .collect();
    for path in [
        "steps[0].serial",
        "steps[1].screenshot",
        "steps[2].keys",
        "steps[3].serial_matches",
    ] {
        assert!(has(&i, path, "needs schema: 2"), "{path}: {i:?}");
    }
}

#[test]
fn exactly_one_action_per_step() {
    assert!(has(
        &issues_v2("[{run: [x], serial: hi}]"),
        "steps[0]",
        "use one"
    ));
    assert!(has(
        &issues_v2("[{screenshot: a, keys: [ret]}]"),
        "steps[0]",
        "use one"
    ));
    assert!(has(&issues_v2("[{name: nothing}]"), "steps[0]", "needs"));
}

#[test]
fn new_steps_take_no_command_fields() {
    assert!(has(
        &issues_v2("[{serial: hi, expect: {exit_code: 0}}]"),
        "steps[0].expect",
        ""
    ));
    assert!(has(
        &issues_v2("[{screenshot: a, shell: sh}]"),
        "steps[0].shell",
        ""
    ));
    assert!(has(
        &issues_v2("[{keys: [ret], cwd: x}]"),
        "steps[0].cwd",
        ""
    ));
    assert!(has(
        &issues_v2("[{serial: hi, env: {A: b}}]"),
        "steps[0].env",
        ""
    ));
    assert!(has(
        &issues_v2("[{serial: hi, when_still: true}]"),
        "steps[0].when_still",
        ""
    ));
    assert!(has(
        &issues_v2("[{run: [x], when_still: true}]"),
        "steps[0].when_still",
        ""
    ));
}

#[test]
fn key_chords_are_key_names() {
    assert!(
        issues_v2("[{keys: [ctrl-alt-f2, shift-s]}]")
            .iter()
            .all(|(path, _)| !path.contains("keys")),
        "{:?}",
        issues_v2("[{keys: [ctrl-alt-f2, shift-s]}]")
    );
    for (i, bad) in ["ctrl--x", "-x", "Shift", "x-"].iter().enumerate() {
        let yaml = format!("[{{keys: [ret, '{bad}']}}]");
        assert!(
            has(&issues_v2(&yaml), "steps[0].keys[1]", ""),
            "case {i}: {bad}"
        );
    }
}

#[test]
fn screenshot_names_and_keys_are_checked() {
    assert!(has(
        &issues_v2("[{screenshot: 'a b'}]"),
        "steps[0].screenshot",
        ""
    ));
    assert!(has(
        &issues_v2("[{screenshot: ''}]"),
        "steps[0].screenshot",
        ""
    ));
    assert!(has(&issues_v2("[{keys: []}]"), "steps[0].keys", "empty"));
    assert!(has(&issues_v2("[{keys: [Ret]}]"), "steps[0].keys[0]", ""));
    assert!(has(
        &issues_v2("[{keys: [ret, '']}]"),
        "steps[0].keys[1]",
        ""
    ));
    assert!(has(
        &issues_v2("[{serial_matches: '('}]"),
        "steps[0].serial_matches",
        ""
    ));
    assert!(has(
        &issues_v2("[{serial: ''}]"),
        "steps[0].serial",
        "empty"
    ));
}

#[test]
fn fmt_keeps_the_schema_number() {
    let one = parse(minimal()).unwrap();
    assert!(
        to_yaml(&one).starts_with("schema: 1\n"),
        "{}",
        to_yaml(&one)
    );
    let two = parse(&v2("[{serial: hi}]")).unwrap();
    let yaml = to_yaml(&two);
    assert!(yaml.starts_with("schema: 2\n"), "{yaml}");
    assert_eq!(parse(&yaml).unwrap(), two);
}

/// The paths of the issues of a schema 3 suite with `rest` after its target.
fn boot_issues(rest: &str) -> Vec<String> {
    let yaml = format!("schema: 3\nname: t\ntargets: [{{template: iso}}]\n{rest}\n");
    check(&parse(&yaml).unwrap())
        .into_iter()
        .map(|i| i.path)
        .collect()
}

#[test]
fn a_boot_step_checks() {
    let ok = "steps: [{script: install}, {name: b, boot: disk, when: linux, timeout_secs: 120}, \
              {serial: up}, {serial_matches: u.}, {keys: [ret]}, {screenshot: s}]";
    assert_eq!(boot_issues(ok), Vec::<String>::new());
    assert_eq!(boot_issues("steps: [{boot: disk}]"), Vec::<String>::new());
}

#[test]
fn a_boot_step_is_refused_where_it_cannot_work() {
    for (rest, path) in [
        (
            "setup: [{boot: disk}]\nsteps: [{serial: x}]",
            "setup[0].boot",
        ),
        ("steps: [{boot: disk}, {boot: disk}]", "steps[1].boot"),
        ("steps: [{boot: disk}, {serial: x}, {run: [x]}]", "steps[2]"),
        ("steps: [{boot: disk}, {script: x}]", "steps[1]"),
        ("steps: [{boot: disk}]\nartifacts: [{path: x}]", "artifacts"),
        (
            "steps: [{boot: disk, timeout_secs: 119}]",
            "steps[0].timeout_secs",
        ),
        (
            "steps: [{boot: disk, continue_on_failure: true}]",
            "steps[0].continue_on_failure",
        ),
        ("steps: [{boot: disk, when: windows}]", "steps[0].when"),
        ("steps: [{boot: disk, cwd: x}]", "steps[0].cwd"),
        ("steps: [{boot: disk, script: x}]", "steps[0]"),
        (
            "steps: [{boot: disk, when_still: true}]",
            "steps[0].when_still",
        ),
    ] {
        assert_eq!(boot_issues(rest), [path], "{rest}");
    }
    assert_eq!(
        issues_v2("[{boot: disk}]")
            .iter()
            .map(|i| i.0.as_str())
            .collect::<Vec<_>>(),
        ["steps[0].boot"]
    );
}

/// The issues of a schema 4 suite with a helper `server`.
fn helper_issues(rest: &str) -> Vec<(String, String)> {
    let yaml = format!(
        "schema: 4\nname: t\ntargets: [{{template: deb}}]\n\
         helpers: [{{name: server, template: win11}}]\n{rest}\n"
    );
    issues_of(&yaml)
        .into_iter()
        .map(|i| (i.path, i.message))
        .collect()
}

#[test]
fn steps_and_artifacts_run_on_a_helper() {
    let ok = "setup: [{on: server, run: [x]}]\n\
              steps: [{run: [y]}, {on: server, script: z, shell: powershell}]\n\
              artifacts: [{path: a}, {path: b, on: server}]";
    assert_eq!(helper_issues(ok), []);
    let suite = parse(&format!(
        "schema: 4\nname: t\ntargets: [{{template: deb}}]\n\
         helpers: [{{name: server, template: win11}}]\n{ok}\n"
    ))
    .unwrap();
    assert_eq!(suite.helpers[0].name, "server");
    assert_eq!(suite.steps[1].on.as_deref(), Some("server"));
    assert_eq!(suite.artifacts[1].on.as_deref(), Some("server"));
    // The shell is checked against the helper's guest, not the target's.
    assert_eq!(check_targets(&suite, family_of), []);
    assert_eq!(parse(&to_yaml(&suite)).unwrap(), suite);
}

#[test]
fn a_helper_s_shell_has_nothing_to_do_with_when() {
    // `when` asks for the target, the shell runs on the helper.
    let ok = "steps: [{on: server, when: linux, shell: powershell, script: x}]";
    assert_eq!(helper_issues(ok), []);
    let bad = "steps: [{when: linux, shell: powershell, script: x}]";
    assert_eq!(helper_issues(bad)[0].0, "steps[0].shell");
}

#[test]
fn a_step_names_a_helper_the_suite_has() {
    for (rest, path, says) in [
        ("steps: [{on: db, run: [x]}]", "steps[0].on", "\"server\""),
        (
            "setup: [{on: target, run: [x]}]\nsteps: [{run: [x]}]",
            "setup[0].on",
            "leave `on` out",
        ),
        (
            "steps: [{run: [x]}]\nartifacts: [{path: a, on: db}]",
            "artifacts[0].on",
            "\"server\"",
        ),
        (
            "steps: [{on: server, boot: disk}]",
            "steps[0].on",
            "ISO template",
        ),
    ] {
        let issues = helper_issues(rest);
        assert_eq!(issues.len(), 1, "{rest}: {issues:?}");
        assert_eq!(issues[0].0, path, "{rest}");
        assert!(issues[0].1.contains(says), "{rest}: {}", issues[0].1);
    }
    let none = issues_of(
        "schema: 4\nname: t\ntargets: [{template: deb}]\nsteps: [{on: server, run: [x]}]\n",
    );
    assert_eq!(paths(&none), ["steps[0].on"]);
    assert!(none[0].message.contains("no `helpers`"), "{}", none[0]);
}

#[test]
fn helper_names_are_host_names() {
    let of = |helpers: &str| {
        issues_of(&format!(
            "schema: 4\nname: t\ntargets: [{{template: deb}}]\nhelpers: {helpers}\n\
             steps: [{{run: [x]}}]\n"
        ))
        .into_iter()
        .map(|i| i.path)
        .collect::<Vec<_>>()
    };
    let ok = "[{name: a, template: deb}, {name: db-2, template: deb}]";
    assert_eq!(of(ok), Vec::<String>::new());
    for bad in [
        "''",
        "Server",
        "a b",
        "-a",
        "a-",
        "2a",
        "a_b",
        "target",
        "localhost",
        "ü",
    ] {
        assert_eq!(
            of(&format!("[{{name: {bad}, template: deb}}]")),
            ["helpers[0].name"],
            "{bad}"
        );
    }
    let long = "a".repeat(33);
    assert_eq!(
        of(&format!("[{{name: {long}, template: deb}}]")),
        ["helpers[0].name"]
    );
    assert_eq!(
        of("[{name: a, template: deb}, {name: a, template: win11}]"),
        ["helpers[1].name"]
    );
    assert_eq!(of("[{name: a, template: ' '}]"), ["helpers[0].template"]);
    let four = "[{name: a, template: d}, {name: b, template: d}, {name: c, template: d}, \
                {name: d, template: d}]";
    assert_eq!(of(four), ["helpers"]);
}

#[test]
fn helpers_need_schema_4() {
    let issues = issues_of(
        "schema: 3\nname: t\ntargets: [{template: deb}]\n\
         helpers: [{name: server, template: deb}]\nsteps: [{on: server, run: [x]}]\n",
    );
    assert_eq!(paths(&issues), ["helpers"]);
    assert!(issues[0].message.contains("schema: 4"), "{}", issues[0]);
}

#[test]
fn a_helper_s_template_and_shell_are_checked() {
    let of = |helper: &str, step: &str| {
        let suite = parse(&format!(
            "schema: 4\nname: t\ntargets: [{{template: deb}}, {{template: win11}}]\n\
             helpers: [{{name: server, template: {helper}}}]\nsteps: [{step}]\n"
        ))
        .unwrap();
        check_targets(&suite, family_of)
    };
    assert_eq!(
        paths(&of("building", "{run: [x]}")),
        ["helpers[0].template"]
    );
    let wrong = of("deb", "{on: server, script: x, shell: powershell}");
    assert_eq!(paths(&wrong), ["steps[0].shell"]);
    assert!(
        wrong[0].message.contains("helper \"server\""),
        "{}",
        wrong[0]
    );
    // `when` still asks for the target: the step runs next to one of them.
    let limited = of("deb", "{on: server, script: x, shell: sh, when: windows}");
    assert_eq!(paths(&limited), ["targets[0]"]);
}

#[test]
fn faults_are_read_and_written() {
    let suite = parse(
        "schema: 4\nname: f\ntargets: [{template: deb}]\nhelpers: [{name: db, template: deb}]\n\
         steps:\n  - {network: cut, on: db}\n  - network: {delay_ms: 200, loss_percent: 5}\n  \
         - network: {loss_percent: 1}\n  - {network: restore, on: db}\n  - {power: cut}\n  \
         - {power: restore}\n",
    )
    .unwrap();
    assert_eq!(check(&suite), []);
    let network: Vec<_> = suite.steps.iter().filter_map(|s| s.network).collect();
    assert_eq!(
        network,
        [
            NetworkFault::Cut,
            NetworkFault::Slow {
                delay_ms: 200,
                loss_percent: 5
            },
            NetworkFault::Slow {
                delay_ms: 0,
                loss_percent: 1
            },
            NetworkFault::Restore,
        ]
    );
    assert_eq!(suite.steps[4].power, Some(PowerFault::Cut));
    assert_eq!(parse(&to_yaml(&suite)).unwrap(), suite);
    // What is meant instead is part of the refusal.
    for (bad, why) in [
        ("network: off", "cut, restore or"),
        ("network: {speed: 3}", "delay_ms"),
        ("power: off", "cut"),
    ] {
        let text =
            format!("schema: 4\nname: f\ntargets: [{{template: deb}}]\nsteps: [{{{bad}}}]\n");
        let e = parse(&text).unwrap_err();
        assert!(format!("{e:?}").contains(why), "{bad}: {e:?}");
    }
}

#[test]
fn faults_stand_where_they_can_work() {
    let issues = helper_issues;
    let step = |s: &str| format!("steps: [{{{s}}}]\n");
    let first = |rest: &str| {
        let all = issues(rest);
        assert_eq!(all.len(), 1, "{rest}: {all:?}");
        all[0].clone()
    };
    let alone = "schema: 4\nname: t\ntargets: [{template: deb}]\nsteps: [{network: cut}]\n";
    let alone = check(&parse(alone).unwrap());
    let (path, why) = (&alone[0].path, &alone[0].message);
    assert_eq!(path, "steps[0].network");
    assert!(why.contains("helpers"), "{why}");
    for (s, at) in [
        ("network: {delay_ms: 60000}", "steps[0].network"),
        ("network: {loss_percent: 100}", "steps[0].network"),
        ("network: {delay_ms: 0}", "steps[0].network"),
        ("network: cut, cwd: x", "steps[0].cwd"),
        ("power: cut, shell: sh", "steps[0].shell"),
        ("power: cut, run: [ls]", "steps[0]"),
        ("power: restore", "steps[0].power"),
    ] {
        assert_eq!(first(&step(s)).0, at, "{s}");
    }

    // Nothing runs on a VM that is off.
    let story = |steps: &str| format!("steps: [{steps}]\n");
    let off = first(&story(
        "{power: cut, on: server}, {run: [ls]}, {run: [ls], on: server}",
    ));
    assert_eq!(off.0, "steps[2]");
    assert!(
        off.1.contains("is off") && off.1.contains("restore"),
        "{}",
        off.1
    );
    assert_eq!(
        first(&story("{power: cut}, {power: cut}")).0,
        "steps[1].power"
    );
    assert_eq!(
        first(&format!(
            "{}artifacts: [{{path: x}}, {{path: y, on: server}}]\n",
            story("{power: cut, on: server}")
        ))
        .0,
        "artifacts[1]"
    );
    // Setup steps count, and a repaired VM is as good as new.
    assert_eq!(
        issues(
            "setup: [{power: cut}]\nsteps: [{power: restore}, {run: [ls]}, {power: cut}, \
             {power: restore}]\nartifacts: [{path: x}]\n"
        ),
        []
    );
    // Only on some targets: nobody knows here.
    assert_eq!(
        issues("steps: [{power: cut, when: linux}, {run: [ls]}]\n"),
        []
    );
}

#[test]
fn faults_need_schema_4() {
    for (step, field) in [("network: cut", "network"), ("power: cut", "power")] {
        let text =
            format!("schema: 3\nname: f\ntargets: [{{template: deb}}]\nsteps: [{{{step}}}]\n");
        let all = check(&parse(&text).unwrap());
        assert!(
            all.iter()
                .any(|i| i.path == format!("steps[0].{field}") && i.message.contains("schema: 4")),
            "{all:?}"
        );
    }
}

#[test]
fn the_examples_are_valid() {
    for text in [
        WORDCOUNT,
        include_str!("../../../examples/client-server/suite.yaml"),
        include_str!("../../../examples/window-app/suite.yaml"),
        include_str!("../../../examples/simple-os/suite.yaml"),
        include_str!("../../../examples/simple-os/install.yaml"),
    ] {
        let suite = parse(text).unwrap();
        assert_eq!(check(&suite), []);
        assert_eq!(notes(&suite), []);
    }
}

#[test]
fn an_artifact_path_that_misses_the_project_gets_a_note() {
    let suite = |project: &str, path: &str| {
        let text = format!(
            "schema: 1\nname: s\n{project}targets: [{{template: deb}}]\n\
             steps: [{{run: [x]}}]\nartifacts: [{{path: '{path}'}}]\n"
        );
        parse(&text).unwrap()
    };
    let project = "project: {path: .}\n";
    let todo = "project: {path: ., dest: ./todo/}\n";
    for (project, path, meant) in [
        (project, "todo.txt", "project/todo.txt"),
        (project, "./out/", "project/out/"),
        (project, r"out\a.txt", r"project/out\a.txt"),
        (todo, "project/out", "todo/project/out"),
        (
            "project: {path: ., dest: /srv/app}\n",
            "out",
            "/srv/app/out",
        ),
    ] {
        let suite = suite(project, path);
        let notes = notes(&suite);
        assert_eq!(notes.len(), 1, "{path}");
        assert_eq!(notes[0].path, "artifacts[0].path");
        assert!(
            notes[0].message.contains(&format!("{meant:?}")),
            "{notes:?}"
        );
        assert_eq!(
            artifact_hint(&suite, path).as_ref(),
            Some(&notes[0].message)
        );
        // It can be meant like that: the suite runs.
        assert_eq!(check(&suite), []);
    }
    for (project, path) in [
        ("", "todo.txt"),
        (project, "project/out"),
        (project, "./project"),
        (todo, r"todo\out"),
        // The folder that the project lies in.
        ("project: {path: ., dest: src/app}\n", "src"),
        (project, "/var/log/syslog"),
        (project, "C:/logs"),
        (project, r"\logs"),
        (project, "../avm/x"),
        // Windows does not care.
        (project, r"Project\out"),
        // The steps work in the home folder.
        ("project: {path: ., dest: .}\n", "out"),
    ] {
        let suite = suite(project, path);
        assert_eq!(notes(&suite), [], "{path}");
    }
    // A step wrote it into a folder that starts in the home folder, too.
    let mut elsewhere = suite(project, "work/out.txt");
    assert_eq!(notes(&elsewhere).len(), 1);
    elsewhere.steps[0].cwd = Some("work".into());
    assert_eq!(notes(&elsewhere), []);
    elsewhere.steps[0].cwd = Some("/work".into());
    assert_eq!(notes(&elsewhere).len(), 1);
}

#[test]
fn a_tilde_is_no_home_folder() {
    let text = "schema: 1\nname: s\nproject: {path: ., dest: ~/app}\ntargets: [{template: deb}]\n\
                setup: [{run: [x], cwd: '~'}]\nsteps: [{run: [x], cwd: '~\\sub'}, {run: [x], cwd: a~}]\n\
                artifacts: [{path: ~/app/out.txt}, {path: app/~x}]\n";
    let found = notes(&parse(text).unwrap());
    let paths: Vec<_> = found.iter().map(|n| n.path.as_str()).collect();
    let all = [
        "project.dest",
        "setup[0].cwd",
        "steps[0].cwd",
        "artifacts[0].path",
    ];
    assert_eq!(paths, all, "{found:?}");
    for (note, meant) in found.iter().zip(["app", ".", "sub", "app/out.txt"]) {
        assert!(note.message.contains("`~`"), "{note:?}");
        assert!(note.message.contains(&format!("{meant:?}")), "{note:?}");
    }
}

#[test]
fn vms_have_the_size_the_suite_says() {
    let text = "schema: 4\nname: s\n\
                targets: [{template: deb, memory_mib: 4096}, {template: win11, vcpus: 2}]\n\
                helpers: [{name: db, template: deb, vcpus: 1, memory_mib: 512}]\n\
                steps: [{run: [x]}]\n";
    let suite = parse(text).unwrap();
    assert_eq!(check(&suite), []);
    assert_eq!(parse(&to_yaml(&suite)).unwrap(), suite);
    let size = |vcpus, memory_mib| VmSize { vcpus, memory_mib };
    assert_eq!(suite.size("deb", None), size(None, Some(4096)));
    assert_eq!(suite.size("win11", None), size(Some(2), None));
    assert_eq!(suite.size("win11", Some("db")), size(Some(1), Some(512)));
    // Nobody meant these.
    let bad = text
        .replace("4096", "63")
        .replace("vcpus: 2", "vcpus: 0")
        .replace("vcpus: 1", "vcpus: 256");
    let paths: Vec<_> = check(&parse(&bad).unwrap())
        .into_iter()
        .map(|i| i.path)
        .collect();
    assert_eq!(
        paths,
        [
            "targets[0].memory_mib",
            "targets[1].vcpus",
            "helpers[0].vcpus"
        ]
    );
    let old = "schema: 3\nname: s\ntargets: [{template: deb, vcpus: 2}]\nsteps: [{run: [x]}]\n";
    let issues = check(&parse(old).unwrap());
    assert_eq!(issues[0].path, "targets[0].vcpus");
    assert!(issues[0].message.contains("schema: 4"), "{issues:?}");
}
