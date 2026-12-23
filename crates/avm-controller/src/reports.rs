// SPDX-License-Identifier: Apache-2.0

//! Run reports and run deletion (ADR-0025, Phase 3 slice 6).
//!
//! When a run ends (or is recovered after a crash) the controller writes
//! `runs/<id>/report.json` and `runs/<id>/junit.xml` from its records. The
//! records never hold secrets or output, so neither can the reports.

use std::path::{Path, PathBuf};

use avm_domain::RunMode;
use avm_storage::RunRecord;
use avm_test_engine::{
    AssertionReport, HostReport, MARKDOWN_TAIL_LINES, REPORT_SCHEMA, RunReport, StepReport,
    TargetReport, junit_xml, report_json, report_markdown,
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

/// The report files of a run, inside its directory.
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

impl Controller {
    /// The report of a run from its records.
    pub(crate) fn run_report(&self, run: &RunRecord) -> Result<RunReport> {
        let dir = self
            .layout
            .run_dir(&run.id)
            .map_err(|e| ControllerError::Internal(e.to_string()))?;
        let store = self.store();
        let mut targets = Vec::new();
        for t in &run.targets {
            let target_dir = format!("{}-{}", t.idx, safe_component(&t.name));
            let steps = store
                .run_steps(&run.id, t.idx)?
                .into_iter()
                .map(|s| {
                    let (idx, name) = (s.idx, s.name.clone());
                    let v = step_view(s);
                    StepReport {
                        idx,
                        phase: v.phase,
                        stdout_log: log_path(&dir, &target_dir, idx, &name, "stdout"),
                        stderr_log: log_path(&dir, &target_dir, idx, &name, "stderr"),
                        name,
                        result: v.result,
                        exit_code: v.exit_code,
                        seconds: v.seconds,
                        message: v.message,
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
                started_ms: t.started_ms,
                finished_ms: t.finished_ms,
                seconds: seconds(t.started_ms, t.finished_ms),
                environment: t
                    .environment_json
                    .as_deref()
                    .and_then(|j| serde_json::from_str(j).ok()),
                steps,
            });
        }
        Ok(RunReport {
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
        })
    }

    /// Writes `report.json` and `junit.xml` of an ended run.
    pub(crate) fn write_run_report(&self, run_id: &str) -> Result<()> {
        let run = self
            .store()
            .run(run_id)?
            .ok_or_else(|| ControllerError::NotFound(format!("run {run_id}")))?;
        let report = self.run_report(&run)?;
        let dir = self
            .layout
            .run_dir(run_id)
            .map_err(|e| ControllerError::Internal(e.to_string()))?;
        std::fs::create_dir_all(&dir)
            .and_then(|()| write_atomic(&dir.join(REPORT_JSON), &report_json(&report)))
            .and_then(|()| write_atomic(&dir.join(JUNIT_XML), &junit_xml(&report)))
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
    pub fn run_markdown(&self, reference: &str, limit: Option<usize>) -> Result<RunMarkdown> {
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
        let mut report = self.run_report(&run)?;
        let dir = self
            .layout
            .run_dir(&run.id)
            .map_err(|e| ControllerError::Internal(e.to_string()))?;
        if let Some(version) = version_at_the_end(&dir) {
            report.host.avmd_version = version;
        }
        // Only the run's own logs: the paths come from `run_report`, which
        // builds them under `logs/`.
        let tail = |rel: &str| {
            if !rel.starts_with("logs/") || rel.contains("..") {
                return None;
            }
            match crate::diagnostics::tail(&dir.join(rel), MARKDOWN_TAIL_LINES) {
                Ok(Some((lines, _))) => Some(lines.join("\n")),
                _ => None,
            }
        };
        Ok(RunMarkdown {
            id: run.id.clone(),
            format: "markdown",
            text: report_markdown(&report, &tail, limit),
        })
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
pub struct RunMarkdown {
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
