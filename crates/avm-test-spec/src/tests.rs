// SPDX-License-Identifier: Apache-2.0

use super::*;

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
            "schema: 4\nname: t\ntargets: [{template: deb}]\nsteps: [{run: [x]}]\n",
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
