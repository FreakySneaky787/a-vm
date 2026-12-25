// SPDX-License-Identifier: Apache-2.0

//! The HTML report of a run (ADR-0040): one file for the browser, without
//! scripts, that loads nothing. Everything in it that comes from a suite or
//! a guest is escaped.

use avm_domain::report::utc;
use avm_domain::{RunMode, StepResult};

use crate::history::{Flaky, RunHistory};
use crate::report::{RunReport, StepReport, TargetReport, cut_front, duration, short_id};

/// Lines of a step's log shown in the HTML report.
pub const HTML_TAIL_LINES: usize = 200;

/// The end of a log, by its path in the run's directory.
type Tail<'a> = &'a dyn Fn(&str) -> Option<String>;
/// Bytes of one log tail at most.
const HTML_TAIL_BYTES: usize = 64 << 10;

/// A picture of the run as base64 text, by its path in the run's directory.
type Picture<'a> = &'a dyn Fn(&str) -> Option<String>;
/// Bytes of the pictures in one page at most; the others are links.
pub const MAX_PICTURE_BYTES: usize = 10 << 20;

const STYLE: &str = "\
:root{color-scheme:light dark;--fg:#1c1f23;--bg:#fff;--soft:#5b636d;--line:#d9dde2;--sunk:#f4f5f7;\
--good:#1a7f37;--bad:#c62828;--warn:#9a5b00}\
@media(prefers-color-scheme:dark){:root{--fg:#e3e6ea;--bg:#16181b;--soft:#9aa3ad;--line:#33383f;\
--sunk:#1e2125;--good:#4cc26a;--bad:#ff7b72;--warn:#e0a33e}}\
body{margin:0 auto;padding:16px 24px 48px;max-width:1100px;font:13px/1.5 system-ui,'Segoe UI',\
sans-serif;color:var(--fg);background:var(--bg)}\
h1{font-size:18px}h2{font-size:15px;margin:24px 0 8px;padding-top:12px;border-top:1px solid \
var(--line)}h3{font-size:13px;margin:16px 0 4px}\
code,pre,.id{font-family:ui-monospace,'Cascadia Mono','DejaVu Sans Mono',monospace;font-size:12px}\
pre{margin:4px 0 12px;padding:8px;background:var(--sunk);overflow-x:auto;max-height:480px}\
.wide{overflow-x:auto}table{border-collapse:collapse}th,td{padding:4px 16px 4px 0;text-align:left;\
vertical-align:top;border-bottom:1px solid var(--line);font-weight:normal}thead th{color:\
var(--soft)}td.n{text-align:right;font-variant-numeric:tabular-nums}.soft{color:var(--soft)}\
figure{margin:4px 0 16px}img{max-width:100%;border:1px solid var(--line)}\
.passed,.pass{color:var(--good)}.failed,.fail,.error{color:var(--bad)}.flaky{color:var(--warn)}\
.this{font-weight:600}a{color:inherit}ul{margin:4px 0;padding-left:20px}";

/// The report as a page, with the history up to this run. `tail` returns
/// the last lines of a log by its path relative to the run directory. When
/// the page is longer than `limit` bytes, the logs' text is left out. The
/// pictures that `picture` has are in the page and do not count for `limit`.
pub fn report_html(
    report: &RunReport,
    history: &RunHistory,
    tail: &dyn Fn(&str) -> Option<String>,
    picture: &dyn Fn(&str) -> Option<String>,
    limit: usize,
) -> String {
    let (full, pictures) = page(report, history, Some(tail), picture);
    if full.len() - pictures <= limit {
        full
    } else {
        page(report, history, None, picture).0
    }
}

/// `flaky` in words, for a step of `history`.
pub(crate) fn flaky_text(f: &Flaky) -> String {
    format!(
        "flaky: passed {} of {} runs on the same files and the same template",
        f.passed,
        f.passed + f.not_passed
    )
}

/// The page, and how many bytes of it are pictures.
fn page(
    report: &RunReport,
    history: &RunHistory,
    tail: Option<Tail<'_>>,
    picture: Picture<'_>,
) -> (String, usize) {
    let state = report.state.as_str();
    let name = text(&report.suite_name);
    let mut out = format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\"/>\n\
         <meta http-equiv=\"Content-Security-Policy\" \
         content=\"default-src 'none'; style-src 'unsafe-inline'; img-src data:\"/>\n\
         <meta name=\"viewport\" content=\"width=device-width\"/>\n\
         <title>{name}: {state}</title>\n<style>{STYLE}</style>\n</head>\n<body>\n\
         <h1>{name}: <span class=\"{state}\">{state}</span></h1>\n"
    );
    let mut facts = vec![format!(
        "run <span class=\"id\">{}</span>",
        text(short_id(&report.id))
    )];
    facts.push(format!("{} UTC", utc(report.created_ms)));
    facts.extend(report.seconds.map(duration));
    facts.push(
        match report.mode {
            RunMode::Ephemeral => "new VMs from templates",
            RunMode::Persistent => "on an existing VM (not a fresh environment)",
        }
        .to_owned(),
    );
    facts.push(format!(
        "{} host, avmd {}",
        text(&report.host.os),
        text(&report.host.avmd_version)
    ));
    out.push_str(&format!("<p class=\"soft\">{}</p>\n", facts.join(" · ")));
    if let Some(e) = &report.error {
        out.push_str(&format!("<p class=\"error\">{}</p>\n", text(e)));
    }
    if tail.is_none() {
        out.push_str(
            "<p>The logs' last lines were left out, because this report became too long. \
             The logs themselves are linked.</p>\n",
        );
    }
    let mut embedded = 0;
    for t in &report.targets {
        target(&mut out, t, tail);
        pictures(&mut out, t, picture, &mut embedded);
    }
    past_runs(&mut out, report, history);
    out.push_str("</body>\n</html>\n");
    (out, embedded)
}

/// What the target's screens showed. `embedded` counts the bytes of all
/// pictures in the page.
fn pictures(out: &mut String, t: &TargetReport, picture: Picture<'_>, embedded: &mut usize) {
    if t.pictures.is_empty() {
        return;
    }
    out.push_str("<h3>Pictures</h3>\n");
    for path in &t.pictures {
        let name = text(path.rsplit('/').next().unwrap_or(path));
        let link = link(path, &name);
        let data = picture(path).filter(|d| *embedded + d.len() <= MAX_PICTURE_BYTES / 3 * 4);
        match data {
            Some(data) => {
                *embedded += data.len();
                out.push_str(&format!(
                    "<figure><figcaption>{link}</figcaption>\
                     <img src=\"data:image/png;base64,{data}\" alt=\"{name}\"/></figure>\n"
                ));
            }
            None => out.push_str(&format!(
                "<p>{link} <span class=\"soft\">is not in this page</span></p>\n"
            )),
        }
    }
}

fn target(out: &mut String, t: &TargetReport, tail: Option<Tail<'_>>) {
    let state = t.state.as_str();
    out.push_str(&format!(
        "<h2>{}: <span class=\"{state}\">{state}</span></h2>\n<p class=\"soft\">template \
         {}{}{}</p>\n",
        text(&t.name),
        codes(t.templates().iter().map(String::as_str)),
        t.seconds
            .map(|s| format!(" · {}", duration(s)))
            .unwrap_or_default(),
        match t.kept_vms().as_slice() {
            [] => String::new(),
            [vm] => format!(" · the VM {} was kept", codes([*vm])),
            vms => format!(" · the VMs {} were kept", codes(vms.iter().copied())),
        }
    ));
    if let Some(e) = &t.error {
        out.push_str(&format!("<p class=\"error\">{}</p>\n", text(e)));
    }
    if t.steps.is_empty() {
        return;
    }
    out.push_str(
        "<table>\n<thead><tr><th>Step</th><th>Result</th><th>Exit code</th><th>Time</th>\
         <th>Logs</th></tr></thead>\n<tbody>\n",
    );
    for s in &t.steps {
        let result = s.result.as_str();
        let logs: Vec<_> = [("stdout", &s.stdout_log), ("stderr", &s.stderr_log)]
            .into_iter()
            .filter_map(|(stream, log)| Some(link(log.as_deref()?, stream)))
            .collect();
        out.push_str(&format!(
            "<tr><td><span class=\"soft\">{}</span> {}</td><td class=\"{result}\">{result}</td>\
             <td class=\"n\">{}</td><td class=\"n\">{}</td><td>{}</td></tr>\n",
            text(&s.phase),
            text(&s.title()),
            s.exit_code.map(|c| c.to_string()).unwrap_or_default(),
            s.seconds.map(duration).unwrap_or_default(),
            logs.join(" ")
        ));
    }
    out.push_str("</tbody>\n</table>\n");
    for s in &t.steps {
        if matches!(s.result, StepResult::Fail | StepResult::Error) {
            problem(out, s, tail);
        }
    }
}

fn codes<'a>(names: impl IntoIterator<Item = &'a str>) -> String {
    let all: Vec<_> = names
        .into_iter()
        .map(|n| format!("<code>{}</code>", text(n)))
        .collect();
    all.join(", ")
}

/// A step that failed: why, and the end of its output.
fn problem(out: &mut String, s: &StepReport, tail: Option<Tail<'_>>) {
    let result = s.result.as_str();
    out.push_str(&format!(
        "<h3>{}: <span class=\"{result}\">{result}</span></h3>\n",
        text(&s.title())
    ));
    if let Some(f) = &s.flaky {
        out.push_str(&format!("<p class=\"flaky\">{}</p>\n", flaky_text(f)));
    }
    if let Some(m) = &s.message {
        out.push_str(&format!("<p>{}</p>\n", text(m)));
    }
    let failed: Vec<_> = s.assertions.iter().filter(|a| !a.passed).collect();
    if !failed.is_empty() {
        out.push_str("<ul>\n");
        for a in failed {
            out.push_str(&format!(
                "<li>{}</li>\n",
                text(a.detail.as_deref().unwrap_or(&a.check))
            ));
        }
        out.push_str("</ul>\n");
    }
    let Some(tail) = tail else { return };
    for (stream, log) in [("stdout", &s.stdout_log), ("stderr", &s.stderr_log)] {
        let Some(log) = log else { continue };
        let Some(lines) = tail(log) else { continue };
        let lines = cut_front(lines.trim_end(), HTML_TAIL_BYTES);
        if !lines.is_empty() {
            out.push_str(&format!(
                "<p class=\"soft\">{}, last lines</p>\n<pre>{}</pre>\n",
                link(log, stream),
                output(lines)
            ));
        }
    }
}

fn past_runs(out: &mut String, report: &RunReport, history: &RunHistory) {
    out.push_str("<h2>History</h2>\n");
    if history.runs.len() < 2 {
        out.push_str("<p class=\"soft\">This is the first run of this suite that A-VM has.</p>\n");
        return;
    }
    out.push_str(
        "<p class=\"soft\">The runs of this suite up to this one, newest first. Times are in UTC.</p>\n\
         <div class=\"wide\">\n<table>\n<thead><tr><th>Step</th>",
    );
    for r in &history.runs {
        let (class, note) = if r.id == report.id {
            (" class=\"this\"", "<br/>this run")
        } else {
            ("", "")
        };
        // `2025-12-23 20:00` over two lines.
        let when = utc(r.created_ms);
        let mut parts = when.split(' ');
        out.push_str(&format!(
            "<th{class}><span class=\"id\">{}</span><br/>{}<br/>{}{note}</th>",
            text(short_id(&r.id)),
            parts.next().unwrap_or_default(),
            parts.next().unwrap_or_default(),
        ));
    }
    out.push_str("</tr></thead>\n<tbody>\n<tr><td>run</td>");
    for r in &history.runs {
        let state = r.state.as_str();
        out.push_str(&format!("<td class=\"{state}\">{state}</td>"));
    }
    out.push_str("</tr>\n");
    for s in &history.steps {
        out.push_str(&format!(
            "<tr><td><span class=\"soft\">{} {}</span> {}{}</td>",
            text(&s.target),
            text(&s.phase),
            text(&s.name),
            s.flaky
                .map(|f| format!("<br/><span class=\"flaky\">{}</span>", flaky_text(&f)))
                .unwrap_or_default()
        ));
        for r in &s.results {
            match r {
                Some(r) => out.push_str(&format!("<td class=\"{0}\">{0}</td>", r.as_str())),
                None => out.push_str("<td></td>"),
            }
        }
        out.push_str("</tr>\n");
    }
    out.push_str("</tbody>\n</table>\n</div>\n");
}

/// A link to a file of the run, relative to its directory.
fn link(path: &str, label: &str) -> String {
    let mut href = String::with_capacity(path.len());
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
            href.push(b as char);
        } else {
            href.push_str(&format!("%{b:02X}"));
        }
    }
    format!("<a href=\"{href}\">{label}</a>")
}

/// Text on one line, safe between tags and in attributes.
fn text(s: &str) -> String {
    escape(s, false)
}

/// Output of a program: its lines stay.
fn output(s: &str) -> String {
    escape(s, true)
}

fn escape(s: &str, lines: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\n' | '\t' if lines => out.push(c),
            '\n' | '\r' | '\t' => {
                if !lines {
                    out.push(' ');
                }
            }
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::{PastRun, PastStep, run_history};
    use crate::report::tests::sample;
    use avm_domain::RunState;

    const EVIL: &str = "</pre><script>alert(1)</script>";

    fn past(id: &str, result: StepResult) -> PastRun {
        PastRun {
            id: id.into(),
            state: RunState::Failed,
            created_ms: 1_766_520_000_000,
            seconds: Some(61.0),
            steps: vec![PastStep {
                target: "a".into(),
                phase: "test".into(),
                name: "test\u{1}\nline".into(),
                result,
                input: Some("same".into()),
            }],
        }
    }

    fn history() -> RunHistory {
        run_history(
            "wc",
            None,
            vec![
                past("r1", StepResult::Fail),
                past("0123456789ab", StepResult::Pass),
                past("r3", StepResult::Pass),
            ],
        )
    }

    /// Every element is closed in its order; the text is the rest.
    fn text_of(html: &str) -> String {
        let (mut open, mut text, mut rest) = (Vec::new(), String::new(), html);
        while let Some(at) = rest.find('<') {
            text.push_str(&rest[..at]);
            text.push(' ');
            let end = at + rest[at..].find('>').expect("a tag ends");
            let tag = &rest[at + 1..end];
            rest = &rest[end + 1..];
            if let Some(name) = tag.strip_prefix('/') {
                assert_eq!(open.pop().as_deref(), Some(name), "in {tag}");
            } else if !tag.starts_with('!') && !tag.ends_with('/') {
                open.push(tag.split(' ').next().unwrap().to_owned());
            }
        }
        assert!(open.is_empty(), "{open:?}");
        text + rest
    }

    #[test]
    fn the_page_shows_the_run_and_loads_nothing() {
        let html = report_html(&sample(), &history(), &|_| None, &|_| None, usize::MAX);
        let text = text_of(&html);
        for part in [
            "wc &lt;&amp;&gt; &quot;q&quot;",
            "failed",
            "new VMs from templates",
            "the VM did not start",
            "build",
            "test line",
            "exit code 3, expected 0",
            "1.2 s",
            "2025-12-23",
        ] {
            assert!(text.contains(part), "{part} is missing");
        }
        assert!(html.starts_with("<!doctype html>"));
        assert!(html.contains("default-src 'none'; style-src 'unsafe-inline'; img-src data:\""));
        for never in ["<script", "http:", "https:", "src=", "url(", "@import"] {
            assert!(!html.contains(never), "{never}");
        }
        // The logs lie next to it.
        assert!(html.contains("href=\"logs/0-a/00-build.stdout\""));
    }

    #[test]
    fn only_steps_that_did_not_pass_show_their_output_which_stays_text() {
        let mut report = sample();
        report.targets[0].steps[1].stdout_log = Some("logs/0-a/01-a b%.stdout".into());
        let asked = std::cell::RefCell::new(Vec::new());
        let tail = |log: &str| {
            asked.borrow_mut().push(log.to_owned());
            Some(EVIL.to_owned())
        };
        let html = report_html(&report, &history(), &tail, &|_| None, usize::MAX);
        text_of(&html);
        assert_eq!(*asked.borrow(), ["logs/0-a/01-a b%.stdout"]);
        assert!(!html.contains("<script"));
        assert!(html.contains("&lt;/pre&gt;&lt;script&gt;"));
        assert!(html.contains("href=\"logs/0-a/01-a%20b%25.stdout\""));
        // Too long with it: without it.
        let short = report_html(&report, &history(), &tail, &|_| None, html.len() - 1);
        assert!(!short.contains("alert(1)"));
        assert!(short.contains("were left out"));
        text_of(&short);
    }

    #[test]
    fn the_pictures_of_a_target_are_in_the_page() {
        let mut report = sample();
        report.targets[0].pictures = ["a \"b", "big", "small", "gone"]
            .map(|n| format!("artifacts/0-a/screenshot-{n}.png"))
            .into();
        let large = "Q".repeat(MAX_PICTURE_BYTES / 3 * 4 - 8);
        let picture = |path: &str| match path {
            p if p.contains("gone") => None,
            p if p.contains("big") => Some(large.clone()),
            _ => Some("iVBORw0KGgo=".to_owned()),
        };
        let html = report_html(&report, &history(), &|_| None, &picture, usize::MAX);
        let text = text_of(&html);
        assert!(text.contains("Pictures"));
        assert!(html.contains("img-src data:"));
        // The large one does not fit next to the first; all are links.
        assert_eq!(html.matches("<img src=\"data:image/png;base64,").count(), 2);
        assert_eq!(html.matches("src=").count(), 2);
        assert!(html.contains("href=\"artifacts/0-a/screenshot-a%20%22b.png\""));
        assert!(html.contains("alt=\"screenshot-a &quot;b.png\""));
        for name in ["big", "small", "gone"] {
            assert!(text.contains(&format!("screenshot-{name}.png")), "{text}");
        }
        assert!(text.contains("is not in this page"), "{text}");

        // The size of the pictures does not cost the logs their place.
        report.targets[0].pictures.remove(0);
        report.targets[0].steps[1].stdout_log = Some("logs/0-a/01-a.stdout".into());
        let tail = |_: &str| Some("the reason".to_owned());
        let html = report_html(&report, &history(), &tail, &picture, 64 << 10);
        assert!(html.len() > MAX_PICTURE_BYTES);
        assert!(html.contains("the reason"));

        // Without any there is no heading for them.
        let html = report_html(&sample(), &history(), &tail, &picture, usize::MAX);
        assert!(!html.contains("Pictures"));
    }

    #[test]
    fn the_history_names_flaky_steps_and_this_run() {
        let html = report_html(&sample(), &history(), &|_| None, &|_| None, usize::MAX);
        let text = text_of(&html);
        assert!(text.contains("flaky: passed 2 of 3 runs"), "{text}");
        assert!(text.contains("01234567") && !text.contains("0123456789ab"));
        assert!(text.contains("this run"));
        // One run is no history.
        let alone = run_history("wc", None, vec![past("r1", StepResult::Fail)]);
        let mut report = sample();
        report.targets[0].steps[1].flaky = None;
        let text = text_of(&report_html(
            &report,
            &alone,
            &|_| None,
            &|_| None,
            usize::MAX,
        ));
        assert!(text.contains("first run"), "{text}");
        assert!(!text.contains("flaky:"));
    }
}
