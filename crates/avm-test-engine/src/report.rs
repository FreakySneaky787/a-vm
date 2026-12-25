// SPDX-License-Identifier: Apache-2.0

//! Run reports (ADR-0025, Phase 3 slice 6): `report.json` and `junit.xml`,
//! and a Markdown report for people, such as GitHub's job summary
//! (ADR-0030, Phase 4b slice 1).
//!
//! The controller fills a [`RunReport`] from its records; the writers here
//! are pure. Neither file format carries output or environment values:
//! output stays in the step logs, and secrets never reach the records. The
//! Markdown report shows the last lines of failed steps' logs, which the
//! caller hands in.

use avm_domain::{RunMode, RunState, StepResult, TargetState};
use serde::Serialize;

use crate::history::Flaky;
use crate::html::flaky_text;

/// The version of the `report.json` format.
pub const REPORT_SCHEMA: u32 = 1;

/// A finished run, as `report.json` writes it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RunReport {
    pub schema: u32,
    pub id: String,
    pub suite_name: String,
    /// `sha256:…` of the canonical suite (secrets replaced).
    pub spec_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suite_file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_dir: Option<String>,
    pub mode: RunMode,
    /// The targets ran in new VMs from their templates (ephemeral mode).
    pub environment_fresh: bool,
    pub preserve: bool,
    pub state: RunState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The client kind that started the run.
    pub client: String,
    pub created_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seconds: Option<f64>,
    pub host: HostReport,
    pub targets: Vec<TargetReport>,
}

/// Where the run ran.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HostReport {
    /// `linux` or `windows`.
    pub os: String,
    pub avmd_version: String,
}

/// One target of a run.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TargetReport {
    pub idx: u32,
    pub name: String,
    /// The template as the suite named it, and what it resolved to.
    pub template: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub template_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub template_sha512: Option<String>,
    pub state: TargetState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vm_name: Option<String>,
    pub vm_preserved: bool,
    /// Its further VMs (ADR-0041); what they are made of is in the
    /// environment.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub helpers: Vec<HelperReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seconds: Option<f64>,
    /// What the target ran on: runtime, accelerator, firmware, VM size.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub environment: Option<serde_json::Value>,
    pub steps: Vec<StepReport>,
    /// The pictures of its screens, relative to the run directory, in the
    /// order they were made.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pictures: Vec<String>,
    /// What else is among its artifacts, relative to the run directory: the
    /// files and folders from the guest in the order of the suite, then
    /// A-VM's own, such as the serial log.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<String>,
}

/// A further VM of a target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HelperReport {
    pub name: String,
    pub template: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vm_name: Option<String>,
}

/// One step of a target.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StepReport {
    pub idx: u32,
    /// `setup` or `test`.
    pub phase: String,
    pub name: String,
    /// The helper it ran on; absent for the target's own VM.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on: Option<String>,
    pub result: StepResult,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seconds: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    pub assertions: Vec<AssertionReport>,
    /// The step passed and did not pass on the same input (ADR-0040).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flaky: Option<Flaky>,
    /// The step's logs, relative to the run directory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stdout_log: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stderr_log: Option<String>,
}

impl StepReport {
    /// The step's name and where it ran, for people.
    pub(crate) fn title(&self) -> String {
        match &self.on {
            Some(on) => format!("{} (on {on})", self.name),
            None => self.name.clone(),
        }
    }
}

impl TargetReport {
    /// The templates of all its VMs, the target's own first.
    pub(crate) fn templates(&self) -> Vec<String> {
        let helpers = self.helpers.iter();
        std::iter::once(self.template.clone())
            .chain(helpers.map(|h| format!("{} ({})", h.template, h.name)))
            .collect()
    }

    /// The VMs that were kept for inspection.
    pub(crate) fn kept_vms(&self) -> Vec<&str> {
        let all = self.vm_name.iter();
        all.chain(self.helpers.iter().filter_map(|h| h.vm_name.as_ref()))
            .filter(|_| self.vm_preserved)
            .map(String::as_str)
            .collect()
    }
}

/// One check of a step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AssertionReport {
    pub check: String,
    pub passed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// `report.json`.
pub fn report_json(report: &RunReport) -> String {
    let mut s = serde_json::to_string_pretty(report).expect("a report always serializes");
    s.push('\n');
    s
}

/// `junit.xml`: one `testsuite` per target, one `testcase` per step.
///
/// FAIL is a `failure`, ERROR an `error`, SKIPPED and CANCELLED are
/// `skipped`. A target that ended in ERROR without a step in ERROR (its VM
/// did not start, say) gets an extra test case `(target)` with the error,
/// so that no target error is lost in CI.
pub fn junit_xml(report: &RunReport) -> String {
    let mut suites = String::new();
    let (mut tests, mut failures, mut errors) = (0usize, 0usize, 0usize);
    for t in &report.targets {
        let mut cases = String::new();
        let (mut t_failures, mut t_errors, mut t_skipped) = (0usize, 0usize, 0usize);
        let classname = format!("{}.{}", report.suite_name, t.name);
        for step in &t.steps {
            let name = format!("[{}] {}", step.phase, step.title());
            let mut body = String::new();
            let message = step.message.as_deref().unwrap_or("");
            match step.result {
                StepResult::Pass => {}
                StepResult::Fail => {
                    t_failures += 1;
                    body.push_str(&element("failure", message, &failure_text(step)));
                }
                StepResult::Error => {
                    t_errors += 1;
                    body.push_str(&element("error", message, &failure_text(step)));
                }
                StepResult::Skipped | StepResult::Cancelled => {
                    t_skipped += 1;
                    let why = if message.is_empty() {
                        step.result.as_str()
                    } else {
                        message
                    };
                    body.push_str(&element("skipped", why, ""));
                }
            }
            cases.push_str(&testcase(&name, &classname, step.seconds, &body));
        }
        let mut count = t.steps.len();
        let step_error = t.steps.iter().any(|s| s.result == StepResult::Error);
        if t.state == TargetState::Error && !step_error {
            let why = t.error.as_deref().unwrap_or("the target ended in error");
            t_errors += 1;
            count += 1;
            cases.push_str(&testcase(
                "(target)",
                &classname,
                None,
                &element("error", why, ""),
            ));
        }
        let mut props = String::new();
        for (name, value) in [
            ("template", Some(t.template.as_str())),
            ("template_id", t.template_id.as_deref()),
            ("template_sha512", t.template_sha512.as_deref()),
            ("state", Some(t.state.as_str())),
            ("run_id", Some(report.id.as_str())),
            ("spec_hash", Some(report.spec_hash.as_str())),
        ] {
            if let Some(v) = value {
                props.push_str(&format!(
                    "      <property name=\"{}\" value=\"{}\"/>\n",
                    attr(name),
                    attr(v)
                ));
            }
        }
        suites.push_str(&format!(
            "  <testsuite name=\"{}\" tests=\"{count}\" failures=\"{t_failures}\" \
             errors=\"{t_errors}\" skipped=\"{t_skipped}\"{}>\n    <properties>\n{props}    \
             </properties>\n{cases}  </testsuite>\n",
            attr(&t.name),
            time_attr(t.seconds),
        ));
        tests += count;
        failures += t_failures;
        errors += t_errors;
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<testsuites name=\"{}\" tests=\"{tests}\" \
         failures=\"{failures}\" errors=\"{errors}\"{}>\n{suites}</testsuites>\n",
        attr(&report.suite_name),
        time_attr(report.seconds),
    )
}

/// Lines of a failed step's log shown in the Markdown report.
pub const MARKDOWN_TAIL_LINES: usize = 20;
/// Bytes of one log tail at most.
const MARKDOWN_TAIL_BYTES: usize = 4096;

/// A Markdown report of a run, at most `limit` bytes: a table of targets,
/// each target's steps, and for every failed or errored step its message,
/// its failed checks and the last lines of its logs. `tail` returns the
/// last lines of a log by its path relative to the run directory.
///
/// Results are written as words next to a symbol, never as a symbol alone.
/// When the report does not fit, the log tails go first; if it still does
/// not fit, it is cut and says so.
pub fn report_markdown(
    report: &RunReport,
    tail: &dyn Fn(&str) -> Option<String>,
    limit: usize,
) -> String {
    let full = markdown(report, Some(tail));
    if full.len() <= limit {
        return full;
    }
    let short = markdown(report, None);
    if short.len() <= limit {
        return short;
    }
    let note = "\n\n_The report was cut to fit; see `report.json` in the run's artifact._\n";
    let mut end = limit.saturating_sub(note.len());
    while end > 0 && !short.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{note}", &short[..end])
}

/// The last lines of a log, by its path relative to the run directory.
type Tail<'a> = &'a dyn Fn(&str) -> Option<String>;

fn markdown(report: &RunReport, tail: Option<Tail<'_>>) -> String {
    let mut out = format!(
        "## {} {}: {}\n\n",
        badge(report.state.as_str()),
        md_text(&report.suite_name),
        report.state.as_str()
    );
    let mut facts = vec![format!("run `{}`", short_id(&report.id))];
    if let Some(s) = report.seconds {
        facts.push(duration(s));
    }
    facts.push(match report.mode {
        RunMode::Ephemeral => "new VMs from templates".to_owned(),
        RunMode::Persistent => "on an existing VM (not a fresh environment)".to_owned(),
    });
    facts.push(format!(
        "{} host, avmd {}",
        md_text(&report.host.os),
        md_text(&report.host.avmd_version)
    ));
    out.push_str(&facts.join(" · "));
    out.push_str("\n\n");
    if let Some(e) = &report.error {
        out.push_str(&format!("**Error:** {}\n\n", md_text(e)));
    }

    out.push_str("| Target | Template | Result | Steps | Time |\n|---|---|---|---|---|\n");
    for t in &report.targets {
        out.push_str(&format!(
            "| {} | {} | {} {} | {} | {} |\n",
            md_text(&t.name),
            t.templates()
                .iter()
                .map(|t| md_code(t))
                .collect::<Vec<_>>()
                .join(", "),
            badge(t.state.as_str()),
            t.state.as_str(),
            step_counts(&t.steps),
            t.seconds.map(duration).unwrap_or_default()
        ));
    }

    for t in &report.targets {
        out.push_str(&format!(
            "\n### {} {}: {}\n\n",
            badge(t.state.as_str()),
            md_text(&t.name),
            t.state.as_str()
        ));
        if let Some(e) = &t.error {
            out.push_str(&format!("**Error:** {}\n\n", md_text(e)));
        }
        let kept: Vec<_> = t.kept_vms().into_iter().map(md_code).collect();
        if !kept.is_empty() {
            out.push_str(&format!(
                "The {} {} for inspection.\n\n",
                if kept.len() == 1 { "VM" } else { "VMs" },
                match kept.as_slice() {
                    [one] => format!("{one} was kept"),
                    many => format!("{} were kept", many.join(", ")),
                }
            ));
        }
        if !t.steps.is_empty() {
            out.push_str(
                "<details><summary>Steps</summary>\n\n| # | Step | Result | Exit code | Time |\n\
                 |---|---|---|---|---|\n",
            );
            for s in &t.steps {
                out.push_str(&format!(
                    "| {} | {} {} | {} {} | {} | {} |\n",
                    s.idx,
                    md_text(&s.phase),
                    md_text(&s.title()),
                    badge(s.result.as_str()),
                    s.result.as_str(),
                    s.exit_code.map(|c| c.to_string()).unwrap_or_default(),
                    s.seconds.map(duration).unwrap_or_default()
                ));
            }
            out.push_str("\n</details>\n");
        }
        for s in t
            .steps
            .iter()
            .filter(|s| matches!(s.result, StepResult::Fail | StepResult::Error))
        {
            out.push_str(&format!(
                "\n#### {} [{}] {}: {}\n\n",
                badge(s.result.as_str()),
                md_text(&s.phase),
                md_text(&s.title()),
                s.result.as_str()
            ));
            if let Some(f) = &s.flaky {
                out.push_str(&format!("**{}**\n\n", md_text(&flaky_text(f))));
            }
            if let Some(m) = &s.message {
                out.push_str(&format!("{}\n\n", md_text(m)));
            }
            for a in s.assertions.iter().filter(|a| !a.passed) {
                out.push_str(&format!(
                    "- failed check: {}\n",
                    md_text(a.detail.as_deref().unwrap_or(&a.check))
                ));
            }
            if s.assertions.iter().any(|a| !a.passed) {
                out.push('\n');
            }
            let Some(tail) = tail else { continue };
            for (stream, log) in [("stdout", &s.stdout_log), ("stderr", &s.stderr_log)] {
                let Some(log) = log else { continue };
                let Some(text) = tail(log) else { continue };
                let text = cut_front(text.trim_end(), MARKDOWN_TAIL_BYTES);
                if text.is_empty() {
                    continue;
                }
                out.push_str(&format!(
                    "{stream}, last lines ({}):\n\n{}\n\n",
                    md_code(log),
                    fenced(text)
                ));
            }
        }
    }
    out
}

/// A symbol for a state or result; always written next to its word.
fn badge(state: &str) -> &'static str {
    match state {
        "passed" | "pass" => "✅",
        "failed" | "fail" => "❌",
        "error" => "⚠️",
        "cancelled" => "⏹️",
        "skipped" => "⏭️",
        _ => "⏳",
    }
}

fn step_counts(steps: &[StepReport]) -> String {
    let mut parts = Vec::new();
    for (result, word) in [
        (StepResult::Pass, "passed"),
        (StepResult::Fail, "failed"),
        (StepResult::Error, "error"),
        (StepResult::Skipped, "skipped"),
        (StepResult::Cancelled, "cancelled"),
    ] {
        let n = steps.iter().filter(|s| s.result == result).count();
        if n > 0 {
            parts.push(format!("{n} {word}"));
        }
    }
    if parts.is_empty() {
        "none".into()
    } else {
        parts.join(", ")
    }
}

pub(crate) fn short_id(id: &str) -> &str {
    let mut end = id.len().min(8);
    while !id.is_char_boundary(end) {
        end -= 1;
    }
    &id[..end]
}

pub(crate) fn duration(s: f64) -> String {
    if !s.is_finite() || s < 0.0 {
        String::new()
    } else if s < 60.0 {
        format!("{s:.1} s")
    } else {
        let whole = s.round() as u64;
        format!("{} min {} s", whole / 60, whole % 60)
    }
}

/// Text from a suite or a guest, made inert in Markdown: no HTML, links,
/// emphasis or line breaks.
fn md_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\\' | '`' | '*' | '_' | '[' | ']' | '#' | '|' | '~' | '!' => {
                out.push('\\');
                out.push(c);
            }
            '\n' | '\r' | '\t' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Inline code; the delimiter is longer than any backtick run inside.
fn md_code(s: &str) -> String {
    let s: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .replace('|', "\\|");
    let ticks = "`".repeat(longest_run(&s, '`') + 1);
    let pad = if s.starts_with('`') || s.ends_with('`') {
        " "
    } else {
        ""
    };
    format!("{ticks}{pad}{s}{pad}{ticks}")
}

/// A fenced code block that its content cannot close.
fn fenced(s: &str) -> String {
    let s: String = s
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect();
    let fence = "`".repeat((longest_run(&s, '`') + 1).max(3));
    format!("{fence}text\n{s}\n{fence}")
}

fn longest_run(s: &str, c: char) -> usize {
    let (mut best, mut cur) = (0, 0);
    for x in s.chars() {
        if x == c {
            cur += 1;
            best = best.max(cur);
        } else {
            cur = 0;
        }
    }
    best
}

/// The last `max` bytes of `s`, starting at a line if possible.
pub(crate) fn cut_front(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut start = s.len() - max;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    let rest = &s[start..];
    match rest.find('\n') {
        Some(i) if i + 1 < rest.len() => &rest[i + 1..],
        _ => rest,
    }
}

fn testcase(name: &str, classname: &str, seconds: Option<f64>, body: &str) -> String {
    if body.is_empty() {
        format!(
            "    <testcase name=\"{}\" classname=\"{}\"{}/>\n",
            attr(name),
            attr(classname),
            time_attr(seconds)
        )
    } else {
        format!(
            "    <testcase name=\"{}\" classname=\"{}\"{}>\n{body}    </testcase>\n",
            attr(name),
            attr(classname),
            time_attr(seconds)
        )
    }
}

fn element(tag: &str, message: &str, text: &str) -> String {
    if text.is_empty() {
        format!("      <{tag} message=\"{}\"/>\n", attr(message))
    } else {
        format!(
            "      <{tag} message=\"{}\">{}</{tag}>\n",
            attr(message),
            escape_text(text)
        )
    }
}

/// The failed checks of a step, one per line.
fn failure_text(step: &StepReport) -> String {
    let mut lines: Vec<String> = step
        .assertions
        .iter()
        .filter(|a| !a.passed)
        .map(|a| a.detail.clone().unwrap_or_else(|| a.check.clone()))
        .collect();
    if let Some(log) = &step.stdout_log {
        lines.push(format!("stdout: {log}"));
    }
    if let Some(log) = &step.stderr_log {
        lines.push(format!("stderr: {log}"));
    }
    lines.join("\n")
}

/// Seconds with millisecond precision, as JUnit tools expect.
fn time_attr(seconds: Option<f64>) -> String {
    match seconds {
        Some(s) if s.is_finite() && s >= 0.0 => format!(" time=\"{s:.3}\""),
        _ => String::new(),
    }
}

/// Characters XML 1.0 allows.
fn allowed(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r')
        || ('\u{20}'..='\u{D7FF}').contains(&c)
        || ('\u{E000}'..='\u{FFFD}').contains(&c)
        || ('\u{10000}'..='\u{10FFFF}').contains(&c)
}

/// Escapes text content; characters XML cannot hold are dropped.
fn escape_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars().filter(|c| allowed(*c)) {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\r' => out.push_str("&#13;"),
            c => out.push(c),
        }
    }
    out
}

/// Escapes an attribute value; line breaks and tabs are kept as character
/// references, which attribute normalization would otherwise turn into
/// spaces.
fn attr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars().filter(|c| allowed(*c)) {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\n' => out.push_str("&#10;"),
            '\r' => out.push_str("&#13;"),
            '\t' => out.push_str("&#9;"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn sample() -> RunReport {
        let step = |idx, name: &str, result, message: Option<&str>| StepReport {
            idx,
            phase: "test".into(),
            name: name.into(),
            result,
            exit_code: Some(0),
            seconds: Some(1.25),
            message: message.map(Into::into),
            assertions: vec![AssertionReport {
                check: "exit code 0".into(),
                passed: result != StepResult::Fail,
                detail: Some("exit code 3, expected 0".into()),
            }],
            on: None,
            flaky: (result == StepResult::Fail).then_some(Flaky {
                passed: 2,
                not_passed: 1,
            }),
            stdout_log: Some("logs/0-a/00-build.stdout".into()),
            stderr_log: None,
        };
        let target = |idx, name: &str, state, steps, error: Option<&str>| TargetReport {
            idx,
            name: name.into(),
            template: "deb".into(),
            template_id: Some("t1".into()),
            template_sha512: Some("a".repeat(128)),
            state,
            error: error.map(Into::into),
            vm_name: None,
            vm_preserved: false,
            helpers: Vec::new(),
            started_ms: Some(1),
            finished_ms: Some(2),
            seconds: Some(12.5),
            environment: Some(serde_json::json!({"accelerator": "whpx"})),
            steps,
            pictures: Vec::new(),
            artifacts: Vec::new(),
        };
        RunReport {
            schema: REPORT_SCHEMA,
            id: "r1".into(),
            suite_name: "wc <&> \"q\"".into(),
            spec_hash: format!("sha256:{}", "0".repeat(64)),
            suite_file: None,
            project_dir: None,
            mode: RunMode::Ephemeral,
            environment_fresh: true,
            preserve: false,
            state: RunState::Failed,
            error: None,
            client: "cli".into(),
            created_ms: 0,
            started_ms: Some(1),
            finished_ms: Some(3),
            seconds: Some(20.0),
            host: HostReport {
                os: "windows".into(),
                avmd_version: "0.0.1".into(),
            },
            targets: vec![
                target(
                    0,
                    "a",
                    TargetState::Failed,
                    vec![
                        step(0, "build", StepResult::Pass, None),
                        step(1, "test\u{1}\nline", StepResult::Fail, Some("exit code 3")),
                        step(2, "later", StepResult::Skipped, None),
                    ],
                    None,
                ),
                target(
                    1,
                    "b",
                    TargetState::Error,
                    vec![step(0, "build", StepResult::Cancelled, Some("cancelled"))],
                    Some("the VM did not start"),
                ),
            ],
        }
    }

    #[test]
    fn junit_counts_and_escapes() {
        let xml = junit_xml(&sample());
        assert!(xml.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n"));
        assert!(xml.contains(
            "<testsuites name=\"wc &lt;&amp;&gt; &quot;q&quot;\" tests=\"5\" failures=\"1\" \
             errors=\"1\" time=\"20.000\">"
        ));
        assert!(xml.contains(
            "<testsuite name=\"a\" tests=\"3\" failures=\"1\" errors=\"0\" skipped=\"1\" \
             time=\"12.500\">"
        ));
        assert!(xml.contains(
            "<testsuite name=\"b\" tests=\"2\" failures=\"0\" errors=\"1\" skipped=\"1\""
        ));
        // The control character is gone, the line break kept as a reference.
        assert!(xml.contains("name=\"[test] test&#10;line\""), "{xml}");
        assert!(!xml.contains('\u{1}'));
        assert!(xml.contains("<failure message=\"exit code 3\">exit code 3, expected 0\nstdout: logs/0-a/00-build.stdout</failure>"));
        assert!(xml.contains("<skipped message=\"skipped\"/>"));
        assert!(xml.contains("<skipped message=\"cancelled\"/>"));
        assert!(xml.contains(
            "<testcase name=\"(target)\" classname=\"wc &lt;&amp;&gt; &quot;q&quot;.b\">\n      \
             <error message=\"the VM did not start\"/>"
        ));
        assert!(xml.contains("<property name=\"template_id\" value=\"t1\"/>"));
    }

    #[test]
    fn escaping_rules() {
        assert_eq!(
            attr("a\"b'c<&>\t\r\n"),
            "a&quot;b&apos;c&lt;&amp;&gt;&#9;&#13;&#10;"
        );
        assert_eq!(escape_text("x\u{0}\u{1b}y<\r"), "xy&lt;&#13;");
        assert_eq!(escape_text("\u{FFFE}ok\u{1F600}"), "ok\u{1F600}");
        assert_eq!(time_attr(Some(f64::NAN)), "");
        assert_eq!(time_attr(Some(0.0004)), " time=\"0.000\"");
    }

    #[test]
    fn json_report_has_its_schema_and_states() {
        let json: serde_json::Value = serde_json::from_str(&report_json(&sample())).unwrap();
        assert_eq!(json["schema"], 1);
        assert_eq!(json["mode"], "ephemeral");
        assert_eq!(json["environment_fresh"], true);
        assert_eq!(json["state"], "failed");
        assert_eq!(json["targets"][0]["steps"][1]["result"], "fail");
        assert_eq!(json["targets"][1]["environment"]["accelerator"], "whpx");
        assert!(json.get("error").is_none());
    }

    fn tails(path: &str) -> Option<String> {
        (path == "logs/0-a/00-build.stdout")
            .then(|| "early\n```\nerror: wc failed <b>\n".to_owned())
    }

    #[test]
    fn markdown_shows_targets_steps_and_failures() {
        let md = report_markdown(&sample(), &tails, 1 << 20);
        // Words next to symbols, special characters inert.
        assert!(
            md.starts_with("## ❌ wc &lt;&amp;&gt; \"q\": failed\n"),
            "{md}"
        );
        assert!(md.contains("run `r1` · 20.0 s · new VMs from templates · windows host"));
        assert!(md.contains("| a | `deb` | ❌ failed | 1 passed, 1 failed, 1 skipped | 12.5 s |"));
        assert!(md.contains("| b | `deb` | ⚠️ error | 1 cancelled | 12.5 s |"));
        assert!(md.contains("### ⚠️ b: error\n\n**Error:** the VM did not start"));
        // The failed step: message, failed check, log tail in a fence
        // that the log's own backticks cannot close.
        assert!(
            md.contains(
                "#### ❌ [test] test line: fail\n\n**flaky: passed 2 of 3 runs on the same files \
                 and the same template**\n\nexit code 3\n\n"
            ),
            "{md}"
        );
        assert!(md.contains("- failed check: exit code 3, expected 0\n"));
        assert!(
            md.contains("````text\nearly\n```\nerror: wc failed <b>\n````"),
            "{md}"
        );
        assert!(!md.contains('\u{1}'));
        // Passed and skipped steps get no failure section.
        assert!(!md.contains("#### ✅"));
        assert!(!md.contains("#### ⏭️"));
    }

    #[test]
    fn markdown_fits_its_limit() {
        let full = report_markdown(&sample(), &tails, 1 << 20);
        // Without room for the tails, they are left out first.
        let short = report_markdown(&sample(), &tails, full.len() - 1);
        assert!(short.len() < full.len());
        assert!(!short.contains("last lines"));
        assert!(short.contains("- failed check:"));
        // Smaller still: cut, and it says so.
        let cut = report_markdown(&sample(), &tails, 300);
        assert!(cut.len() <= 300, "{}", cut.len());
        assert!(cut.ends_with("see `report.json` in the run's artifact._\n"));
    }

    #[test]
    fn markdown_states_and_helpers() {
        let mut r = sample();
        r.state = RunState::Passed;
        r.mode = RunMode::Persistent;
        r.error = Some("x|y\nz".into());
        r.targets.truncate(1);
        r.targets[0].state = TargetState::Passed;
        r.targets[0].steps = vec![];
        r.targets[0].vm_preserved = true;
        r.targets[0].vm_name = Some("keep-me".into());
        let md = report_markdown(&r, &|_| None, 1 << 20);
        assert!(md.contains(": passed\n"));
        assert!(md.contains("on an existing VM (not a fresh environment)"));
        assert!(md.contains("**Error:** x\\|y z"));
        assert!(md.contains("| a | `deb` | ✅ passed | none | 12.5 s |"));
        assert!(md.contains("The VM `keep-me` was kept for inspection."));
        assert!(!md.contains("<details>"));
        for state in RunState::ALL {
            assert!(!badge(state.as_str()).is_empty());
        }
        assert_eq!(badge("cancelled"), "⏹️");
        assert_eq!(duration(75.4), "1 min 15 s");
        assert_eq!(duration(f64::NAN), "");
        assert_eq!(md_code("a`b"), "``a`b``");
        assert_eq!(md_code("`x"), "`` `x ``");
        assert_eq!(cut_front("one\ntwo\nthree", 8), "three");
        assert_eq!(cut_front("ab", 8), "ab");
        assert_eq!(short_id("ä€"), "ä€");
    }

    #[test]
    fn every_report_names_the_vm_of_a_step() {
        let mut r = sample();
        r.targets.truncate(1);
        let t = &mut r.targets[0];
        t.vm_preserved = true;
        t.vm_name = Some("run-1-a".into());
        t.helpers = vec![HelperReport {
            name: "server".into(),
            template: "win".into(),
            vm_name: Some("run-1-a-server".into()),
        }];
        for s in &mut t.steps {
            s.name = "go".into();
            s.on = Some("server".into());
        }
        let md = report_markdown(&r, &|_| None, 1 << 20);
        assert!(md.contains("| a | `deb`, `win (server)` |"), "{md}");
        assert!(
            md.contains("The VMs `run-1-a`, `run-1-a-server` were kept for inspection."),
            "{md}"
        );
        assert!(md.contains("go (on server)"), "{md}");
        assert!(junit_xml(&r).contains("] go (on server)\""));
        let json: serde_json::Value = serde_json::from_str(&report_json(&r)).unwrap();
        assert_eq!(json["targets"][0]["helpers"][0]["template"], "win");
        assert_eq!(json["targets"][0]["steps"][0]["on"], "server");
        let history = crate::RunHistory {
            suite_name: "t".into(),
            suite_file: None,
            runs: Vec::new(),
            steps: Vec::new(),
        };
        let html = crate::report_html(&r, &history, &|_| None, &|_| None, 1 << 20);
        for part in [
            "<code>win (server)</code>",
            "go (on server)",
            "<code>run-1-a-server</code>",
        ] {
            assert!(html.contains(part), "{part} not in {html}");
        }
    }

    /// Writes the sample's `junit.xml` for `scripts/check-junit.py`.
    #[test]
    #[ignore = "needs AVM_TEST_PYTHON with the xmlschema package"]
    fn junit_validates_against_the_pinned_xsd() {
        let python = std::env::var("AVM_TEST_PYTHON").expect("set AVM_TEST_PYTHON");
        let dir = std::env::temp_dir().join(format!("avm-junit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("junit.xml");
        std::fs::write(&file, junit_xml(&sample())).unwrap();
        let script =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/check-junit.py");
        let out = std::process::Command::new(python)
            .arg(script)
            .arg(&file)
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            out.status.success(),
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
