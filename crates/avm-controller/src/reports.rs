// SPDX-License-Identifier: Apache-2.0

//! Run reports and run deletion (ADR-0025, Phase 3 slice 6), and the
//! history of a suite's runs (ADR-0040).
//!
//! When a run ends (or is recovered after a crash) the controller writes
//! `runs/<id>/report.json` and `runs/<id>/junit.xml` from its records. The
//! records never hold secrets or output, so neither can those reports.
//! `runs/<id>/report.html` also shows the ends of the logs next to it.

use std::path::{Path, PathBuf};

use avm_domain::png::is_whole_png;
use avm_domain::{ClientKind, RunMode};
use avm_guest::encoding::base64_encode;
use avm_storage::{RunRecord, RunTargetRecord};
use avm_test_engine::{
    AssertionReport, HTML_TAIL_LINES, HelperReport, HostReport, MARKDOWN_TAIL_LINES,
    MAX_PICTURE_BYTES, PastRun, PastStep, REPORT_SCHEMA, RunHistory, RunReport, StepReport,
    TargetReport, junit_xml, report_html, report_json, report_markdown, run_history,
};

use crate::Caller;
use crate::engine::step_view;
use crate::runs::safe_component;
use crate::{Controller, ControllerError, Result};

/// The default size limit of a Markdown report: GitHub takes 1 MiB per
/// step summary.
pub const DEFAULT_REPORT_BYTES: usize = 1_000_000;
/// The smallest limit a caller may ask for.
const MIN_REPORT_BYTES: usize = 1024;

/// The most a `report.html` in a run's directory takes, without pictures.
const MAX_HTML_FILE_BYTES: usize = 16 << 20;

/// How many runs a history shows, unless asked for others.
pub const DEFAULT_HISTORY_RUNS: u32 = 20;
pub const MAX_HISTORY_RUNS: u32 = 100;

/// The report files of a run, inside its directory.
pub const REPORT_HTML: &str = "report.html";
pub const REPORT_JSON: &str = "report.json";
pub const JUNIT_XML: &str = "junit.xml";

fn seconds(start: Option<i64>, end: Option<i64>) -> Option<f64> {
    match (start, end) {
        (Some(s), Some(e)) if e >= s => Some((e - s) as f64 / 1000.0),
        _ => None,
    }
}

/// `logs/<idx>-<target>/<nn>-<step>.<stream>` if the file exists.
fn log_path(dir: &Path, target_dir: &str, step: u32, name: &str, stream: &str) -> Option<String> {
    let rel = format!(
        "logs/{target_dir}/{step:02}-{}.{stream}",
        safe_component(name)
    );
    dir.join(&rel).is_file().then_some(rel)
}

/// The version of the `avmd` that wrote the run's report when it ended. The
/// records do not have it, and after an upgrade it is not this one's.
fn version_at_the_end(dir: &Path) -> Option<String> {
    let saved = std::fs::read(dir.join(REPORT_JSON)).ok()?;
    let saved: serde_json::Value = serde_json::from_slice(&saved).ok()?;
    saved["host"]["avmd_version"].as_str().map(str::to_owned)
}

/// Writes `data` to `path` through a temporary file, so a reader never sees
/// half a report.
fn write_atomic(path: &Path, data: &str) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, data)?;
    std::fs::rename(&tmp, path)
}

/// Reads the last `lines` lines of a run's logs. Only of its own: the paths
/// come from `run_report`, which builds them under `logs/`.
fn log_tail(dir: &Path, lines: usize) -> impl Fn(&str) -> Option<String> {
    let dir = dir.to_path_buf();
    move |rel| {
        if !rel.starts_with("logs/") || rel.contains("..") {
            return None;
        }
        match crate::diagnostics::tail(&dir.join(rel), lines) {
            Ok(Some((lines, _))) => Some(lines.join("\n")),
            _ => None,
        }
    }
}

/// Where the logs and artifacts of a target are, below those of its run.
pub(crate) fn target_dir(idx: u32, name: &str) -> String {
    format!("{idx}-{}", safe_component(name))
}

/// Whether this is the name of a picture that a step made. What the suite
/// brought back from the guest has a number in front.
fn is_picture(name: &str) -> bool {
    name.starts_with("screenshot-") && name.ends_with(".png")
}

/// What is among the artifacts of a target besides the pictures, relative to
/// the run's directory: what came from the guest in the order of the suite,
/// then the rest.
fn artifacts(dir: &Path, target_dir: &str) -> Vec<String> {
    let files = std::fs::read_dir(dir.join("artifacts").join(target_dir));
    let mut found: Vec<_> = files
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|f| f.file_name().into_string().ok())
        .filter(|name| !is_picture(name))
        .map(|name| {
            let number = name.split('-').next().and_then(|n| n.parse().ok());
            (number.unwrap_or(u32::MAX), name)
        })
        .collect();
    found.sort();
    let path = |(_, name)| format!("artifacts/{target_dir}/{name}");
    found.into_iter().map(path).collect()
}

/// The pictures that the steps of a target made, relative to the run's
/// directory, the oldest first.
pub(crate) fn pictures(dir: &Path, target_dir: &str) -> Vec<String> {
    let files = std::fs::read_dir(dir.join("artifacts").join(target_dir));
    let mut found: Vec<_> = files
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|f| {
            let name = f.file_name().into_string().ok()?;
            let meta = f.metadata().ok();
            let meta = meta.filter(|m| is_picture(&name) && m.is_file())?;
            Some((meta.modified().ok(), name))
        })
        .collect();
    found.sort();
    let path = |(_, name)| format!("artifacts/{target_dir}/{name}");
    found.into_iter().map(path).collect()
}

/// Reads the pictures that [`pictures`] found, as base64 text. One that is
/// too large for the page, or cut off, stays a link.
fn picture_text(dir: &Path) -> impl Fn(&str) -> Option<String> {
    let dir = dir.to_path_buf();
    move |rel| {
        let path = dir.join(rel);
        let size = std::fs::metadata(&path).ok()?.len();
        if size > MAX_PICTURE_BYTES as u64 {
            return None;
        }
        let png = std::fs::read(&path).ok()?;
        is_whole_png(&png).then(|| base64_encode(&png))
    }
}

/// Everything that the results of a target depend on, as far as A-VM knows
/// it (ADR-0040). `None` if that is not enough to compare them: the user's
/// own VM changes from run to run, and older runs do not have the digest of
/// their project.
fn input_of(run: &RunRecord, target: &RunTargetRecord) -> Option<String> {
    let environment = target.environment_json.as_deref()?;
    let known: serde_json::Value = serde_json::from_str(environment).ok()?;
    let template = target
        .template_sha512
        .as_deref()
        .or_else(|| known["iso_sha256"].as_str())?;
    (run.mode == RunMode::Ephemeral && known["project_sha256"].is_string())
        .then(|| format!("{} {template} {environment}", run.spec_hash))
}

impl Controller {
    /// The ended runs of the suite that `reference` is a run of
    /// (`test.history`), newest first.
    pub fn run_history(&self, reference: &str, limit: Option<u32>) -> Result<RunHistory> {
        let limit = limit.unwrap_or(DEFAULT_HISTORY_RUNS);
        if !(1..=MAX_HISTORY_RUNS).contains(&limit) {
            return Err(ControllerError::invalid(format!(
                "a history has 1 to {MAX_HISTORY_RUNS} runs"
            )));
        }
        let run = Self::find_run(&self.store(), reference)?;
        self.history_of(&run, false, limit)
    }

    /// `upto`: without the runs that came after `run`.
    fn history_of(&self, run: &RunRecord, upto: bool, limit: u32) -> Result<RunHistory> {
        let store = self.store();
        let mut past = Vec::new();
        for r in store.runs_of_suite(&run.id, upto, limit)? {
            let mut steps = Vec::new();
            for t in &r.targets {
                let input = input_of(&r, t);
                for s in store.run_steps(&r.id, t.idx)? {
                    steps.push(PastStep {
                        target: t.name.clone(),
                        phase: s.phase,
                        name: s.name,
                        result: s.result,
                        input: input.clone(),
                    });
                }
            }
            past.push(PastRun {
                seconds: seconds(r.started_ms, r.finished_ms),
                id: r.id,
                state: r.state,
                created_ms: r.created_ms,
                steps,
            });
        }
        Ok(run_history(&run.suite_name, run.suite_file.clone(), past))
    }

    /// The report of a run from its records, with the history up to it.
    pub(crate) fn run_report(&self, run: &RunRecord) -> Result<(RunReport, RunHistory)> {
        let history = self.history_of(run, true, DEFAULT_HISTORY_RUNS)?;
        // The history starts with this run and its steps in their order.
        let ours = history.runs.first().is_some_and(|r| r.id == run.id);
        let mut flaky = history.steps.iter().map(|s| s.flaky).filter(|_| ours);
        let dir = self
            .layout
            .run_dir(&run.id)
            .map_err(|e| ControllerError::Internal(e.to_string()))?;
        let store = self.store();
        let mut targets = Vec::new();
        for t in &run.targets {
            let target_dir = target_dir(t.idx, &t.name);
            let steps = store
                .run_steps(&run.id, t.idx)?
                .into_iter()
                .map(|s| {
                    let (idx, name) = (s.idx, s.name.clone());
                    let v = step_view(s);
                    StepReport {
                        flaky: flaky.next().flatten(),
                        idx,
                        phase: v.phase,
                        stdout_log: log_path(&dir, &target_dir, idx, &name, "stdout"),
                        stderr_log: log_path(&dir, &target_dir, idx, &name, "stderr"),
                        name,
                        result: v.result,
                        exit_code: v.exit_code,
                        seconds: v.seconds,
                        message: v.message,
                        on: v.on,
                        assertions: v
                            .assertions
                            .into_iter()
                            .map(|a| AssertionReport {
                                check: a.check,
                                passed: a.passed,
                                detail: a.detail,
                            })
                            .collect(),
                    }
                })
                .collect();
            targets.push(TargetReport {
                idx: t.idx,
                name: t.name.clone(),
                template: t.template_ref.clone(),
                template_id: t.template_id.clone(),
                template_sha512: t.template_sha512.clone(),
                state: t.state,
                error: t.error.clone(),
                vm_name: t.vm_name.clone(),
                vm_preserved: t.vm_preserved,
                helpers: t
                    .helpers
                    .iter()
                    .map(|h| HelperReport {
                        name: h.name.clone(),
                        template: h.template_ref.clone(),
                        vm_name: h.vm_name.clone(),
                    })
                    .collect(),
                started_ms: t.started_ms,
                finished_ms: t.finished_ms,
                seconds: seconds(t.started_ms, t.finished_ms),
                environment: t
                    .environment_json
                    .as_deref()
                    .and_then(|j| serde_json::from_str(j).ok()),
                steps,
                pictures: pictures(&dir, &target_dir),
                artifacts: artifacts(&dir, &target_dir),
            });
        }
        let report = RunReport {
            schema: REPORT_SCHEMA,
            id: run.id.clone(),
            suite_name: run.suite_name.clone(),
            spec_hash: run.spec_hash.clone(),
            suite_file: run.suite_file.clone(),
            project_dir: run.project_dir.clone(),
            mode: run.mode,
            environment_fresh: run.mode == RunMode::Ephemeral,
            preserve: run.preserve,
            state: run.state,
            error: run.error.clone(),
            client: run.client.as_str().to_owned(),
            created_ms: run.created_ms,
            started_ms: run.started_ms,
            finished_ms: run.finished_ms,
            seconds: seconds(run.started_ms, run.finished_ms),
            host: HostReport {
                os: if cfg!(windows) { "windows" } else { "linux" }.into(),
                avmd_version: env!("CARGO_PKG_VERSION").into(),
            },
            targets,
        };
        Ok((report, history))
    }

    /// Writes the report files of an ended run.
    pub(crate) fn write_run_report(&self, run_id: &str) -> Result<()> {
        let run = self
            .store()
            .run(run_id)?
            .ok_or_else(|| ControllerError::NotFound(format!("run {run_id}")))?;
        let (report, history) = self.run_report(&run)?;
        let dir = self
            .layout
            .run_dir(run_id)
            .map_err(|e| ControllerError::Internal(e.to_string()))?;
        std::fs::create_dir_all(&dir)
            .and_then(|()| write_atomic(&dir.join(REPORT_JSON), &report_json(&report)))
            .and_then(|()| write_atomic(&dir.join(JUNIT_XML), &junit_xml(&report)))
            .and_then(|()| {
                let tail = log_tail(&dir, HTML_TAIL_LINES);
                let html = report_html(
                    &report,
                    &history,
                    &tail,
                    &picture_text(&dir),
                    MAX_HTML_FILE_BYTES,
                );
                write_atomic(&dir.join(REPORT_HTML), &html)
            })
            .map_err(|e| {
                ControllerError::Failed(format!(
                    "cannot write the report of run {}: {e}",
                    &run_id[..8.min(run_id.len())]
                ))
            })
    }

    /// A Markdown report of an ended run (`test.report`, ADR-0030), at
    /// most `limit` bytes (default [`DEFAULT_REPORT_BYTES`]), with the last
    /// lines of failed steps' logs.
    pub fn run_markdown(&self, reference: &str, limit: Option<usize>) -> Result<RunReportText> {
        let (report, _, dir, limit) = self.ended_report(reference, limit)?;
        let tail = log_tail(&dir, MARKDOWN_TAIL_LINES);
        Ok(RunReportText {
            format: "markdown",
            text: report_markdown(&report, &tail, limit),
            id: report.id,
        })
    }

    /// The HTML report of an ended run (`test.report`, ADR-0040). Too long
    /// for `limit`, it has no logs; still too long, it is refused.
    pub fn run_html(&self, reference: &str, limit: Option<usize>) -> Result<RunReportText> {
        let (report, history, dir, limit) = self.ended_report(reference, limit)?;
        let tail = log_tail(&dir, HTML_TAIL_LINES);
        // Only the file in the run's directory shows the pictures.
        let text = report_html(&report, &history, &tail, &|_| None, limit);
        if text.len() > limit {
            return Err(ControllerError::invalid(format!(
                "the HTML report needs {} bytes; it cannot be cut to {limit}",
                text.len()
            )));
        }
        Ok(RunReportText {
            format: "html",
            text,
            id: report.id,
        })
    }

    fn ended_report(
        &self,
        reference: &str,
        limit: Option<usize>,
    ) -> Result<(RunReport, RunHistory, PathBuf, usize)> {
        let limit = limit.unwrap_or(DEFAULT_REPORT_BYTES);
        if limit < MIN_REPORT_BYTES {
            return Err(ControllerError::invalid(format!(
                "a report needs at least {MIN_REPORT_BYTES} bytes"
            )));
        }
        let run = Self::find_run(&self.store(), reference)?;
        if !run.state.is_final() {
            return Err(ControllerError::InvalidState(format!(
                "test run {} is still {}; its report exists once it has ended",
                &run.id[..8.min(run.id.len())],
                run.state
            )));
        }
        let (mut report, history) = self.run_report(&run)?;
        let dir = self
            .layout
            .run_dir(&run.id)
            .map_err(|e| ControllerError::Internal(e.to_string()))?;
        if let Some(version) = version_at_the_end(&dir) {
            report.host.avmd_version = version;
        }
        Ok((report, history, dir, limit))
    }

    /// Deletes the oldest ended runs beyond the setting `keep_runs`, once a
    /// run has ended. The order is that of their ends, so the one that just
    /// ended always stays, and a run whose VM still exists stays as well.
    pub(crate) fn tidy_runs(&self) {
        let too_old = || -> Result<Vec<String>> {
            let keep = self.ceilings()?.keep_runs as usize;
            if keep == 0 {
                return Ok(Vec::new());
            }
            let store = self.store();
            let mut ended = store.list_runs(u32::MAX)?;
            ended.retain(|r| r.state.is_final());
            ended.sort_by_key(|r| std::cmp::Reverse(r.finished_ms));
            let mut old = Vec::new();
            for run in ended.drain(..).skip(keep) {
                if store.vms_of_run(&run.id)?.is_empty() {
                    old.push(run.id);
                }
            }
            Ok(old)
        };
        let deleted = too_old().and_then(|ids| {
            for id in ids {
                match self.delete_run(&Caller::of(ClientKind::Avmd), &id) {
                    // Another run that ended at the same time was faster.
                    Ok(_) | Err(ControllerError::NotFound(_)) => {}
                    Err(e) => return Err(e),
                }
            }
            Ok(())
        });
        if let Err(e) = deleted {
            eprintln!("avm-controller: cannot delete old test runs: {e}");
        }
    }

    /// Deletes an ended run: its records, logs, artifacts and reports.
    /// Returns an object, as every `avmd` method does (a bare `null` result
    /// reads as a missing one).
    /// Refused while it runs or while a VM it kept still exists.
    pub fn delete_run(&self, client: &Caller, reference: &str) -> Result<RunDeleted> {
        let mut store = self.store();
        let found = Self::find_run(&store, reference);
        let target = found.as_ref().ok().map(|r| format!("run:{}", r.id));
        let dir = self.layout.runs_dir();
        self.audited(&mut store, client, "test.delete", target, |store| {
            let run = found?;
            if !run.state.is_final() {
                return Err(ControllerError::InvalidState(format!(
                    "test run {} is still {}; cancel it first (`avm test cancel`)",
                    &run.id[..8],
                    run.state
                )));
            }
            let vms = store.vms_of_run(&run.id)?;
            if !vms.is_empty() {
                let names: Vec<String> = vms
                    .iter()
                    .filter_map(|id| store.vm(id).ok().flatten().map(|v| v.config.name))
                    .collect();
                return Err(ControllerError::Conflict(format!(
                    "test run {} kept VM(s) {}; delete them first (`avm vm delete <vm>`)",
                    &run.id[..8],
                    crate::quoted(&names)
                )));
            }
            store.delete_run(&run.id)?;
            let run_dir = dir.join(&run.id);
            let detail = match std::fs::remove_dir_all(&run_dir) {
                Ok(()) => None,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => Some(format!("{} was left behind: {e}", run_dir.display())),
            };
            let deleted = RunDeleted {
                id: run.id.clone(),
                suite_name: run.suite_name.clone(),
                leftover: detail.clone(),
            };
            Ok((deleted, None, detail))
        })
    }
}

/// The result of `test.report`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct RunReportText {
    pub id: String,
    /// `markdown`, the one format so far.
    pub format: &'static str,
    pub text: String,
}

/// The result of `test.delete_run`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct RunDeleted {
    pub id: String,
    pub suite_name: String,
    /// Why the run's directory could not be removed completely.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub leftover: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artifacts_are_listed_in_the_order_of_the_suite() {
        let dir = std::env::temp_dir().join(format!("avm-reports-{}", std::process::id()));
        let target = dir.join("artifacts").join("0-w");
        for name in ["10-late.txt", "2-out/", "0-todo.txt", "serial.log"] {
            let path = target.join(name);
            if name.ends_with('/') {
                std::fs::create_dir_all(&path).unwrap();
            } else {
                std::fs::create_dir_all(&target).unwrap();
                std::fs::write(&path, "x").unwrap();
            }
        }
        std::fs::write(target.join("screenshot-a.png"), "x").unwrap();
        assert_eq!(
            artifacts(&dir, "0-w"),
            ["0-todo.txt", "2-out", "10-late.txt", "serial.log"]
                .map(|n| format!("artifacts/0-w/{n}"))
        );
        assert_eq!(artifacts(&dir, "1-none"), Vec::<String>::new());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
