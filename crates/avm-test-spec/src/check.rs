// SPDX-License-Identifier: Apache-2.0

//! Validation of a parsed suite. Every finding names the field it is about
//! (`steps[2].run`), so editors and the CLI can point at it.

use std::collections::{BTreeMap, HashSet};
use std::fmt;

use serde::Serialize;

use crate::input::parse_step_actions;
use crate::model::{
    EnvValue, Expect, Family, MAX_TIMEOUT_SECS, MIN_SCHEMA_VERSION, NetworkFault, OutputExpect,
    PowerFault, SCHEMA_VERSION, Step, Suite,
};

/// Limits that keep a suite (and the reports it produces) a sane size.
pub const MAX_NAME_CHARS: usize = 100;
pub const MAX_TARGETS: usize = 16;
/// Helpers next to each target (ADR-0041).
pub const MAX_HELPERS: usize = 3;
/// What the target's own VM is called on the private network.
pub const TARGET_HOST: &str = "target";
pub const MAX_STEPS: usize = 500;
pub const MAX_ARTIFACTS: usize = 100;
pub const MAX_PATTERNS: usize = 100;
/// The longest name of a helper.
pub(crate) const MAX_HOST_NAME_BYTES: usize = 32;
/// Program, arguments, directory and environment of one step together, as
/// `guest.exec` allows.
pub const MAX_COMMAND_BYTES: usize = 256 << 10;
pub const MAX_PATH_BYTES: usize = 4096;
/// Different files with excerpts of the screen that a suite names.
pub const MAX_PICTURES: usize = 64;
/// Compiled size limit of one `matches` pattern.
pub const REGEX_SIZE_LIMIT: usize = 1 << 20;

/// One validation finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpecIssue {
    /// The field, e.g. `steps[2].expect.stdout.matches[0]`; empty for the
    /// whole document.
    pub path: String,
    pub message: String,
}

impl SpecIssue {
    pub fn new(path: impl Into<String>, message: impl Into<String>) -> Self {
        SpecIssue {
            path: path.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for SpecIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.path.is_empty() {
            f.write_str(&self.message)
        } else {
            write!(f, "{}: {}", self.path, self.message)
        }
    }
}

struct Issues(Vec<SpecIssue>);

impl Issues {
    fn add(&mut self, path: impl Into<String>, message: impl Into<String>) {
        self.0.push(SpecIssue::new(path, message));
    }
}

/// Environment variable names as `guest.exec` accepts them
/// (`avm_guest::ssh::is_env_name`).
pub fn is_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        && name.len() <= 128
}

/// Checks everything that does not need the host or `avmd`: the schema
/// version, required fields, step shape, limits, timeouts, environment
/// names, guest paths and regular expressions.
pub fn check(suite: &Suite) -> Vec<SpecIssue> {
    let mut out = Issues(Vec::new());
    if !(MIN_SCHEMA_VERSION..=SCHEMA_VERSION).contains(&suite.schema) {
        out.add(
            "schema",
            format!(
                "schema version {} is not supported; this A-VM reads versions \
                 {MIN_SCHEMA_VERSION} to {SCHEMA_VERSION}",
                suite.schema
            ),
        );
    }
    check_label(&mut out, "name", &suite.name);
    if let Some(p) = &suite.project {
        if p.path.trim().is_empty() {
            out.add("project.path", "is empty");
        } else if p.path.contains('\0') {
            out.add("project.path", "contains NUL");
        }
        if let Some(dest) = &p.dest {
            check_guest_path(&mut out, "project.dest", dest);
        }
        for (i, g) in p.exclude.iter().enumerate() {
            if g.is_empty() || g.contains('\0') {
                out.add(format!("project.exclude[{i}]"), "is empty or contains NUL");
            }
        }
    }

    if suite.targets.is_empty() {
        out.add("targets", "a suite needs at least one target");
    } else if suite.targets.len() > MAX_TARGETS {
        out.add("targets", format!("at most {MAX_TARGETS} targets"));
    }
    let mut names = HashSet::new();
    for (i, t) in suite.targets.iter().enumerate() {
        if t.template.trim().is_empty() {
            out.add(format!("targets[{i}].template"), "is empty");
        }
        if let Some(n) = &t.name {
            check_label(&mut out, &format!("targets[{i}].name"), n);
        }
        let path = format!("targets[{i}]");
        check_size(&mut out, &path, suite.schema, t.vcpus, t.memory_mib);
        if !names.insert(t.name().to_owned()) {
            out.add(
                format!("targets[{i}]"),
                format!(
                    "target name {:?} is used twice; give one of them a `name`",
                    t.name()
                ),
            );
        }
    }

    check_helpers(&mut out, suite);
    check_pictures(&mut out, suite);

    check_env(&mut out, "env", &suite.env);
    if suite.steps.is_empty() {
        out.add("steps", "a suite needs at least one step");
    }
    if suite.setup.len() + suite.steps.len() > MAX_STEPS {
        out.add(
            "steps",
            format!("at most {MAX_STEPS} steps and setup steps"),
        );
    }
    let mut step_names = HashSet::new();
    for (list, steps) in [("setup", &suite.setup), ("steps", &suite.steps)] {
        for (i, step) in steps.iter().enumerate() {
            let path = format!("{list}[{i}]");
            check_step(&mut out, &path, step, suite);
            if let Some(n) = &step.name
                && !step_names.insert(n.clone())
            {
                out.add(
                    format!("{path}.name"),
                    format!("step name {n:?} is used twice"),
                );
            }
        }
    }

    check_boot(&mut out, suite);
    check_faults(&mut out, suite);

    if suite.artifacts.len() > MAX_ARTIFACTS {
        out.add("artifacts", format!("at most {MAX_ARTIFACTS} artifacts"));
    }
    for (i, a) in suite.artifacts.iter().enumerate() {
        check_guest_path(&mut out, &format!("artifacts[{i}].path"), &a.path);
    }
    if let Some(t) = suite.timeout_secs {
        check_timeout(&mut out, "timeout_secs", t);
    }
    out.0
}

/// The size of a VM, where the suite says it.
fn check_size(
    out: &mut Issues,
    path: &str,
    schema: u32,
    vcpus: Option<u32>,
    memory_mib: Option<u32>,
) {
    for (field, value, (min, max)) in [
        ("vcpus", vcpus, VCPUS),
        ("memory_mib", memory_mib, MEMORY_MIB),
    ] {
        let Some(value) = value else { continue };
        if schema < 4 {
            out.add(
                format!("{path}.{field}"),
                "needs schema: 4 (set `schema: 4` at the top of the suite)",
            );
        } else if !(min..=max).contains(&value) {
            out.add(
                format!("{path}.{field}"),
                format!("must be between {min} and {max}"),
            );
        }
    }
}

/// The helpers, and that every `on` names one of them.
fn check_helpers(out: &mut Issues, suite: &Suite) {
    if !suite.helpers.is_empty() && suite.schema < 4 {
        out.add(
            "helpers",
            "need schema: 4 (set `schema: 4` at the top of the suite)",
        );
    }
    if suite.helpers.len() > MAX_HELPERS {
        out.add("helpers", format!("at most {MAX_HELPERS} helpers"));
    }
    let mut names = HashSet::new();
    for (i, h) in suite.helpers.iter().enumerate() {
        let path = format!("helpers[{i}].name");
        if !is_host_name(&h.name) {
            out.add(
                path,
                format!(
                    "{:?} cannot be a host name: use 1-{MAX_HOST_NAME_BYTES} characters of a-z, \
                     0-9 and '-', a letter first and no '-' at the end",
                    h.name
                ),
            );
        } else if h.name == TARGET_HOST || h.name == "localhost" {
            out.add(path, format!("the name {:?} is taken", h.name));
        } else if !names.insert(&h.name) {
            out.add(path, format!("helper name {:?} is used twice", h.name));
        }
        if h.template.trim().is_empty() {
            out.add(format!("helpers[{i}].template"), "is empty");
        }
        let path = format!("helpers[{i}]");
        check_size(out, &path, suite.schema, h.vcpus, h.memory_mib);
    }
    let known = |on: &str| suite.helpers.iter().any(|h| h.name == on);
    let why = |on: &str| {
        if on == TARGET_HOST {
            return "leave `on` out for the target's own VM".to_owned();
        }
        if suite.helpers.is_empty() {
            return format!("names helper {on:?}, but the suite has no `helpers`");
        }
        let all: Vec<String> = suite
            .helpers
            .iter()
            .map(|h| format!("{:?}", h.name))
            .collect();
        format!("no helper is called {on:?}; there is {}", all.join(", "))
    };
    for (list, steps) in [("setup", &suite.setup), ("steps", &suite.steps)] {
        for (i, step) in steps.iter().enumerate() {
            let Some(on) = &step.on else { continue };
            if !known(on) {
                out.add(format!("{list}[{i}].on"), why(on));
            } else if step.boot.is_some() {
                out.add(
                    format!("{list}[{i}].on"),
                    "only a target from an ISO template restarts from its disk",
                );
            }
        }
    }
    for (i, a) in suite.artifacts.iter().enumerate() {
        if let Some(on) = &a.on
            && !known(on)
        {
            out.add(format!("artifacts[{i}].on"), why(on));
        }
    }
}

/// A helper's name goes into the guests' `hosts` files.
fn is_host_name(name: &str) -> bool {
    (1..=MAX_HOST_NAME_BYTES).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && !name.ends_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Where a `boot` step may stand: once, among the tests, and followed only
/// by steps that need no login, since the live system is gone after it.
fn check_boot(out: &mut Issues, suite: &Suite) {
    for (i, step) in suite.setup.iter().enumerate() {
        if step.boot.is_some() {
            out.add(
                format!("setup[{i}].boot"),
                "belongs in `steps`, not in `setup`",
            );
        }
    }
    let Some(first) = suite.steps.iter().position(|s| s.boot.is_some()) else {
        return;
    };
    if suite.steps[first].when == Some(Family::Windows) {
        // It would be left out, and the steps after it would check the ISO.
        out.add(
            format!("steps[{first}].when"),
            "ISO targets are Linux guests; the step would never run",
        );
    }
    for (i, step) in suite.steps.iter().enumerate().skip(first + 1) {
        if step.boot.is_some() {
            out.add(
                format!("steps[{i}].boot"),
                "a suite restarts from the disk at most once",
            );
        } else if step.run.is_some()
            || step.script.is_some()
            || step.login.is_some()
            || step.open.is_some()
        {
            out.add(
                format!("steps[{i}]"),
                "after `boot: disk` the live system and its login are gone; only `serial`, \
                 `serial_matches`, `screenshot`, `shows`, `keys` and `input` steps work",
            );
        }
    }
    if !suite.artifacts.is_empty() {
        out.add(
            "artifacts",
            "are fetched after the last step, when `boot: disk` has ended the live system; \
             print such files in a step before it",
        );
    }
}

fn check_label(out: &mut Issues, path: &str, value: &str) {
    if value.trim().is_empty() {
        out.add(path, "is empty");
    } else if value.chars().count() > MAX_NAME_CHARS {
        out.add(path, format!("is longer than {MAX_NAME_CHARS} characters"));
    } else if value.chars().any(char::is_control) {
        out.add(path, "contains control characters");
    }
}

fn check_timeout(out: &mut Issues, path: &str, secs: u32) {
    if !(1..=MAX_TIMEOUT_SECS).contains(&secs) {
        out.add(
            path,
            format!("must be between 1 and {MAX_TIMEOUT_SECS} seconds"),
        );
    }
}

fn check_guest_path(out: &mut Issues, path: &str, value: &str) {
    if value.is_empty() {
        out.add(path, "is empty");
    } else if value.contains('\0') {
        out.add(path, "contains NUL");
    } else if value.len() > MAX_PATH_BYTES {
        out.add(path, format!("is longer than {MAX_PATH_BYTES} bytes"));
    }
}

fn check_env(out: &mut Issues, path: &str, env: &BTreeMap<String, EnvValue>) {
    for (name, value) in env {
        if !is_env_name(name) {
            out.add(
                format!("{path}.{name}"),
                "is not a valid environment variable name (letters, digits and `_`, not starting with a digit)",
            );
        }
        if value.value.contains('\0') {
            out.add(format!("{path}.{name}"), "contains NUL");
        }
    }
}

/// A run keeps every file with an excerpt in memory.
fn check_pictures(out: &mut Issues, suite: &Suite) {
    let mut files = HashSet::new();
    let over = (suite.pictures().into_iter())
        .find(|(_, file)| files.insert(*file) && files.len() > MAX_PICTURES);
    if let Some((path, _)) = over {
        out.add(
            path,
            format!("a suite names at most {MAX_PICTURES} different files with excerpts"),
        );
    }
}

/// The most keys one step presses.
pub const MAX_KEYS: usize = 64;

/// The fewest and the most processors of a VM.
pub const VCPUS: (u32, u32) = (1, 255);
/// The least and the most memory of a VM, in MiB.
pub const MEMORY_MIB: (u32, u32) = (64, 4 * 1024 * 1024);

/// The longest `delay_ms` of a `network` step. Programs give up long before.
pub const MAX_DELAY_MS: u32 = 10_000;

/// Checks where `network` and `power` steps stand (ADR-0042): there must be
/// a network, and nothing runs on a VM that is off. A step with `when` runs
/// on some targets only; after it, nothing is said about its VM.
fn check_faults(out: &mut Issues, suite: &Suite) {
    // `None`: nobody knows.
    let mut off: BTreeMap<Option<&str>, Option<bool>> = BTreeMap::new();
    for (list, steps) in [("setup", &suite.setup), ("steps", &suite.steps)] {
        for (i, step) in steps.iter().enumerate() {
            let path = format!("{list}[{i}]");
            if step.network.is_some() && suite.helpers.is_empty() {
                out.add(
                    format!("{path}.network"),
                    "needs `helpers`: the test network is the one between the VMs of a target",
                );
            }
            let state = off.entry(step.on.as_deref()).or_insert(Some(false));
            match (step.power, *state) {
                (Some(PowerFault::Cut), Some(true)) => {
                    out.add(format!("{path}.power"), "the VM is off already");
                }
                (Some(PowerFault::Restore), Some(false)) => {
                    out.add(format!("{path}.power"), "the VM is not off");
                }
                (None, Some(true)) if step.network.is_none() => out.add(
                    path,
                    "nothing runs here, the VM is off; `power: restore` starts it again",
                ),
                _ => {}
            }
            if let Some(power) = step.power {
                *state = step.when.is_none().then_some(power == PowerFault::Cut);
            }
        }
    }
    for (i, a) in suite.artifacts.iter().enumerate() {
        if off.get(&a.on.as_deref()) == Some(&Some(true)) {
            out.add(
                format!("artifacts[{i}]"),
                "cannot be fetched: its VM is off at the end; `power: restore` starts it again",
            );
        }
    }
}

/// What is probably not meant as it is written. Unlike the findings of
/// [`check`], a note does not stop a run.
pub fn notes(suite: &Suite) -> Vec<SpecIssue> {
    let mut out = Issues(Vec::new());
    if let Some(hint) = suite.project.as_ref().and_then(|p| tilde_hint(p.dest())) {
        out.add("project.dest", hint);
    }
    for (list, steps) in [("setup", &suite.setup), ("steps", &suite.steps)] {
        for (i, step) in steps.iter().enumerate() {
            if let Some(hint) = step.cwd.as_deref().and_then(tilde_hint) {
                out.add(format!("{list}[{i}].cwd"), hint);
            }
        }
    }
    for (i, a) in suite.artifacts.iter().enumerate() {
        if let Some(hint) = artifact_hint(suite, &a.path) {
            out.add(format!("artifacts[{i}].path"), hint);
        }
    }
    out.0
}

/// Why there may be nothing at the artifact path `path`, and the path that
/// may have been meant. `None` if it looks right.
pub fn artifact_hint(suite: &Suite, path: &str) -> Option<String> {
    tilde_hint(path).or_else(|| {
        let meant = in_project(suite, path)?;
        Some(format!(
            "a relative path starts in the home folder of the guest's account, not in the \
             project's folder, where the steps run: a file from there is {meant:?}"
        ))
    })
}

/// The path after `~/`. Only a shell knows what `~` is, and A-VM hands paths
/// to none.
fn after_tilde(path: &str) -> Option<&str> {
    let rest = path.strip_prefix('~')?;
    let inside = rest.trim_start_matches(['/', '\\']);
    match (rest.is_empty(), inside.is_empty()) {
        (false, _) if inside.len() == rest.len() => None,
        (_, true) => Some("."),
        _ => Some(inside),
    }
}

fn tilde_hint(path: &str) -> Option<String> {
    let meant = after_tilde(path)?;
    Some(format!(
        "`~` is an ordinary name here, not the home folder; a relative path starts there \
         already: write {meant:?}"
    ))
}

/// Where the guest path `path` would lie in the project's folder, if it is a
/// relative one that leads neither there nor to a folder that a step works
/// in. It starts in the home folder of the guest's account, as they do, but
/// the steps run in the project's folder, so it is easily taken for one from
/// there.
fn in_project(suite: &Suite, path: &str) -> Option<String> {
    fn parts(path: &str) -> Vec<&str> {
        path.split(['/', '\\'])
            .filter(|c| !matches!(*c, "" | "."))
            .collect()
    }
    let absolute = |path: &str| {
        path.starts_with(['/', '\\']) || parts(path).first().is_some_and(|c| c.contains(':'))
    };
    let at = parts(path);
    if absolute(path) || at.first().is_none_or(|c| *c == "..") {
        return None;
    }
    let dest = suite.project.as_ref()?.dest();
    let dest = after_tilde(dest).unwrap_or(dest);
    let steps = suite.setup.iter().chain(&suite.steps);
    let mut folders = steps
        .filter_map(|s| s.cwd.as_deref())
        .chain(std::iter::once(dest))
        .filter(|folder| !absolute(folder));
    // It is in one of them, or one of them is in it. A Windows guest does
    // not care about case.
    let same = |a: &[&str], b: &[&str]| a.iter().zip(b).all(|(a, b)| a.eq_ignore_ascii_case(b));
    if folders.any(|folder| same(&at, &parts(folder))) {
        return None;
    }
    let root = if dest.starts_with(['/', '\\']) {
        "/"
    } else {
        ""
    };
    let path = path.trim_start_matches("./").trim_start_matches(".\\");
    Some(format!("{root}{}/{path}", parts(dest).join("/")))
}

/// The shortest `timeout_secs` of a `boot` step: turning the live system
/// off alone may take 60 s.
pub const MIN_BOOT_TIMEOUT_SECS: u32 = 120;

/// Checks a step that is no command whose output counts: it passes or fails
/// by itself. Only `open` and `input` take some of a command's fields.
fn check_host_step(out: &mut Issues, path: &str, step: &Step, suite: &Suite) {
    let schema = suite.schema;
    let fields = [
        ("serial", step.serial.is_some()),
        ("serial_matches", step.serial_matches.is_some()),
        ("screenshot", step.screenshot.is_some()),
        ("keys", step.keys.is_some()),
    ];
    if schema < 2 {
        for (field, set) in fields {
            if set {
                out.add(
                    format!("{path}.{field}"),
                    "needs schema: 2 (set `schema: 2` at the top of the suite)",
                );
            }
        }
    }
    for (field, set) in [
        ("network", step.network.is_some()),
        ("power", step.power.is_some()),
        ("shows", step.shows.is_some()),
        ("login", step.login.is_some()),
        ("open", step.open.is_some()),
        ("input", step.input.is_some()),
        (
            "when_still",
            step.when_still && step.screenshot.is_some() && schema >= 2,
        ),
    ] {
        if set && schema < 4 {
            out.add(
                format!("{path}.{field}"),
                "needs schema: 4 (set `schema: 4` at the top of the suite)",
            );
        }
    }
    if let Some(NetworkFault::Slow {
        delay_ms,
        loss_percent,
    }) = step.network
        && (delay_ms > MAX_DELAY_MS || loss_percent > 99 || (delay_ms, loss_percent) == (0, 0))
    {
        out.add(
            format!("{path}.network"),
            format!(
                "`delay_ms` is at most {MAX_DELAY_MS} and `loss_percent` at most 99, and one of \
                 them is not 0; `cut` stops everything, `restore` repairs it"
            ),
        );
    }
    if step.boot.is_some() {
        if schema < 3 {
            out.add(
                format!("{path}.boot"),
                "needs schema: 3 (set `schema: 3` at the top of the suite)",
            );
        }
        if step.continue_on_failure {
            out.add(
                format!("{path}.continue_on_failure"),
                "nothing after `boot` can work when it fails",
            );
        }
        if step.timeout_secs.is_some_and(|t| t < MIN_BOOT_TIMEOUT_SECS) {
            out.add(
                format!("{path}.timeout_secs"),
                format!(
                    "a `boot` step needs at least {MIN_BOOT_TIMEOUT_SECS} s: turning the live \
                     system off alone may take 60 s"
                ),
            );
        }
    }
    let (opens, uses) = (step.open.is_some(), step.input.is_some());
    for (field, set, takers) in [
        ("shell", step.shell.is_some(), "`script` steps take it"),
        (
            "cwd",
            step.cwd.is_some() && !opens,
            "`run`, `script` and `open` steps take it",
        ),
        (
            "env",
            !step.env.is_empty() && !opens && !uses,
            "`run`, `script`, `open` and `input` steps take it",
        ),
        (
            "expect",
            step.expect.is_some(),
            "`run` and `script` steps take it; the other kinds pass or fail by themselves",
        ),
    ] {
        if set {
            out.add(format!("{path}.{field}"), format!("only {takers}"));
        }
    }
    check_when_still(out, path, step);
    if let Some(words) = &step.open {
        let bytes = check_words(out, &format!("{path}.open"), words);
        check_place(out, path, step, bytes);
    }
    if let Some(actions) = &step.input {
        check_env(out, &format!("{path}.env"), &step.env);
        let secret = |name: &str| suite.secret(step, name).map(str::to_owned);
        if let Err(wrong) = parse_step_actions(actions, &secret) {
            for (i, why) in wrong {
                out.add(format!("{path}.input[{i}]"), why);
            }
        }
    }
    if let Some(text) = &step.serial
        && text.is_empty()
    {
        out.add(format!("{path}.serial"), "is empty");
    }
    if let Some(pattern) = &step.serial_matches
        && let Err(e) = compile_pattern(pattern)
    {
        out.add(format!("{path}.serial_matches"), e);
    }
    if let Some(name) = &step.screenshot
        && (!(1..=64).contains(&name.len())
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
    {
        out.add(
            format!("{path}.screenshot"),
            "a name of 1-64 characters of A-Z, a-z, 0-9, '-' and '_'",
        );
    }
    if let Some(file) = &step.shows {
        if file.is_empty() {
            out.add(
                format!("{path}.shows"),
                "is empty; name a PNG file with an excerpt of the screen",
            );
        } else if file.contains('\0') {
            out.add(format!("{path}.shows"), "contains NUL");
        }
    }
    if let Some(keys) = &step.keys {
        if keys.is_empty() {
            out.add(format!("{path}.keys"), "is empty; name at least one key");
        } else if keys.len() > MAX_KEYS {
            out.add(format!("{path}.keys"), format!("at most {MAX_KEYS} keys"));
        }
        for (i, key) in keys.iter().enumerate() {
            if !(1..=40).contains(&key.len())
                || !key.split('-').all(|part| {
                    !part.is_empty()
                        && part
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                })
            {
                out.add(
                    format!("{path}.keys[{i}]"),
                    format!(
                        "{key:?} is not a key name; use QEMU's names such as ret, esc, tab, \
                         f2 or a, or a chord such as ctrl-alt-f2"
                    ),
                );
            }
        }
    }
    if let Some(t) = step.timeout_secs {
        check_timeout(out, &format!("{path}.timeout_secs"), t);
    }
}

fn check_when_still(out: &mut Issues, path: &str, step: &Step) {
    if step.when_still && step.keys.is_none() && step.screenshot.is_none() && step.input.is_none() {
        out.add(
            format!("{path}.when_still"),
            "goes with `keys`, `screenshot` and `input` only",
        );
    }
}

/// A program and its arguments; returns their size.
fn check_words(out: &mut Issues, path: &str, words: &[String]) -> usize {
    match words.first() {
        None => out.add(path, "is empty; give the program first"),
        Some(p) if p.is_empty() => out.add(format!("{path}[0]"), "program is empty"),
        Some(_) => {}
    }
    for (i, w) in words.iter().enumerate() {
        if w.contains('\0') {
            out.add(format!("{path}[{i}]"), "contains NUL");
        }
    }
    words.iter().map(|w| w.len() + 1).sum()
}

/// Where a command of `bytes` bytes runs, and with which environment.
fn check_place(out: &mut Issues, path: &str, step: &Step, mut bytes: usize) {
    if let Some(cwd) = &step.cwd {
        check_guest_path(out, &format!("{path}.cwd"), cwd);
        bytes += cwd.len() + 1;
    }
    check_env(out, &format!("{path}.env"), &step.env);
    bytes += step
        .env
        .iter()
        .map(|(k, v)| k.len() + v.value.len() + 2)
        .sum::<usize>();
    if bytes > MAX_COMMAND_BYTES {
        out.add(
            path,
            format!("the command is {bytes} bytes long; at most {MAX_COMMAND_BYTES} are allowed"),
        );
    }
}

fn check_step(out: &mut Issues, path: &str, step: &Step, suite: &Suite) {
    if let Some(n) = &step.name {
        check_label(out, &format!("{path}.name"), n);
    }
    let by_itself = [
        step.serial.is_some(),
        step.serial_matches.is_some(),
        step.screenshot.is_some(),
        step.keys.is_some(),
        step.shows.is_some(),
        step.boot.is_some(),
        step.network.is_some(),
        step.power.is_some(),
        step.login.is_some(),
        step.open.is_some(),
        step.input.is_some(),
    ]
    .into_iter()
    .filter(|b| *b)
    .count();
    let commands = usize::from(step.run.is_some()) + usize::from(step.script.is_some());
    if by_itself > 0 {
        if by_itself + commands > 1 {
            out.add(
                path,
                "has more than one of `run`, `script`, `serial`, `serial_matches`, \
                 `screenshot`, `shows`, `keys`, `boot`, `network`, `power`, `login`, `open` \
                 and `input`; use one",
            );
        }
        check_host_step(out, path, step, suite);
        return;
    }
    check_when_still(out, path, step);
    let mut bytes = 0usize;
    match (&step.run, &step.script) {
        (Some(_), Some(_)) => out.add(path, "has both `run` and `script`; use one"),
        (None, None) => out.add(
            path,
            "needs `run` (program and arguments) or `script`; schema 2 also has `serial`, \
             `serial_matches`, `screenshot` and `keys`, schema 3 `boot`, schema 4 `network`, \
             `power`, `login`, `open`, `input` and `shows`",
        ),
        (Some(words), None) => {
            if step.shell.is_some() {
                out.add(
                    format!("{path}.shell"),
                    "only a `script` takes a shell; `run` starts the program directly",
                );
            }
            bytes += check_words(out, &format!("{path}.run"), words);
        }
        (None, Some(script)) => {
            if script.trim().is_empty() {
                out.add(format!("{path}.script"), "is empty");
            }
            if script.contains('\0') {
                out.add(format!("{path}.script"), "contains NUL");
            }
            bytes += script.len() + 1;
            if let (Some(shell), Some(when)) = (step.shell, step.when)
                && let Some(only) = shell.only_family()
                && only != when
                // `when` is about the target, and this runs on a helper.
                && step.on.is_none()
            {
                out.add(
                    format!("{path}.shell"),
                    format!(
                        "{} runs only in {} guests, but the step is limited to {when}",
                        shell.as_str(),
                        only
                    ),
                );
            }
        }
    }
    check_place(out, path, step, bytes);
    if let Some(t) = step.timeout_secs {
        check_timeout(out, &format!("{path}.timeout_secs"), t);
    }
    if let Some(e) = &step.expect {
        check_expect(out, &format!("{path}.expect"), e);
    }
}

fn check_expect(out: &mut Issues, path: &str, e: &Expect) {
    if let Some(crate::model::ExitCodes::Any(codes)) = &e.exit_code
        && codes.is_empty()
    {
        out.add(format!("{path}.exit_code"), "the list is empty");
    }
    for (stream, o) in [("stdout", &e.stdout), ("stderr", &e.stderr)] {
        if let Some(o) = o {
            check_output(out, &format!("{path}.{stream}"), o);
        }
    }
    for (i, f) in e.files.iter().enumerate() {
        check_guest_path(out, &format!("{path}.files[{i}]"), f);
    }
}

fn check_output(out: &mut Issues, path: &str, o: &OutputExpect) {
    if o.contains.len() + o.not_contains.len() + o.matches.len() > MAX_PATTERNS {
        out.add(path, format!("at most {MAX_PATTERNS} checks per stream"));
    }
    for (kind, list) in [("contains", &o.contains), ("not_contains", &o.not_contains)] {
        for (i, s) in list.iter().enumerate() {
            if s.is_empty() {
                out.add(format!("{path}.{kind}[{i}]"), "is empty");
            }
        }
    }
    for (i, pattern) in o.matches.iter().enumerate() {
        if let Err(e) = compile_pattern(pattern) {
            out.add(format!("{path}.matches[{i}]"), e);
        }
    }
}

/// Compiles a `matches` pattern as the engine will. Patterns match bytes
/// as UTF-8 text with Unicode enabled.
pub fn compile_pattern(pattern: &str) -> Result<regex::bytes::Regex, String> {
    regex::bytes::RegexBuilder::new(pattern)
        .size_limit(REGEX_SIZE_LIMIT)
        .build()
        .map_err(|e| match e {
            regex::Error::CompiledTooBig(_) => {
                "the regular expression is too large once compiled".to_owned()
            }
            // The syntax error spans several lines with a caret; keep it.
            other => format!("not a valid regular expression: {other}"),
        })
}

/// Checks the suite against the guest families of its targets and helpers.
/// `resolve` maps a `template` to its family, or explains why the template cannot
/// be used (missing, not ready, unsupported guest OS).
pub fn check_targets<F>(suite: &Suite, mut resolve: F) -> Vec<SpecIssue>
where
    F: FnMut(&str) -> Result<Family, String>,
{
    let mut out = Issues(Vec::new());
    let cannot_run = |out: &mut Issues, path: String, step: &Step, family, whose: &str| {
        let desktop = match (&step.login, &step.open) {
            (Some(_), _) => Some("login"),
            (_, Some(_)) => Some("open"),
            _ => None,
        };
        if let Some(field) = desktop
            && family != Family::Windows
        {
            let advice = match &step.on {
                None => "; add `when: windows` to the step",
                Some(_) => "",
            };
            out.add(
                format!("{path}.{field}"),
                format!(
                    "{whose} is a {family} guest; A-VM opens desktops and starts programs on \
                     them only in Windows guests so far{advice}"
                ),
            );
        }
        if step.script.is_some()
            && let Some(shell) = step.shell
            && let Some(only) = shell.only_family()
            && only != family
        {
            let advice = match &step.on {
                None => format!("; add `when: {only}` to the step"),
                Some(_) => String::new(),
            };
            out.add(
                format!("{path}.shell"),
                format!(
                    "{whose} is a {family} guest, where {} does not run{advice}",
                    shell.as_str()
                ),
            );
        }
    };
    for (hi, helper) in suite.helpers.iter().enumerate() {
        match resolve(&helper.template) {
            Err(why) => out.add(format!("helpers[{hi}].template"), why),
            Ok(family) => {
                let whose = format!("helper {:?}", helper.name);
                for (list, steps) in [("setup", &suite.setup), ("steps", &suite.steps)] {
                    for (i, step) in steps.iter().enumerate() {
                        if step.on.as_ref() == Some(&helper.name) {
                            cannot_run(&mut out, format!("{list}[{i}]"), step, family, &whose);
                        }
                    }
                }
            }
        }
    }
    for (ti, target) in suite.targets.iter().enumerate() {
        let family = match resolve(&target.template) {
            Ok(f) => f,
            Err(why) => {
                out.add(format!("targets[{ti}].template"), why);
                continue;
            }
        };
        let mut runs_any = false;
        for (list, steps) in [("setup", &suite.setup), ("steps", &suite.steps)] {
            for (i, step) in steps.iter().enumerate() {
                if !step.applies_to(family) {
                    continue;
                }
                if list == "steps" {
                    runs_any = true;
                }
                if step.on.is_none() {
                    let whose = format!("target {:?}", target.name());
                    cannot_run(&mut out, format!("{list}[{i}]"), step, family, &whose);
                }
            }
        }
        if !runs_any {
            out.add(
                format!("targets[{ti}]"),
                format!(
                    "no step runs on target {:?} ({family} guest)",
                    target.name()
                ),
            );
        }
    }
    out.0
}
