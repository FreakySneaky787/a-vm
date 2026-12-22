// SPDX-License-Identifier: Apache-2.0

//! Judging a step's result against its `expect` (ADR-0023): exit codes,
//! output checks and guest files.

use avm_test_spec::{Expect, OutputExpect};

/// Output kept per stream for output checks, as `guest.exec` keeps it.
pub const MAX_KEPT_OUTPUT: usize = 16 << 20;

/// The output of one stream as the checks see it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Kept {
    pub bytes: Vec<u8>,
    /// More was written than [`MAX_KEPT_OUTPUT`].
    pub truncated: bool,
}

impl Kept {
    pub fn push(&mut self, data: &[u8]) {
        let room = MAX_KEPT_OUTPUT.saturating_sub(self.bytes.len());
        if data.len() > room {
            self.truncated = true;
        }
        self.bytes.extend_from_slice(&data[..data.len().min(room)]);
    }
}

/// One check of a step and how it went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assertion {
    /// What was checked, e.g. `stdout contains "ok"`.
    pub check: String,
    pub passed: bool,
    /// Why it failed, as a whole sentence; never output itself.
    pub detail: Option<String>,
}

impl Assertion {
    /// A check whose failure reads `<check>: <why>`.
    fn new(check: String, passed: bool, why: Option<String>) -> Self {
        let detail = why.map(|w| format!("{check}: {w}"));
        Assertion {
            check,
            passed,
            detail,
        }
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> bool {
    needle.is_empty() || haystack.windows(needle.len()).any(|w| w == needle)
}

/// The checks on one stream. A truncated stream fails every check, since
/// its end is unknown.
fn stream_checks(name: &str, expect: &OutputExpect, kept: &Kept, out: &mut Vec<Assertion>) {
    let truncated = || {
        Some(format!(
            "{name} was longer than {MAX_KEPT_OUTPUT} bytes; output truncated"
        ))
    };
    for s in &expect.contains {
        let check = format!("{name} contains {s:?}");
        if kept.truncated {
            out.push(Assertion::new(check, false, truncated()));
        } else {
            let ok = find(&kept.bytes, s.as_bytes());
            out.push(Assertion::new(
                check,
                ok,
                (!ok).then(|| "not found".to_owned()),
            ));
        }
    }
    for s in &expect.not_contains {
        let check = format!("{name} does not contain {s:?}");
        if kept.truncated {
            out.push(Assertion::new(check, false, truncated()));
        } else {
            let ok = !find(&kept.bytes, s.as_bytes());
            out.push(Assertion::new(check, ok, (!ok).then(|| "found".to_owned())));
        }
    }
    for p in &expect.matches {
        let check = format!("{name} matches {p:?}");
        if kept.truncated {
            out.push(Assertion::new(check, false, truncated()));
            continue;
        }
        // The validator compiled every pattern already.
        match avm_test_spec::compile_pattern(p) {
            Ok(re) => {
                let ok = re.is_match(&kept.bytes);
                out.push(Assertion::new(
                    check,
                    ok,
                    (!ok).then(|| "no match".to_owned()),
                ));
            }
            Err(e) => out.push(Assertion::new(check, false, Some(e))),
        }
    }
}

/// The exit code and output checks of a step that ended by itself.
pub fn check_output(
    expect: &Expect,
    accepted: impl Fn(i32) -> bool,
    accepted_text: &str,
    exit_code: i32,
    stdout: &Kept,
    stderr: &Kept,
) -> Vec<Assertion> {
    let ok = accepted(exit_code);
    let mut out = vec![Assertion {
        check: format!("exit code {accepted_text}"),
        passed: ok,
        detail: (!ok).then(|| format!("exit code {exit_code}, expected {accepted_text}")),
    }];
    if let Some(e) = &expect.stdout {
        stream_checks("stdout", e, stdout, &mut out);
    }
    if let Some(e) = &expect.stderr {
        stream_checks("stderr", e, stderr, &mut out);
    }
    out
}

/// The check that a guest file exists.
pub fn file_check(path: &str, exists: bool) -> Assertion {
    Assertion::new(
        format!("file {path:?} exists"),
        exists,
        (!exists).then(|| "missing".to_owned()),
    )
}

/// The message of the first failed check: `stdout contains "x": not found`.
pub fn first_failure(assertions: &[Assertion]) -> Option<String> {
    assertions
        .iter()
        .find(|a| !a.passed)
        .map(|a| a.detail.clone().unwrap_or_else(|| a.check.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept(s: &str) -> Kept {
        Kept {
            bytes: s.as_bytes().to_vec(),
            truncated: false,
        }
    }

    fn expect(contains: &[&str], not: &[&str], matches: &[&str]) -> OutputExpect {
        let v = |l: &[&str]| l.iter().map(|s| (*s).to_owned()).collect();
        OutputExpect {
            contains: v(contains),
            not_contains: v(not),
            matches: v(matches),
        }
    }

    fn run(e: &Expect, code: i32, out: &Kept, err: &Kept) -> Vec<Assertion> {
        check_output(e, |c| c == 0, "0", code, out, err)
    }

    #[test]
    fn each_output_check_passes_and_fails() {
        let e = Expect {
            stdout: Some(expect(
                &["wordcount: ok"],
                &["panic"],
                &[r"ok \(Linux \w+\)"],
            )),
            stderr: Some(expect(&[], &["error"], &[])),
            ..Expect::default()
        };
        let good = run(
            &e,
            0,
            &kept("wordcount: ok (Linux x86_64)\n"),
            &kept("warning\n"),
        );
        assert!(good.iter().all(|a| a.passed), "{good:?}");
        assert_eq!(good.len(), 5);
        assert_eq!(first_failure(&good), None);

        let bad = run(&e, 0, &kept("panic: no\n"), &kept("error: x\n"));
        let failed: Vec<_> = bad
            .iter()
            .filter(|a| !a.passed)
            .map(|a| a.check.as_str())
            .collect();
        assert_eq!(
            failed,
            [
                "stdout contains \"wordcount: ok\"",
                "stdout does not contain \"panic\"",
                "stdout matches \"ok \\\\(Linux \\\\w+\\\\)\"",
                "stderr does not contain \"error\""
            ]
        );
        assert_eq!(
            first_failure(&bad).as_deref(),
            Some("stdout contains \"wordcount: ok\": not found")
        );
    }

    #[test]
    fn exit_code_comes_first() {
        let bad = run(&Expect::default(), 4, &kept(""), &kept(""));
        assert_eq!(
            first_failure(&bad).as_deref(),
            Some("exit code 4, expected 0")
        );
    }

    #[test]
    fn truncated_output_fails_output_checks_only() {
        let mut big = Kept::default();
        big.push(&vec![b'a'; MAX_KEPT_OUTPUT - 1]);
        assert!(!big.truncated);
        big.push(b"bc");
        assert!(big.truncated && big.bytes.len() == MAX_KEPT_OUTPUT);
        let e = Expect {
            stdout: Some(expect(&["a"], &[], &[])),
            ..Expect::default()
        };
        let r = run(&e, 0, &big, &kept(""));
        assert!(r[0].passed);
        assert!(!r[1].passed && r[1].detail.as_deref().unwrap().contains("truncated"));
        // Without output checks a long output is fine.
        assert!(
            run(&Expect::default(), 0, &big, &kept(""))
                .iter()
                .all(|a| a.passed)
        );
    }

    #[test]
    fn files_are_checks_too() {
        assert!(file_check("out/x", true).passed);
        let missing = file_check("out/x", false);
        assert_eq!(
            first_failure(&[missing]).as_deref(),
            Some("file \"out/x\" exists: missing")
        );
    }
}
