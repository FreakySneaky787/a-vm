// SPDX-License-Identifier: Apache-2.0

//! The A-VM test engine (ADR-0024, Phase 3).
//!
//! [`plan_target`] turns a validated suite into the steps one target runs,
//! and [`run_target`] drives a target through its states: create the VM,
//! start it, wait for the guest, upload the project, run the setup and test
//! steps, collect artifacts, and delete or keep the VM. The engine does no
//! I/O itself; the controller implements [`RunDriver`] with its own use
//! cases and [`RunObserver`] to record and publish what happens.

mod assert;
mod history;
mod html;
mod plan;
mod report;
mod scheduler;
mod target;

pub use assert::{Assertion, Kept, MAX_KEPT_OUTPUT};
pub use history::{Flaky, HistoryRun, HistoryStep, PastRun, PastStep, RunHistory, run_history};
pub use html::{HTML_TAIL_LINES, MAX_PICTURE_BYTES, report_html};
pub use plan::{
    Command, Phase, PlannedArtifact, PlannedStep, SerialPattern, TargetPlan, Upload, plan_target,
};
pub use report::{
    AssertionReport, HelperReport, HostReport, MARKDOWN_TAIL_LINES, REPORT_SCHEMA, RunReport,
    StepReport, TargetReport, junit_xml, report_json, report_markdown,
};
pub use scheduler::{Fit, InUse, Need, fits};
pub use target::{
    ExecDone, READY_TIMEOUT_SECS, RunDriver, RunObserver, StepOutcome, Stream, TargetOutcome,
    run_target,
};

#[cfg(test)]
mod tests;
