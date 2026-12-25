// SPDX-License-Identifier: Apache-2.0

//! One target of a run: its state machine and result rules (ADR-0024).
//!
//! - A step FAILs when one of its checks fails: the exit code, the output
//!   checks or the files it must leave (`expect`), or its own timeout. The
//!   target fails with it. The following steps are SKIPPED unless the
//!   failed step has `continue_on_failure`.
//! - An infrastructure failure makes the target ERROR: the VM cannot be
//!   created or started, the guest does not become ready, a transfer or a
//!   command cannot run, a setup step fails, or the run's time
//!   (`timeout_secs`) runs out.
//! - A cancel ends the target as CANCELLED: the running command or transfer
//!   is ended, the remaining steps are CANCELLED, nothing is collected.
//! - Artifacts are collected whatever the result, once the guest was ready.
//! - The VM is deleted afterwards, unless the target failed or errored and
//!   the plan preserves it. A cancelled target's VM is always deleted.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use avm_domain::{StepResult, TargetState};
use avm_test_spec::PowerFault;

use crate::assert::{Assertion, Kept, check_output, file_check, first_failure};
use crate::plan::{Command, Phase, PlannedArtifact, PlannedStep, TargetPlan, Upload};

/// How long a new VM's guest gets to become ready.
pub const READY_TIMEOUT_SECS: u32 = 600;

/// stdout or stderr of a step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Stream {
    Stdout,
    Stderr,
}

/// How a command ended in the guest.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExecDone {
    /// `None` when the command did not end by itself.
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub seconds: f64,
}

/// The VM and guest operations of one target. Every error is an
/// infrastructure failure, explained in one line. Long operations end
/// early once [`RunDriver::cancelled`] is true.
pub trait RunDriver {
    /// Creates the target's VM, with its helpers. This and the operations
    /// below act on all of them, unless a step or an artifact names one.
    fn create_vm(&mut self) -> Result<(), String>;
    fn start_vm(&mut self) -> Result<(), String>;
    fn wait_ready(&mut self, timeout_secs: u32) -> Result<(), String>;
    fn upload(&mut self, upload: &Upload, timeout_secs: u32) -> Result<(), String>;
    /// Has every VM write to its disk what it holds only in memory.
    fn flush(&mut self, timeout_secs: u32) -> Result<(), String>;
    /// Runs a step for at most `timeout_secs`, passing its output on as it
    /// comes.
    fn exec(
        &mut self,
        step: &PlannedStep,
        timeout_secs: u32,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecDone, String>;
    /// Whether a guest path exists, relative to the step's directory.
    fn file_exists(&mut self, step: &PlannedStep, path: &str) -> Result<bool, String>;
    /// Downloads artifact number `index` (its place in the plan).
    fn download(
        &mut self,
        index: usize,
        artifact: &PlannedArtifact,
        timeout_secs: u32,
    ) -> Result<(), String>;
    /// Stops the VM. A VM that is kept powers off cleanly (by force if it
    /// does not); one that is deleted next is stopped at once.
    fn stop_vm(&mut self, keep: bool) -> Result<(), String>;
    fn delete_vm(&mut self) -> Result<(), String>;
    /// Keeps the VM for inspection.
    fn keep_vm(&mut self) -> Result<(), String>;
    /// Whether the run was cancelled.
    fn cancelled(&self) -> bool;
}

/// Receives what a target does, to record and publish it.
pub trait RunObserver {
    /// The target entered `state`; final states come with the reason, if any.
    fn state(&mut self, state: TargetState, error: Option<&str>);
    fn step_started(&mut self, index: usize, step: &PlannedStep);
    fn output(&mut self, index: usize, stream: Stream, data: &[u8]);
    /// Also called for steps that never started.
    fn step_finished(&mut self, index: usize, step: &PlannedStep, outcome: &StepOutcome);
}

/// How one step went.
#[derive(Debug, Clone, PartialEq)]
pub struct StepOutcome {
    pub result: StepResult,
    pub exit_code: Option<i32>,
    pub seconds: f64,
    /// Why it did not pass.
    pub message: Option<String>,
    /// Every check and how it went (empty for steps that did not end by
    /// themselves).
    pub assertions: Vec<Assertion>,
}

impl StepOutcome {
    fn not_run(result: StepResult) -> Self {
        StepOutcome {
            result,
            exit_code: None,
            seconds: 0.0,
            message: None,
            assertions: Vec::new(),
        }
    }

    fn broken(result: StepResult, seconds: f64, message: String) -> Self {
        StepOutcome {
            result,
            exit_code: None,
            seconds,
            message: Some(message),
            assertions: Vec::new(),
        }
    }
}

/// How the target went.
#[derive(Debug, Clone, PartialEq)]
pub struct TargetOutcome {
    /// `passed`, `failed`, `error` or `cancelled`.
    pub state: TargetState,
    /// The first infrastructure failure, for `error`.
    pub error: Option<String>,
    /// Why it failed, for `failed`: the first failed step.
    pub failure: Option<String>,
    /// The VM was kept for inspection.
    pub preserved: bool,
    pub steps: Vec<StepOutcome>,
}

/// The run's time for one target.
struct Clock {
    deadline: Instant,
    total: u32,
}

impl Clock {
    fn remaining(&self) -> u32 {
        let left = self.deadline.saturating_duration_since(Instant::now());
        u32::try_from(left.as_secs()).unwrap_or(u32::MAX)
    }

    fn out(&self) -> bool {
        self.remaining() == 0
    }

    fn message(&self) -> String {
        format!("the run timed out after {} s", self.total)
    }

    /// `own`, cut to the run's remaining time; never 0.
    fn cap(&self, own: u32) -> u32 {
        own.min(self.remaining()).max(1)
    }
}

/// Why a step stopped the target.
enum Stop {
    /// An infrastructure failure: the target ends as ERROR.
    Error(String),
    Cancelled,
}

/// Runs one step and judges it.
fn run_step(
    driver: &mut dyn RunDriver,
    observer: &mut dyn RunObserver,
    clock: &Clock,
    index: usize,
    step: &PlannedStep,
) -> (StepOutcome, Option<Stop>) {
    observer.step_started(index, step);
    let timeout = clock.cap(step.timeout_secs);
    let cut = timeout < step.timeout_secs;
    let started = Instant::now();
    let mut stdout = Kept::default();
    let mut stderr = Kept::default();
    let done = driver.exec(step, timeout, &mut |stream, data| {
        match stream {
            Stream::Stdout => stdout.push(data),
            Stream::Stderr => stderr.push(data),
        }
        observer.output(index, stream, data)
    });
    let seconds = started.elapsed().as_secs_f64();
    let done = match done {
        _ if driver.cancelled() => {
            let o = StepOutcome::broken(StepResult::Cancelled, seconds, "cancelled".into());
            return (o, Some(Stop::Cancelled));
        }
        Ok(d) => d,
        Err(e) => {
            let o = StepOutcome::broken(StepResult::Error, seconds, e.clone());
            return (
                o,
                Some(Stop::Error(format!(
                    "step {:?} could not run: {e}",
                    step.name
                ))),
            );
        }
    };
    if done.timed_out && cut {
        let why = clock.message();
        let o = StepOutcome::broken(StepResult::Error, done.seconds, why.clone());
        return (o, Some(Stop::Error(why)));
    }
    let Some(code) = done.exit_code.filter(|_| !done.timed_out) else {
        let why = if done.timed_out {
            step.command.timeout_message(step.timeout_secs)
        } else {
            "ended without an exit code".to_owned()
        };
        return (
            StepOutcome::broken(StepResult::Fail, done.seconds, why),
            None,
        );
    };
    if !step.command.runs_in_guest() {
        // These pass or fail by themselves, and say why.
        let (result, message) = if code == 0 {
            (StepResult::Pass, None)
        } else {
            let said = String::from_utf8_lossy(&stderr.bytes);
            let why = said.lines().find_map(|l| l.strip_prefix("A-VM: "));
            let why = why.map_or_else(|| format!("ended with code {code}"), str::to_owned);
            (StepResult::Fail, Some(why))
        };
        let outcome = StepOutcome {
            result,
            exit_code: None,
            seconds: done.seconds,
            message,
            assertions: Vec::new(),
        };
        return (outcome, None);
    }
    let mut assertions = check_output(
        &step.expect,
        |c| step.accepts(c),
        &step.accepted_codes(),
        code,
        &stdout,
        &stderr,
    );
    for path in &step.expect.files {
        match driver.file_exists(step, path) {
            Ok(exists) => assertions.push(file_check(path, exists)),
            Err(_) if driver.cancelled() => {
                let o =
                    StepOutcome::broken(StepResult::Cancelled, done.seconds, "cancelled".into());
                return (o, Some(Stop::Cancelled));
            }
            Err(e) => {
                let why = format!("cannot check file {path:?}: {e}");
                let o = StepOutcome {
                    result: StepResult::Error,
                    exit_code: Some(code),
                    seconds: done.seconds,
                    message: Some(why.clone()),
                    assertions,
                };
                return (o, Some(Stop::Error(format!("step {:?}: {why}", step.name))));
            }
        }
    }
    let message = first_failure(&assertions);
    let result = if message.is_some() {
        StepResult::Fail
    } else {
        StepResult::Pass
    };
    let outcome = StepOutcome {
        result,
        exit_code: Some(code),
        seconds: done.seconds,
        message,
        assertions,
    };
    (outcome, None)
}

/// Drives one target from VM creation to cleanup.
pub fn run_target(
    plan: &TargetPlan,
    driver: &mut dyn RunDriver,
    observer: &mut dyn RunObserver,
) -> TargetOutcome {
    let clock = Clock {
        deadline: Instant::now() + Duration::from_secs(plan.timeout_secs.into()),
        total: plan.timeout_secs,
    };
    let mut error: Option<String> = None;
    let mut failure: Option<String> = None;
    let mut steps = Vec::with_capacity(plan.steps.len());
    // An infrastructure failure, unless the cause was a cancel or the
    // run's time.
    let blame = |what: String, driver: &dyn RunDriver| -> Option<String> {
        if driver.cancelled() {
            None
        } else if clock.out() {
            Some(clock.message())
        } else {
            Some(what)
        }
    };

    observer.state(TargetState::Preparing, None);
    let mut created = false;
    if !driver.cancelled() {
        match driver.create_vm() {
            Ok(()) => created = true,
            Err(e) => error = blame(format!("cannot create the VM: {e}"), driver),
        }
    }
    let mut ready = false;
    if created && !driver.cancelled() {
        observer.state(TargetState::Starting, None);
        if let Err(e) = driver.start_vm() {
            error = blame(format!("cannot start the VM: {e}"), driver);
        } else if let Err(e) = driver.wait_ready(clock.cap(READY_TIMEOUT_SECS)) {
            error = blame(format!("the guest did not become ready: {e}"), driver);
        } else {
            ready = true;
        }
    }
    if ready && !driver.cancelled() {
        observer.state(TargetState::Provisioning, None);
        if let Some(upload) = &plan.upload
            && let Err(e) = driver.upload(upload, clock.cap(u32::MAX))
        {
            error = blame(format!("cannot upload the project: {e}"), driver);
        }
        // What the guest wrote for A-VM a moment ago must not go with the
        // power: without its keys the VM would never be ready again.
        let loses_power = |s: &PlannedStep| matches!(s.command, Command::Power(PowerFault::Cut));
        if error.is_none()
            && !driver.cancelled()
            && plan.steps.iter().any(loses_power)
            && let Err(e) = driver.flush(clock.cap(u32::MAX))
        {
            error = blame(format!("cannot prepare for a power failure: {e}"), driver);
        }
    }

    // Steps run while nothing has stopped them; the rest are skipped, or
    // cancelled after a cancel.
    let mut halted = !ready || error.is_some();
    // The VMs that no artifact can come from, and why.
    let mut gone: BTreeMap<Option<&str>, &str> = BTreeMap::new();
    let mut running = false;
    for (index, step) in plan.steps.iter().enumerate() {
        if driver.cancelled() || halted {
            let result = if driver.cancelled() {
                StepResult::Cancelled
            } else {
                StepResult::Skipped
            };
            let outcome = StepOutcome::not_run(result);
            observer.step_finished(index, step, &outcome);
            steps.push(outcome);
            continue;
        }
        if clock.out() {
            error.get_or_insert_with(|| clock.message());
            halted = true;
            let outcome = StepOutcome::not_run(StepResult::Skipped);
            observer.step_finished(index, step, &outcome);
            steps.push(outcome);
            continue;
        }
        if step.phase == Phase::Test && !running {
            observer.state(TargetState::Running, None);
            running = true;
        }
        let (outcome, stop) = run_step(driver, observer, &clock, index, step);
        match stop {
            Some(Stop::Error(why)) => {
                error.get_or_insert(why);
                halted = true;
            }
            Some(Stop::Cancelled) => halted = true,
            None if outcome.result == StepResult::Fail => {
                let why = outcome.message.clone().unwrap_or_default();
                match step.phase {
                    Phase::Setup => {
                        error.get_or_insert_with(|| {
                            format!("setup step {:?} failed: {why}", step.name)
                        });
                        halted = true;
                    }
                    Phase::Test => {
                        failure
                            .get_or_insert_with(|| format!("step {:?} failed: {why}", step.name));
                        halted |= !step.continue_on_failure;
                    }
                }
            }
            None => {}
        }
        match (&step.command, outcome.result) {
            (Command::Power(PowerFault::Cut), StepResult::Pass) => {
                gone.insert(step.on.as_deref(), "its VM is off");
            }
            (Command::Power(PowerFault::Restore), StepResult::Pass) => {
                gone.remove(&step.on.as_deref());
            }
            (Command::Power(PowerFault::Restore), StepResult::Fail) => {
                gone.insert(step.on.as_deref(), "its VM did not come back");
            }
            _ => {}
        }
        observer.step_finished(index, step, &outcome);
        steps.push(outcome);
    }

    if ready && !plan.artifacts.is_empty() && !driver.cancelled() {
        observer.state(TargetState::Collecting, None);
        for (index, artifact) in plan.artifacts.iter().enumerate() {
            if driver.cancelled() {
                break;
            }
            if clock.out() {
                error.get_or_insert_with(|| clock.message());
                break;
            }
            let from = match &artifact.on {
                Some(on) => format!(" from helper {on:?}"),
                None => String::new(),
            };
            if let Some(why) = gone.get(&artifact.on.as_deref()) {
                let what = format!("no artifact {:?}{from}: {why}", artifact.path);
                match &mut failure {
                    // That is what the test found; this only follows.
                    Some(failure) => failure.push_str(&format!("; {what}")),
                    None => _ = error.get_or_insert(what),
                }
                continue;
            }
            if let Err(e) = driver.download(index, artifact, clock.cap(u32::MAX)) {
                let mut what = format!("cannot download artifact {:?}{from}: {e}", artifact.path);
                if let Some(hint) = &artifact.hint
                    && e.to_ascii_lowercase().contains("no such file")
                {
                    what.push_str(&format!("; {hint}"));
                }
                if let Some(why) = blame(what, driver) {
                    error.get_or_insert(why);
                }
            }
        }
    }

    let cancelled = driver.cancelled();
    let mut preserved = false;
    if created {
        observer.state(TargetState::CleaningUp, None);
        let unsuccessful = error.is_some() || failure.is_some();
        let keep = unsuccessful && plan.preserve && !cancelled;
        let stopped = driver.stop_vm(keep);
        if keep {
            match driver.keep_vm() {
                Ok(()) => preserved = true,
                Err(e) => {
                    error.get_or_insert_with(|| format!("cannot keep the VM: {e}"));
                }
            }
        } else if let Err(e) = driver.delete_vm() {
            let why = match stopped {
                Err(stop) => format!("cannot stop the VM ({stop}) or delete it: {e}"),
                Ok(()) => format!("cannot delete the VM: {e}"),
            };
            error.get_or_insert(why);
        }
    }

    let state = if cancelled {
        TargetState::Cancelled
    } else if error.is_some() {
        TargetState::Error
    } else if failure.is_some() {
        TargetState::Failed
    } else {
        TargetState::Passed
    };
    let reason = match state {
        TargetState::Cancelled => error.as_deref().or(Some("cancelled")),
        _ => error.as_deref().or(failure.as_deref()),
    };
    observer.state(state, reason);
    TargetOutcome {
        state,
        error,
        failure,
        preserved,
        steps,
    }
}
