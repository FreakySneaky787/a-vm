// SPDX-License-Identifier: Apache-2.0

//! Test runs (ADR-0024, Phase 3 slice 3): submitting a suite, running its
//! targets on a thread of the controller with `avm-test-engine`, and
//! publishing what happens to watchers.
//!
//! The engine reaches VMs and guests only through [`TargetDriver`], which
//! uses this controller's own use cases on behalf of the run
//! ([`Actor::Run`]): the run's VMs are refused to everyone else while it is
//! active. Each step's complete output goes to
//! `runs/<id>/logs/<target>/<step>.{stdout,stderr}`, artifacts to
//! `runs/<id>/artifacts/<target>/`.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use avm_domain::host_resources::free_disk_bytes;
use avm_domain::{ClientKind, RunMode, RunState, StepResult, TargetState, VmState};
use avm_storage::{NewRun, NewRunStep, NewRunTarget, RunRecord, StorageError, Store, VmRecord};
use avm_test_engine::{
    Command, ExecDone, Fit, InUse, Need, PlannedArtifact, PlannedStep, RunDriver, RunObserver,
    SerialPattern, StepOutcome, Stream, Upload, fits, plan_target, run_target,
};
use avm_test_spec::{Family, NetworkFault, PowerFault, Suite};
use serde::{Deserialize, Serialize};

mod screen;

use crate::Caller;
use crate::excerpts::Excerpts;
use crate::exec::{ExecEvent, ExecOutcome, ExecShell, GuestExec, OutputStream};
use crate::model::ShutdownVm;
use crate::reports::{pictures, target_dir};
use crate::runs::{artifact_name, safe_component};
use crate::transfer::{DEFAULT_TRANSFER_TIMEOUT_SECS, GuestDownload, GuestUpload, discard_partial};
use crate::{Actor, Controller, ControllerError, Live, Result, ValidateSuite};

/// Runs listed by default.
pub const DEFAULT_RUN_LIST: u32 = 20;
pub const MAX_RUN_LIST: u32 = 500;
/// The shortest id prefix that names a run, as for templates.
pub const MIN_RUN_PREFIX: usize = 4;
/// How long a run's VM gets to power off before it is forced.
const STOP_TIMEOUT_SECS: u32 = 60;
/// How long a live system may take to turn itself off in a `boot: disk`
/// step before its power is cut.
const LIVE_OFF_SECS: u32 = if cfg!(test) { 2 } else { STOP_TIMEOUT_SECS };
/// Readiness is checked in slices this long, so a cancel is seen quickly.
const READY_SLICE_SECS: u64 = 10;
/// How often a serial wait reads the VM's serial log.
const SERIAL_POLL: Duration = Duration::from_millis(500);
/// Between two keys of a `keys` step.
const KEY_PAUSE: Duration = Duration::from_millis(100);
/// Time for one `files` check in the guest.
const FILE_CHECK_TIMEOUT_SECS: u32 = 120;

/// `test.run`: a suite file or document, as for `test.validate`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunSuite {
    pub file: Option<PathBuf>,
    pub yaml: Option<String>,
    pub base_dir: Option<PathBuf>,
    /// Keep the VM of a target that fails or errors.
    #[serde(default)]
    pub preserve: bool,
    /// Persistent mode: run the suite's one target on this running VM
    /// instead of a new one (ADR-0024). The VM is not reset, stopped or
    /// deleted.
    #[serde(default)]
    pub vm: Option<String>,
    /// Run only these targets of the suite, by name (ADR-0030). Empty: all.
    #[serde(default)]
    pub targets: Vec<String>,
    /// Templates to use in place of the ones the suite names: name in the
    /// suite → template (ADR-0034, slice 4). CI gives every job's ISO a
    /// template of its own, which no suite can know.
    #[serde(default)]
    pub templates: BTreeMap<String, String>,
}

/// A step of a target as recorded.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RunStepView {
    pub idx: u32,
    pub phase: String,
    pub name: String,
    pub result: StepResult,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seconds: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// The step's checks: exit code, output and files (ADR-0023).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub assertions: Vec<AssertionView>,
    /// The helper it ran on (ADR-0041); absent for the target's own VM.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on: Option<String>,
}

/// One check of a step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssertionView {
    pub check: String,
    pub passed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// A target of a run.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RunTargetView {
    pub idx: u32,
    pub name: String,
    pub template: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub template_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vm_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vm_name: Option<String>,
    pub state: TargetState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub vm_preserved: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_ms: Option<i64>,
    /// Its further VMs (ADR-0041).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub helpers: Vec<RunHelperView>,
    pub steps: Vec<RunStepView>,
    /// The pictures that its steps kept, relative to the run's `dir`, once
    /// the run has ended. The list of runs does without.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pictures: Vec<String>,
}

/// A further VM of a target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RunHelperView {
    pub name: String,
    pub template: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub template_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vm_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vm_name: Option<String>,
}

/// A test run (`test.show`, `test.runs`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RunView {
    pub id: String,
    pub suite_name: String,
    pub spec_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suite_file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_dir: Option<String>,
    pub mode: RunMode,
    pub preserve: bool,
    pub state: RunState,
    pub client: ClientKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub created_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_ms: Option<i64>,
    /// Where the run's logs and artifacts are.
    pub dir: PathBuf,
    /// `report.json`, `junit.xml` and `report.html`, once the run has ended.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub junit: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub html: Option<PathBuf>,
    pub targets: Vec<RunTargetView>,
}

/// What a run reports to its watchers (`test.event` notifications).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum RunEvent {
    /// A target entered a state; final states carry the reason.
    Target {
        run_id: String,
        target: u32,
        name: String,
        state: TargetState,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    StepStarted {
        run_id: String,
        target: u32,
        step: u32,
        name: String,
        phase: &'static str,
        /// The helper it runs on (ADR-0041).
        #[serde(skip_serializing_if = "Option::is_none")]
        on: Option<String>,
    },
    Output {
        run_id: String,
        target: u32,
        step: u32,
        stream: OutputStream,
        base64: String,
    },
    StepFinished {
        run_id: String,
        target: u32,
        step: u32,
        name: String,
        result: StepResult,
        #[serde(skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        seconds: f64,
        #[serde(skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// A target waits for the scheduler; sent when the reason changes.
    Waiting {
        run_id: String,
        target: u32,
        name: String,
        reason: String,
    },
    /// The run ended; the last event.
    Finished {
        run_id: String,
        state: RunState,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
}

/// The scheduler's FIFO queue of target jobs and the jobs it started
/// (ADR-0025). Only the head of the queue may start, so no job waits
/// forever behind later, smaller ones.
#[derive(Default)]
pub(crate) struct Slots {
    queue: VecDeque<u64>,
    running: HashMap<u64, Need>,
    next: u64,
}

/// Why a job did not get a slot.
pub(crate) enum SlotError {
    Cancelled,
    /// The ceilings changed so that it can never start.
    Never(String),
}

/// How often a waiting job looks again, besides being woken when a job
/// ends: VMs outside the scheduler and the free disk space change too.
const SLOT_POLL: Duration = Duration::from_millis(500);

/// A run of this controller that has not ended.
pub(crate) struct RunJob {
    watchers: Vec<Sender<RunEvent>>,
    thread: Option<JoinHandle<()>>,
    /// Set by `test.cancel`; the run's commands and transfers end at once.
    cancel: Arc<AtomicBool>,
}

impl Live {
    pub(crate) fn test_runs(&self) -> MutexGuard<'_, HashMap<String, RunJob>> {
        self.test_runs.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn slots(&self) -> MutexGuard<'_, Slots> {
        self.slots.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Sends an event to a run's watchers, dropping those that are gone.
    fn publish_run(&self, run_id: &str, event: &RunEvent) {
        if let Some(job) = self.test_runs().get_mut(run_id) {
            job.watchers.retain(|w| w.send(event.clone()).is_ok());
        }
    }
}

/// The run's state from its targets: any error makes it an error, any
/// failure a failure.
fn run_state(targets: &[TargetState]) -> RunState {
    if targets.contains(&TargetState::Error) {
        RunState::Error
    } else if targets.contains(&TargetState::Cancelled) {
        RunState::Cancelled
    } else if targets.contains(&TargetState::Failed) {
        RunState::Failed
    } else {
        RunState::Passed
    }
}

pub(crate) fn step_view(s: avm_storage::RunStepRecord) -> RunStepView {
    #[derive(Deserialize, Default)]
    struct Details {
        seconds: Option<f64>,
        message: Option<String>,
        #[serde(default)]
        assertions: Vec<AssertionView>,
        on: Option<String>,
    }
    let details: Details = s
        .details_json
        .as_deref()
        .and_then(|d| serde_json::from_str(d).ok())
        .unwrap_or_default();
    RunStepView {
        idx: s.idx,
        phase: s.phase,
        name: s.name,
        result: s.result,
        exit_code: s.exit_code,
        seconds: details.seconds,
        message: details.message,
        assertions: details.assertions,
        on: details.on,
    }
}

impl Controller {
    /// Checks a suite, records a run and starts it on a thread of its own.
    /// A suite with findings or a target without a ready template is
    /// refused before anything starts. `watcher` gets the run's events
    /// from the first one on.
    pub fn submit_run(
        self: &Arc<Self>,
        client: &Caller,
        req: &RunSuite,
        watcher: Option<Sender<RunEvent>>,
    ) -> Result<RunView> {
        let validate = ValidateSuite {
            file: req.file.clone(),
            yaml: req.yaml.clone(),
            base_dir: req.base_dir.clone(),
        };
        let persistent = match &req.vm {
            Some(reference) => Some(self.persistent_vm(reference, req.preserve)?),
            None => None,
        };
        let checked = self.check_suite_on(
            client,
            &validate,
            persistent.as_ref().map(|p| p.1),
            &req.targets,
            &req.templates,
        )?;
        let (check, suite) = (checked.check, checked.suite);
        let ceilings = self.ceilings()?;
        let mut store = self.store();
        let recorded = self.audited(&mut store, client, "test.run", None, |store| {
            let suite = match suite {
                Some(s) if check.valid => s,
                _ => {
                    let findings: Vec<String> = check
                        .issues
                        .iter()
                        .map(|i| {
                            if i.path.is_empty() {
                                i.message.clone()
                            } else {
                                format!("{}: {}", i.path, i.message)
                            }
                        })
                        .collect();
                    return Err(ControllerError::invalid(format!(
                        "the suite is not valid: {}",
                        findings.join("; ")
                    )));
                }
            };
            let mut targets = Vec::new();
            let mut families = Vec::new();
            let mut needs = Vec::new();
            let resolved = |store: &Store, t: &crate::TargetCheck| {
                let (Some(id), Some(_)) = (&t.template_id, t.family) else {
                    return Err(ControllerError::Internal(format!(
                        "{:?} passed validation without a template",
                        t.name
                    )));
                };
                store
                    .template(id)?
                    .ok_or_else(|| ControllerError::NotFound(format!("template {id} vanished")))
            };
            let mut helpers = Vec::new();
            // Every target gets VMs of its own for the helpers, too.
            let mut helpers_need = Need::default();
            // What a VM needs: the suite's word, else its template's.
            let need_of = |size: avm_test_spec::VmSize, config: &avm_domain::VmConfig| Need {
                vcpus: size.vcpus.unwrap_or(config.vcpus),
                ram_bytes: u64::from(size.memory_mib.unwrap_or(config.memory_mib)) << 20,
            };
            for h in &check.helpers {
                let template = resolved(store, h)?;
                let need = need_of(suite.size("", Some(&h.name)), &template.config);
                helpers_need.vcpus += need.vcpus;
                helpers_need.ram_bytes += need.ram_bytes;
                helpers.push(avm_storage::RunHelper {
                    name: h.name.clone(),
                    template_ref: h.template.clone(),
                    template_id: Some(template.id),
                    template_sha512: template.disk_sha512,
                    vm_id: None,
                    vm_name: None,
                });
            }
            if let Some((vm, family)) = &persistent {
                if check.targets.len() != 1 {
                    return Err(ControllerError::invalid(format!(
                        "a run on an existing VM takes a suite with one target; this one has {}",
                        check.targets.len()
                    )));
                }
                // The VM may have been taken meanwhile.
                if let Some(run) = store.active_run_of_vm(&vm.id)? {
                    return Err(ControllerError::InvalidState(format!(
                        "VM {:?} is in use by test run {}",
                        vm.config.name,
                        &run[..8]
                    )));
                }
                let t = &check.targets[0];
                targets.push(NewRunTarget {
                    name: t.name.clone(),
                    template_ref: t.template.clone(),
                    template_id: None,
                    template_sha512: None,
                    vm_id: Some(vm.id.clone()),
                    vm_name: Some(vm.config.name.clone()),
                    helpers: Vec::new(),
                });
                families.push(*family);
                // The VM already runs; the job needs nothing more.
                needs.push(Need::default());
            }
            for t in check.targets.iter().filter(|_| persistent.is_none()) {
                let template = resolved(store, t)?;
                targets.push(NewRunTarget {
                    name: t.name.clone(),
                    template_ref: t.template.clone(),
                    template_id: Some(template.id.clone()),
                    template_sha512: template.disk_sha512.clone(),
                    vm_id: None,
                    vm_name: None,
                    helpers: helpers.clone(),
                });
                families.extend(t.family);
                let own = need_of(suite.size(&t.name, None), &template.config);
                let need = Need {
                    vcpus: own.vcpus + helpers_need.vcpus,
                    ram_bytes: own.ram_bytes + helpers_need.ram_bytes,
                };
                // A target that could never start is refused now, not after
                // waiting in the queue forever.
                if let Fit::Never(why) = fits(need, InUse::default(), &ceilings, u64::MAX) {
                    return Err(ControllerError::invalid(format!(
                        "target {:?} can never run under the ceilings: {why} \
                         (see `avm settings`)",
                        t.name
                    )));
                }
                needs.push(need);
            }
            let run = store.insert_run(&NewRun {
                suite_name: suite.name.clone(),
                spec_hash: check
                    .spec_hash
                    .clone()
                    .unwrap_or_else(|| avm_test_spec::spec_hash(&suite)),
                spec_json: avm_test_spec::canonical_json(&suite),
                suite_file: req.file.as_ref().map(|f| f.display().to_string()),
                project_dir: check.project_dir.as_ref().map(|d| d.display().to_string()),
                mode: if persistent.is_some() {
                    RunMode::Persistent
                } else {
                    RunMode::Ephemeral
                },
                preserve: req.preserve,
                client: client.kind,
                targets,
            })?;
            let detail = format!(
                "suite {:?}, {} target(s){}{}",
                suite.name,
                run.targets.len(),
                if req.preserve { ", preserve" } else { "" },
                persistent
                    .as_ref()
                    .map(|(vm, _)| format!(", on VM {:?}", vm.config.name))
                    .unwrap_or_default()
            );
            let target = Some(format!("run:{}", run.id));
            Ok(((run, suite, families, needs), target, Some(detail)))
        });
        drop(store);
        let (run, suite, families, needs) = recorded?;
        // The run is recorded as queued: from here on a failure must end it,
        // or it would stay queued and hold its VM until the next restart.
        let fail = |why: String| {
            let _ = self
                .store()
                .set_run_state(&run.id, RunState::Error, Some(&why));
            ControllerError::Internal(why)
        };
        let dir = self
            .layout
            .run_dir(&run.id)
            .map_err(|e| fail(e.to_string()))?;
        avm_storage::create_private_dir(&dir)
            .map_err(|e| fail(format!("cannot create {}: {e}", dir.display())))?;

        // Registered before the thread starts, so no event is missed.
        let cancel = Arc::new(AtomicBool::new(false));
        self.live.test_runs().insert(
            run.id.clone(),
            RunJob {
                watchers: watcher.into_iter().collect(),
                thread: None,
                cancel: Arc::clone(&cancel),
            },
        );
        let job = RunWork {
            ctl: Arc::clone(self),
            run_id: run.id.clone(),
            client: client.clone(),
            suite,
            families,
            helper_families: check.helpers.iter().filter_map(|h| h.family).collect(),
            needs,
            persistent: persistent.is_some(),
            project_dir: check.project_dir,
            excerpts: Arc::new(checked.excerpts),
            preserve: req.preserve,
            dir,
            cancel,
            artifact_bytes: AtomicU64::new(0),
        };
        let spawned = std::thread::Builder::new()
            .name(format!("avm-run-{}", &run.id[..8]))
            .spawn(move || job.run());
        match spawned {
            Ok(thread) => {
                if let Some(entry) = self.live.test_runs().get_mut(&run.id) {
                    entry.thread = Some(thread);
                }
            }
            Err(e) => {
                self.live.test_runs().remove(&run.id);
                return Err(fail(format!("cannot start the run: {e}")));
            }
        }
        self.show_run(&run.id)
    }

    /// The VM of a persistent run and its guest family: a running VM of
    /// the user's, with guest access, that no run is using.
    fn persistent_vm(&self, reference: &str, preserve: bool) -> Result<(VmRecord, Family)> {
        if preserve {
            return Err(ControllerError::invalid(
                "preserve keeps a run's new VM; a run on an existing VM leaves it alone anyway",
            ));
        }
        let store = self.store();
        let vm = Self::find_vm(&store, reference)?;
        if vm.run_id.is_some() {
            return Err(ControllerError::invalid(format!(
                "VM {:?} was made by a test run; run on one of your own VMs",
                vm.config.name
            )));
        }
        if let Some(run) = store.active_run_of_vm(&vm.id)? {
            return Err(ControllerError::InvalidState(format!(
                "VM {:?} is in use by test run {}",
                vm.config.name,
                &run[..8]
            )));
        }
        if vm.state != VmState::Running {
            return Err(ControllerError::InvalidState(format!(
                "VM {:?} is {}; start it first (`avm vm start`), a run on an existing VM \
                 does not start or stop it",
                vm.config.name, vm.state
            )));
        }
        if vm.config.live_iso.is_some() {
            return Err(ControllerError::invalid(format!(
                "VM {:?} boots an ISO template: {}",
                vm.config.name,
                crate::guest::LIVE_ISO_COMMANDS
            )));
        }
        if vm.config.guest.is_none() {
            return Err(ControllerError::invalid(format!(
                "VM {:?} has no guest access; runs need a VM made from a template",
                vm.config.name
            )));
        }
        let family = match vm.config.guest_os {
            avm_domain::GuestOs::Linux => Family::Linux,
            avm_domain::GuestOs::Windows10 | avm_domain::GuestOs::Windows11 => Family::Windows,
            avm_domain::GuestOs::Other => {
                return Err(ControllerError::invalid(format!(
                    "VM {:?} has guest OS \"other\"; suites run on Linux and Windows guests",
                    vm.config.name
                )));
            }
        };
        Ok((vm, family))
    }

    /// A run by id or unique id prefix of at least [`MIN_RUN_PREFIX`]
    /// characters: `test cancel` and `test delete-run` take one, and a
    /// one-character typo must not reach the only run that starts with it.
    pub(crate) fn find_run(store: &Store, reference: &str) -> Result<RunRecord> {
        if let Some(run) = store.run(reference)? {
            return Ok(run);
        }
        if reference.chars().count() < MIN_RUN_PREFIX {
            return Err(ControllerError::NotFound(format!(
                "no test run {reference:?} (an id prefix needs at least {MIN_RUN_PREFIX} characters)"
            )));
        }
        let mut found = store.runs_with_prefix(reference)?;
        match found.len() {
            0 => Err(ControllerError::NotFound(format!(
                "no test run {reference:?}"
            ))),
            1 => Ok(found.remove(0)),
            n => Err(ControllerError::invalid(format!(
                "{n} test runs have ids starting with {reference:?}; give more characters"
            ))),
        }
    }

    fn run_view(&self, store: &Store, run: RunRecord, steps: bool) -> Result<RunView> {
        let dir = self
            .layout
            .run_dir(&run.id)
            .map_err(|e| ControllerError::Internal(e.to_string()))?;
        let mut targets = Vec::new();
        for t in run.targets {
            let pictures = if steps && run.state.is_final() {
                pictures(&dir, &target_dir(t.idx, &t.name))
            } else {
                Vec::new()
            };
            let steps = if steps {
                store
                    .run_steps(&run.id, t.idx)?
                    .into_iter()
                    .map(step_view)
                    .collect()
            } else {
                Vec::new()
            };
            targets.push(RunTargetView {
                idx: t.idx,
                name: t.name,
                template: t.template_ref,
                template_id: t.template_id,
                vm_id: t.vm_id,
                vm_name: t.vm_name,
                state: t.state,
                error: t.error,
                vm_preserved: t.vm_preserved,
                started_ms: t.started_ms,
                finished_ms: t.finished_ms,
                helpers: t
                    .helpers
                    .into_iter()
                    .map(|h| RunHelperView {
                        name: h.name,
                        template: h.template_ref,
                        template_id: h.template_id,
                        vm_id: h.vm_id,
                        vm_name: h.vm_name,
                    })
                    .collect(),
                steps,
                pictures,
            });
        }
        Ok(RunView {
            id: run.id,
            suite_name: run.suite_name,
            spec_hash: run.spec_hash,
            suite_file: run.suite_file,
            project_dir: run.project_dir,
            mode: run.mode,
            preserve: run.preserve,
            state: run.state,
            client: run.client,
            error: run.error,
            created_ms: run.created_ms,
            started_ms: run.started_ms,
            finished_ms: run.finished_ms,
            report: Some(dir.join(crate::reports::REPORT_JSON)).filter(|p| p.is_file()),
            junit: Some(dir.join(crate::reports::JUNIT_XML)).filter(|p| p.is_file()),
            html: Some(dir.join(crate::reports::REPORT_HTML)).filter(|p| p.is_file()),
            dir,
            targets,
        })
    }

    /// A run with its targets and steps.
    pub fn show_run(&self, reference: &str) -> Result<RunView> {
        let store = self.store();
        let run = Self::find_run(&store, reference)?;
        self.run_view(&store, run, true)
    }

    /// The most recent runs, newest first, without their steps.
    pub fn list_runs(&self, limit: Option<u32>) -> Result<Vec<RunView>> {
        let limit = limit.unwrap_or(DEFAULT_RUN_LIST).clamp(1, MAX_RUN_LIST);
        let store = self.store();
        store
            .list_runs(limit)?
            .into_iter()
            .map(|r| self.run_view(&store, r, false))
            .collect()
    }

    /// Subscribes to a run's events. `None` when the run has already ended
    /// (its record has the outcome).
    pub fn watch_run(&self, reference: &str) -> Result<(String, Option<Receiver<RunEvent>>)> {
        let id = Self::find_run(&self.store(), reference)?.id;
        let mut runs = self.live.test_runs();
        let Some(job) = runs.get_mut(&id) else {
            return Ok((id, None));
        };
        let (tx, rx) = channel();
        job.watchers.push(tx);
        Ok((id, Some(rx)))
    }

    /// Cancels a run that has not ended: its running command or transfer
    /// ends at once, its remaining steps and targets are cancelled, and its
    /// VMs are deleted (preserve does not apply). Returns at once; watchers
    /// see the run end.
    pub fn cancel_run(&self, client: &Caller, reference: &str) -> Result<RunView> {
        let mut store = self.store();
        let found = Self::find_run(&store, reference);
        let target = found.as_ref().ok().map(|r| format!("run:{}", r.id));
        let id = self.audited(&mut store, client, "test.cancel", target, |_| {
            let run = found?;
            let runs = self.live.test_runs();
            let Some(job) = runs.get(&run.id) else {
                return Err(ControllerError::InvalidState(format!(
                    "test run {} has already ended ({})",
                    &run.id[..8],
                    run.state
                )));
            };
            job.cancel.store(true, Ordering::SeqCst);
            Ok((run.id, None, None))
        })?;
        drop(store);
        self.show_run(&id)
    }

    /// vCPUs and memory of active VMs that are not jobs of the scheduler:
    /// the user's VMs and kept VMs of ended runs.
    fn in_use_outside(&self) -> InUse {
        let store = self.store();
        let vms = match store.list_vms() {
            Ok(v) => v,
            Err(e) => {
                eprintln!("avm-controller: cannot list VMs for the scheduler: {e}");
                return InUse::default();
            }
        };
        let mut used = InUse::default();
        for vm in vms.iter().filter(|v| v.state.is_active()) {
            let scheduled =
                vm.run_id.is_some() && store.active_run_of_vm(&vm.id).ok().flatten().is_some();
            if !scheduled {
                used.vcpus = used.vcpus.saturating_add(vm.config.vcpus);
                used.ram_bytes = used
                    .ram_bytes
                    .saturating_add(u64::from(vm.config.memory_mib) << 20);
            }
        }
        used
    }

    /// Queues a target job and blocks until the ceilings let it start.
    /// `on_wait` hears why it waits. Every slot is given back with
    /// [`Controller::release_slot`].
    pub(crate) fn acquire_slot(
        &self,
        need: Need,
        cancel: &AtomicBool,
        on_wait: &mut dyn FnMut(&str),
    ) -> std::result::Result<u64, SlotError> {
        let ticket = {
            let mut s = self.live.slots();
            s.next += 1;
            let t = s.next;
            s.queue.push_back(t);
            t
        };
        loop {
            if cancel.load(Ordering::SeqCst) {
                self.live.slots().queue.retain(|t| *t != ticket);
                self.live.slots_changed.notify_all();
                return Err(SlotError::Cancelled);
            }
            // Measured without the queue's lock (the store has its own).
            let ceilings = self
                .ceilings()
                .unwrap_or_else(|_| crate::settings::host_defaults());
            let outside = self.in_use_outside();
            let free = free_disk_bytes(self.layout.root()).unwrap_or(u64::MAX);
            let reason = {
                let mut s = self.live.slots();
                if s.queue.front() == Some(&ticket) {
                    let used = InUse {
                        jobs: s.running.len() as u32,
                        vcpus: s
                            .running
                            .values()
                            .fold(outside.vcpus, |a, n| a.saturating_add(n.vcpus)),
                        ram_bytes: s
                            .running
                            .values()
                            .fold(outside.ram_bytes, |a, n| a.saturating_add(n.ram_bytes)),
                    };
                    match fits(need, used, &ceilings, free) {
                        Fit::Now => {
                            s.queue.pop_front();
                            s.running.insert(ticket, need);
                            drop(s);
                            self.live.slots_changed.notify_all();
                            return Ok(ticket);
                        }
                        Fit::Never(why) => {
                            s.queue.pop_front();
                            drop(s);
                            self.live.slots_changed.notify_all();
                            return Err(SlotError::Never(why));
                        }
                        Fit::Wait(why) => why,
                    }
                } else {
                    "waiting for earlier test targets in the queue".to_owned()
                }
            };
            on_wait(&reason);
            let s = self.live.slots();
            let _ = self
                .live
                .slots_changed
                .wait_timeout(s, SLOT_POLL)
                .unwrap_or_else(|p| p.into_inner());
        }
    }

    /// Gives a job's slot back and wakes the waiting jobs.
    pub(crate) fn release_slot(&self, ticket: u64) {
        self.live.slots().running.remove(&ticket);
        self.live.slots_changed.notify_all();
    }

    /// Crash recovery (ADR-0024): a run still queued or running belongs to
    /// a controller that ended. It becomes ERROR with its open targets.
    /// Its VMs are deleted, unless the target failed or errored and the
    /// run preserves such VMs. Returns the ids of the recovered runs.
    pub(crate) fn recover_runs(&self) -> Result<Vec<String>> {
        const WHY: &str = "the controller (avmd) ended during the run";
        let mut store = self.store();
        let mut recovered = Vec::new();
        for run in store.unfinished_runs()? {
            let preserve = run.preserve
                || serde_json::from_str::<serde_json::Value>(&run.spec_json)
                    .is_ok_and(|s| s["preserve_on_failure"] == true);
            for t in &run.targets {
                if !t.state.is_final() {
                    store.set_target_state(&run.id, t.idx, TargetState::Error, Some(WHY))?;
                }
            }
            let mut kept = 0;
            let mut deleted = 0;
            let mut named = BTreeSet::new();
            let targets = match run.mode {
                // The user's VM stays as it is.
                RunMode::Persistent => Vec::new(),
                RunMode::Ephemeral => store.run(&run.id)?.map(|r| r.targets).unwrap_or_default(),
            };
            for t in targets {
                let ids = t.helpers.iter().filter_map(|h| h.vm_id.as_ref());
                let mut vms = Vec::new();
                for id in t.vm_id.iter().chain(ids) {
                    named.insert(id.clone());
                    vms.extend(store.vm(id)?);
                }
                if vms.is_empty() {
                    continue;
                }
                let unsuccessful = matches!(t.state, TargetState::Error | TargetState::Failed);
                if preserve && unsuccessful {
                    store.set_target_preserved(&run.id, t.idx)?;
                    kept += vms.len();
                } else {
                    for vm in vms {
                        self.remove_vm(&mut store, vm, false)?;
                        deleted += 1;
                    }
                }
            }
            // One that was being made: no target names it yet.
            for id in store.vms_of_run(&run.id)? {
                if !named.contains(&id)
                    && let Some(vm) = store.vm(&id)?
                {
                    self.remove_vm(&mut store, vm, false)?;
                    deleted += 1;
                }
            }
            store.set_run_state(&run.id, RunState::Error, Some(WHY))?;
            store.append_audit(&avm_storage::AuditEvent {
                client: ClientKind::Avmd,
                client_detail: None,
                action: "test.recover".into(),
                target: Some(format!("run:{}", run.id)),
                ok: true,
                detail: Some(format!("{WHY}; {deleted} VM(s) deleted, {kept} kept")),
            })?;
            recovered.push(run.id);
        }
        drop(store);
        for id in &recovered {
            if let Err(e) = self.write_run_report(id) {
                eprintln!("avm-controller: {e}");
            }
        }
        Ok(recovered)
    }

    /// Runs of this controller that have not ended; `avmd` stays up while
    /// there are any.
    pub fn active_runs(&self) -> usize {
        self.live
            .test_runs()
            .values()
            .filter(|j| j.thread.as_ref().is_none_or(|t| !t.is_finished()))
            .count()
    }
}

/// A run on its thread.
struct RunWork {
    ctl: Arc<Controller>,
    run_id: String,
    client: Caller,
    suite: Suite,
    families: Vec<Family>,
    /// The helpers' families, in the suite's order.
    helper_families: Vec<Family>,
    /// What each target's VMs take together, for the scheduler.
    needs: Vec<Need>,
    /// The target runs on the user's VM (persistent mode).
    persistent: bool,
    project_dir: Option<PathBuf>,
    /// The files with excerpts of the screen, as they were when the run was
    /// submitted.
    excerpts: Arc<Excerpts>,
    preserve: bool,
    dir: PathBuf,
    cancel: Arc<AtomicBool>,
    /// Artifact bytes this run has downloaded, against `max_artifact_bytes`.
    artifact_bytes: AtomicU64,
}

/// How one target ended, for the run's outcome.
struct TargetEnd {
    state: TargetState,
    error: Option<String>,
}

impl RunWork {
    /// One target: wait for the scheduler, then run it.
    fn run_target_job(&self, idx: u32, max_artifact_bytes: u64) -> TargetEnd {
        let ctl = &self.ctl;
        let i = idx as usize;
        let name = self.suite.targets[i].name().to_owned();
        let plan = plan_target(
            &self.suite,
            self.families[i],
            &self.helper_families,
            self.project_dir.as_deref(),
            self.preserve && !self.persistent,
        );
        let dir_name = target_dir(idx, &name);
        let mut observer = Recorder {
            ctl,
            run_id: &self.run_id,
            idx,
            name: &name,
            logs_dir: self.dir.join("logs").join(&dir_name),
            files: None,
            started_ms: 0,
        };
        let mut last = String::new();
        let slot = ctl.acquire_slot(self.needs[i], &self.cancel, &mut |why| {
            if why != last {
                last = why.to_owned();
                observer.publish(RunEvent::Waiting {
                    run_id: self.run_id.clone(),
                    target: idx,
                    name: name.clone(),
                    reason: why.to_owned(),
                });
            }
        });
        let ticket = match slot {
            Ok(t) => Some(t),
            // A cancelled target runs through the engine, which only
            // records it as cancelled.
            Err(SlotError::Cancelled) => None,
            Err(SlotError::Never(why)) => {
                let why = format!("it can never start: {why}");
                observer.state(TargetState::Error, Some(&why));
                return TargetEnd {
                    state: TargetState::Error,
                    error: Some(why),
                };
            }
        };
        let mut driver = TargetDriver {
            ctl,
            run_id: &self.run_id,
            idx,
            client: &self.client,
            helpers: self.suite.helpers.iter().map(|h| h.name.as_str()).collect(),
            vms: Vec::new(),
            at: 0,
            network: None,
            without_power: BTreeSet::new(),
            persistent: self.persistent,
            artifacts_dir: self.dir.join("artifacts").join(&dir_name),
            cancel: &self.cancel,
            artifact_bytes: &self.artifact_bytes,
            max_artifact_bytes,
            session: None,
            serial_login: false,
            from_disk: false,
            has_project: plan.upload.is_some(),
            excerpts: Arc::clone(&self.excerpts),
        };
        let outcome = run_target(&plan, &mut driver, &mut observer);
        if let Some(session) = driver.session.take() {
            session.close();
        }
        if let Some(t) = ticket {
            ctl.release_slot(t);
        }
        TargetEnd {
            state: outcome.state,
            error: outcome.error,
        }
    }

    fn run(self) {
        let ctl = &self.ctl;
        let started = ctl
            .store()
            .set_run_state(&self.run_id, RunState::Running, None);
        let mut states = Vec::new();
        let mut first_error = None;
        if let Err(e) = started {
            first_error = Some(format!("cannot start the run: {e}"));
            states.push(TargetState::Error);
        } else {
            let max_artifacts = ctl
                .ceilings()
                .map(|c| c.max_artifact_bytes)
                .unwrap_or(u64::MAX);
            // Every target is a job of its own; the scheduler decides when
            // each starts (ADR-0025).
            let this = &self;
            let ends: Vec<TargetEnd> = std::thread::scope(|scope| {
                let jobs: Vec<_> = (0..self.families.len())
                    .map(|i| {
                        let name = format!("avm-run-{}-{i}", &self.run_id[..8]);
                        std::thread::Builder::new()
                            .name(name)
                            .spawn_scoped(scope, move || {
                                this.run_target_job(i as u32, max_artifacts)
                            })
                    })
                    .collect();
                jobs.into_iter()
                    .map(|j| match j.map(|h| h.join()) {
                        Ok(Ok(end)) => end,
                        Ok(Err(_)) => TargetEnd {
                            state: TargetState::Error,
                            error: Some("the target's thread failed".into()),
                        },
                        Err(e) => TargetEnd {
                            state: TargetState::Error,
                            error: Some(format!("cannot start the target: {e}")),
                        },
                    })
                    .collect()
            });
            for (i, end) in ends.into_iter().enumerate() {
                if let (Some(e), None) = (&end.error, &first_error) {
                    let name = self.suite.targets[i].name();
                    first_error = Some(format!("target {name:?}: {e}"));
                }
                states.push(end.state);
            }
        }
        let state = run_state(&states);
        if let Err(e) = ctl
            .store()
            .set_run_state(&self.run_id, state, first_error.as_deref())
        {
            eprintln!(
                "avm-controller: cannot record the end of run {}: {e}",
                self.run_id
            );
        }
        if let Err(e) = ctl.write_run_report(&self.run_id) {
            eprintln!("avm-controller: {e}");
        }
        let _ = ctl.audit_result(
            &self.client,
            "test.finish",
            Some(format!("run:{}", self.run_id)),
            Ok(()),
            Some(format!(
                "{}{}",
                state,
                first_error
                    .as_deref()
                    .map(|e| format!(": {e}"))
                    .unwrap_or_default()
            )),
        );
        ctl.tidy_runs();
        ctl.live.publish_run(
            &self.run_id,
            &RunEvent::Finished {
                run_id: self.run_id.clone(),
                state,
                error: first_error,
            },
        );
        // Dropping the job closes the watchers' channels.
        ctl.live.test_runs().remove(&self.run_id);
    }
}

/// The `project_sha256` of a target whose suite has no project.
const NO_PROJECT: &str = "none";

/// The engine's view of one target's VM and guest.
struct TargetDriver<'a> {
    ctl: &'a Controller,
    run_id: &'a str,
    idx: u32,
    client: &'a Caller,
    /// The names of the helpers, and the target's VMs: its own, then those
    /// of the helpers (ADR-0041).
    helpers: Vec<&'a str>,
    vms: Vec<String>,
    /// The place in `vms` of the one that is being worked on.
    at: usize,
    /// Connects the VMs while they run; only with helpers.
    network: Option<avm_vm::switch::Switch>,
    /// The places in `vms` of those whose power the suite has cut.
    without_power: BTreeSet<usize>,
    /// Persistent mode: the VM is the user's; it is used, never created,
    /// started, stopped or deleted.
    persistent: bool,
    artifacts_dir: PathBuf,
    cancel: &'a AtomicBool,
    /// Artifact bytes of the whole run so far, and the run's limit.
    artifact_bytes: &'a AtomicU64,
    max_artifact_bytes: u64,
    /// An ISO target with a login: the logged-in serial shell.
    session: Option<crate::serialshell::SerialSession>,
    /// Whether this target has a serial console login: then everything in
    /// the guest goes over `session`, never over SSH.
    serial_login: bool,
    /// An ISO target that a `boot: disk` step started from its disk.
    from_disk: bool,
    /// The suite has a project, whose digest is known once it is uploaded.
    has_project: bool,
    excerpts: Arc<Excerpts>,
}

impl TargetDriver<'_> {
    /// How many boots the VM has had (`None`: it is gone).
    fn boots(&self) -> Option<u32> {
        let commands = self.vm_commands().ok()?;
        let (tx, rx) = channel();
        commands.send(avm_vm::supervisor::Command::Boots(tx)).ok()?;
        rx.recv_timeout(crate::lifecycle::COMMAND_TIMEOUT).ok()
    }

    /// Fails a wait once the live ISO rebooted since `boot`. A system on a
    /// disk has no session to lose and may reboot.
    fn rebooted_since(&self, boot: Option<u32>) -> Option<String> {
        if self.from_disk {
            return None;
        }
        match (boot, self.boots()) {
            (Some(was), Some(now)) if now != was && matches!(self.live_iso(), Ok(Some(_))) => {
                Some(crate::serialshell::REBOOTED.to_owned())
            }
            _ => None,
        }
    }

    /// Logs in on a login ISO target's serial console, once it is ready.
    fn log_in(
        &mut self,
        live: &avm_domain::LiveIso,
        timeout_secs: u32,
    ) -> std::result::Result<(), String> {
        let Some(user) = &live.login_user else {
            return Ok(());
        };
        let password = self
            .ctl
            .store()
            .template_login(&live.template_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| {
                "the ISO template's login password is missing; create the template again".to_owned()
            })?;
        let commands = self.vm_commands()?;
        let line = {
            let (tx, rx) = channel();
            commands
                .send(avm_vm::supervisor::Command::SerialLine(tx))
                .map_err(|_| "the VM stopped".to_owned())?;
            rx.recv_timeout(crate::lifecycle::COMMAND_TIMEOUT)
                .ok()
                .flatten()
                .ok_or_else(|| "the VM has no second serial line".to_owned())?
        };
        let cancel = self.cancel;
        let session = crate::serialshell::SerialSession::login(
            &line,
            Box::new(move || {
                let (tx, rx) = channel();
                commands.send(avm_vm::supervisor::Command::Boots(tx)).ok()?;
                rx.recv_timeout(crate::lifecycle::COMMAND_TIMEOUT).ok()
            }),
            user,
            &password,
            Instant::now() + Duration::from_secs(timeout_secs.into()),
            &|| !cancel.load(Ordering::SeqCst),
        )
        .map_err(|why| format!("logging in on the serial console: {why}"))?;
        self.session = Some(session);
        self.serial_login = true;
        Ok(())
    }

    /// A step's command as the serial shell takes it.
    fn shell_command(
        step: &PlannedStep,
    ) -> std::result::Result<avm_guest::serialshell::ShellCommand, String> {
        use avm_guest::serialshell::{ScriptShell, ShellCommand};
        let (argv, script) = match &step.command {
            Command::Run { program, args } => {
                let mut argv = vec![program.clone()];
                argv.extend(args.iter().cloned());
                (Some(argv), None)
            }
            Command::Script { shell, text } => {
                let shell = match shell {
                    avm_test_spec::Shell::Sh => ScriptShell::Sh,
                    avm_test_spec::Shell::Bash => ScriptShell::Bash,
                    avm_test_spec::Shell::Powershell => {
                        return Err("ISO targets run sh and bash only".into());
                    }
                };
                (None, Some((text.clone(), shell)))
            }
            other => return Err(format!("not a guest command: {other:?}")),
        };
        Ok(ShellCommand {
            argv,
            script,
            cwd: step.cwd.clone(),
            env: step
                .env
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        })
    }

    /// Runs a command in the serial shell.
    fn exec_in_session(
        &mut self,
        cmd: &avm_guest::serialshell::ShellCommand,
        timeout_secs: u32,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> std::result::Result<ExecDone, String> {
        let started = Instant::now();
        let cancel = self.cancel;
        let session = self.session.as_mut().ok_or(SESSION_LOST)?;
        let done = session.run(
            cmd,
            Duration::from_secs(timeout_secs.into()),
            &|| !cancel.load(Ordering::SeqCst),
            output,
        );
        let seconds = started.elapsed().as_secs_f64();
        self.audit_session_command(cmd, &done, seconds)?;
        let done = match done {
            Ok(done) => done,
            Err(why) => {
                // The shell is gone with it.
                self.session = None;
                return Err(why);
            }
        };
        if done.cancelled {
            return Err("the command was cancelled".into());
        }
        Ok(ExecDone {
            exit_code: done.exit_code,
            timed_out: done.timed_out,
            seconds,
        })
    }

    /// The audit entry of a command on the serial console, as
    /// `guest.exec` writes one.
    fn audit_session_command(
        &self,
        cmd: &avm_guest::serialshell::ShellCommand,
        done: &std::result::Result<crate::serialshell::ShellDone, String>,
        seconds: f64,
    ) -> std::result::Result<(), String> {
        use avm_guest::serialshell::ScriptShell;
        let argv = cmd.argv.as_deref().unwrap_or_default();
        let program = match &cmd.script {
            // A script is like arguments: it may hold secrets.
            Some((_, ScriptShell::Sh)) => "<sh script>".to_owned(),
            Some((_, ScriptShell::Bash)) => "<bash script>".to_owned(),
            None => crate::exec::audited_program(argv.first().map_or("", String::as_str)),
        };
        let (ok, how) = match done {
            Ok(d) if d.cancelled => (false, "cancelled".to_owned()),
            Ok(d) if d.timed_out => (false, "timed out".to_owned()),
            Ok(d) => (
                true,
                format!("exited with code {}", d.exit_code.unwrap_or(-1)),
            ),
            Err(e) => (false, e.clone()),
        };
        let detail = format!(
            "program {program:?}, {} argument(s), {how}, {seconds:.1} s, serial console",
            argv.len().saturating_sub(1)
        );
        let failed = ControllerError::Failed(detail.clone());
        self.ctl
            .audit_result(
                self.client,
                "guest.exec",
                crate::vm_target(self.vm()?),
                if ok { Ok(()) } else { Err(&failed) },
                Some(detail),
            )
            .map_err(|e| e.to_string())
    }

    /// Runs a transfer on the serial console of an ISO target.
    fn transfer_in_session(
        &mut self,
        transfer: impl FnOnce(
            &Controller,
            &Caller,
            &mut crate::serialshell::SerialSession,
            &str,
            &dyn Fn() -> bool,
        ) -> Result<crate::TransferResult>,
    ) -> std::result::Result<Result<crate::TransferResult>, String> {
        let vm = self.vm()?.to_owned();
        let (ctl, client, cancel) = (self.ctl, self.client, self.cancel);
        let session = self.session.as_mut().ok_or(SESSION_LOST)?;
        let result = transfer(ctl, client, session, &vm, &|| {
            !cancel.load(Ordering::SeqCst)
        });
        if session.is_broken() {
            self.session = None;
        }
        Ok(result)
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    /// The command of a step, as `guest.exec` takes it.
    fn exec_request(
        &self,
        step: &PlannedStep,
        timeout_secs: u32,
    ) -> std::result::Result<GuestExec, String> {
        let (program, args, shell) = match &step.command {
            Command::Run { program, args } => (program.clone(), args.clone(), None),
            Command::Script { shell, text } => (
                text.clone(),
                Vec::new(),
                Some(match shell {
                    avm_test_spec::Shell::Sh => ExecShell::Sh,
                    avm_test_spec::Shell::Powershell => ExecShell::Powershell,
                    avm_test_spec::Shell::Bash => ExecShell::Bash,
                }),
            ),
            // Serial, screenshot and keys steps run from the host.
            other => return Err(format!("not a guest command: {other:?}")),
        };
        Ok(GuestExec {
            vm: self.vm()?.to_owned(),
            program,
            args,
            cwd: step.cwd.clone(),
            env: step.env.clone(),
            timeout_secs: Some(timeout_secs),
            stream: true,
            shell,
        })
    }

    fn actor(&self) -> Actor<'_> {
        Actor::Run(self.run_id)
    }

    fn vm(&self) -> std::result::Result<&str, String> {
        self.vms
            .get(self.at)
            .map(String::as_str)
            .ok_or_else(|| "the target has no VM".to_owned())
    }

    /// Turns to the VM of a step or an artifact.
    fn turn_to(&mut self, on: Option<&str>) -> std::result::Result<(), String> {
        self.at = match on {
            None => 0,
            Some(name) => {
                1 + self
                    .helpers
                    .iter()
                    .position(|h| *h == name)
                    .ok_or_else(|| format!("the target has no helper {name:?}"))?
            }
        };
        Ok(())
    }

    /// Does the same to every VM of the target. A failure says which one it
    /// was; `all` goes on to the others after one.
    fn each_vm(
        &mut self,
        all: bool,
        mut act: impl FnMut(&mut Self) -> std::result::Result<(), String>,
    ) -> std::result::Result<(), String> {
        let mut result = Ok(());
        for at in 0..self.vms.len() {
            self.at = at;
            if let Err(e) = act(self) {
                result = result.and(Err(self.of_vm(at, e)));
                if !all {
                    break;
                }
            }
        }
        self.at = 0;
        result
    }

    /// `why` with the helper it is about.
    fn of_vm(&self, at: usize, why: String) -> String {
        match at.checked_sub(1).and_then(|h| self.helpers.get(h)) {
            Some(name) => format!("helper {name:?}: {why}"),
            None => why,
        }
    }

    /// The port of the current VM on the test network, if there is one.
    fn test_port(&self) -> Option<u8> {
        (!self.helpers.is_empty()).then(|| u8::try_from(self.at).unwrap_or(u8::MAX))
    }

    /// Windows guests have no cloud-init: they get their address on the
    /// test network once they can be reached.
    fn join_network(&self, timeout_secs: u32) -> std::result::Result<(), String> {
        let Some(port) = self.test_port() else {
            return Ok(());
        };
        if !self.vm_is_windows()? {
            return Ok(());
        }
        let helpers = self
            .ctl
            .store()
            .run(self.run_id)
            .map_err(|e| e.to_string())?
            .and_then(|r| r.targets.into_iter().find(|t| t.idx == self.idx))
            .ok_or("the run's target vanished")?
            .helpers;
        let script = crate::runs::test_network(port, &helpers).windows_script();
        self.set_up(script, ExecShell::Powershell, timeout_secs)
            .map_err(|e| format!("it did not join the test network; {e}"))
    }

    /// Runs a script of A-VM's own in the current VM.
    fn set_up(
        &self,
        script: String,
        shell: ExecShell,
        timeout_secs: u32,
    ) -> std::result::Result<(), String> {
        let req = GuestExec {
            vm: self.vm()?.to_owned(),
            program: script,
            args: Vec::new(),
            cwd: None,
            env: BTreeMap::new(),
            timeout_secs: Some(timeout_secs.min(SET_UP_TIMEOUT_SECS)),
            stream: true,
            shell: Some(shell),
        };
        let cancel = self.cancel;
        let mut printed = Vec::new();
        let done = self
            .ctl
            .exec_guest_as(self.client, self.actor(), &req, &mut |event| {
                if let ExecEvent::Output { data, .. } = event
                    && printed.len() < MAX_SET_UP_OUTPUT
                {
                    printed.extend_from_slice(data);
                }
                !cancel.load(Ordering::SeqCst)
            })
            .map_err(|e| e.to_string())?;
        if (done.outcome, done.exit_code) == (ExecOutcome::Exited, Some(0)) {
            return Ok(());
        }
        // The script's output is in the guest's own words.
        Err(format!(
            "in the guest: {}",
            String::from_utf8_lossy(&printed).trim()
        ))
    }

    /// Refuses what needs a VM whose power the suite has cut.
    fn has_power(&self) -> std::result::Result<(), String> {
        if self.without_power.contains(&self.at) {
            return Err(
                "the VM is stopped, its power was cut; `power: restore` starts it again".into(),
            );
        }
        Ok(())
    }

    /// What the helpers are made of, for the report and the history.
    fn helpers_environment(&self) -> serde_json::Map<String, serde_json::Value> {
        let records = match self.ctl.store().run(self.run_id) {
            Ok(Some(run)) => run.targets,
            _ => return serde_json::Map::new(),
        };
        let target = records.into_iter().find(|t| t.idx == self.idx);
        let mut out = serde_json::Map::new();
        for h in target.map(|t| t.helpers).unwrap_or_default() {
            let mut env = serde_json::Map::new();
            if let Some(sha512) = &h.template_sha512 {
                env.insert("template_sha512".into(), sha512.clone().into());
            }
            if let Some(v) = h.vm_id.and_then(|vm| self.ctl.show_vm(&vm).ok()) {
                env.extend(vm_environment(&v.config));
            }
            out.insert(h.name, env.into());
        }
        out
    }

    fn vm_state(&self) -> std::result::Result<VmState, String> {
        Ok(self
            .ctl
            .show_vm(self.vm()?)
            .map_err(|e| e.to_string())?
            .state)
    }

    /// Records what the target runs on, for its report (R-011). A value
    /// that cannot be read is left out.
    fn record_environment(&self, vm: &str) {
        let mut env = serde_json::Map::new();
        if let Ok(v) = self.ctl.show_vm(vm) {
            let c = &v.config;
            env.extend(vm_environment(c));
            if let Some(live) = &c.live_iso {
                env.insert("iso_sha256".into(), live.iso_sha256.clone().into());
            }
        }
        if let Ok(r) = self.ctl.runtimes.current() {
            env.insert("qemu_version".into(), r.version.into());
            env.insert("runtime_managed".into(), r.managed.into());
            if let Some(m) = r.manifest_id {
                env.insert("runtime_manifest".into(), m.into());
            }
        }
        if let Ok(h) = self.ctl.backend.host() {
            env.insert("accelerator".into(), h.accelerator.as_str().into());
        }
        if !self.has_project {
            env.insert("project_sha256".into(), NO_PROJECT.into());
        }
        if let Some(digest) = self.excerpts.digest() {
            env.insert("pictures_sha256".into(), digest.into());
        }
        let helpers = self.helpers_environment();
        if !helpers.is_empty() {
            env.insert("helpers".into(), helpers.into());
        }
        let json = serde_json::Value::Object(env).to_string();
        if let Err(e) = self
            .ctl
            .store()
            .set_target_environment(self.run_id, self.idx, &json)
        {
            eprintln!("avm-controller: cannot record the target's environment: {e}");
        }
    }

    /// Presses the power button; the VM is forced off after
    /// [`STOP_TIMEOUT_SECS`].
    fn power_off(&self, vm: &str) -> std::result::Result<(), String> {
        let req = ShutdownVm {
            vm: vm.to_owned(),
            timeout_secs: STOP_TIMEOUT_SECS,
            force_after_timeout: true,
        };
        if self
            .ctl
            .shutdown_vm_as(self.client, self.actor(), &req)
            .is_err()
            && self.vm_state()?.is_active()
        {
            // It did not take the request; force it.
            self.ctl
                .force_stop_vm_as(self.client, self.actor(), vm)
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// The live ISO the target's VM boots, if it does.
    fn live_iso(&self) -> std::result::Result<Option<avm_domain::LiveIso>, String> {
        Ok(self
            .ctl
            .show_vm(self.vm()?)
            .map_err(|e| e.to_string())?
            .config
            .live_iso)
    }

    /// The VM's serial log, for serial waits and the artifacts.
    fn serial_log(&self) -> std::result::Result<PathBuf, String> {
        let vm_dir = self
            .ctl
            .layout
            .vm_dir(self.vm()?)
            .map_err(|e| e.to_string())?;
        self.ctl
            .backend
            .log_files(&vm_dir)
            .into_iter()
            .find(|f| f.name == "serial")
            .map(|f| f.path)
            .ok_or_else(|| "the VM has no serial log".to_owned())
    }

    /// Copies an ISO target's serial logs to its artifacts, before its VM
    /// goes: `serial.log`, and `console.log` of the serial console login
    /// (passwords already replaced). A missing log is not an error.
    fn keep_serial_log(&self) {
        if !self.from_disk && !matches!(self.live_iso(), Ok(Some(_))) {
            return;
        }
        self.copy_serial_logs("serial.log", "console.log");
    }

    /// Copies the VM's serial logs to the artifacts under these names.
    fn copy_serial_logs(&self, serial_name: &str, console_name: &str) {
        let Ok(from) = self.serial_log() else { return };
        let console = from.with_file_name(avm_vm::serialline::CONSOLE_LOG);
        for (from, name) in [(from, serial_name), (console, console_name)] {
            if !from.is_file() {
                continue;
            }
            let to = self.artifacts_dir.join(name);
            let copied = std::fs::create_dir_all(&self.artifacts_dir)
                .and_then(|()| std::fs::copy(&from, &to));
            match copied {
                Ok(bytes) => {
                    self.artifact_bytes.fetch_add(bytes, Ordering::SeqCst);
                }
                Err(e) => eprintln!(
                    "avm-controller: cannot keep the {name} of run {}: {e}",
                    self.run_id
                ),
            }
        }
    }

    /// The supervisor's command channel of the running VM.
    fn vm_commands(&self) -> std::result::Result<Sender<avm_vm::supervisor::Command>, String> {
        self.ctl
            .live
            .commands(self.vm()?)
            .ok_or_else(|| "the VM stopped".to_owned())
    }

    /// Saves the screen to `path`.
    fn screendump(&self, path: &Path) -> std::result::Result<(), String> {
        let commands = self.vm_commands()?;
        let path = path.to_path_buf();
        avm_vm::supervisor::request(
            &commands,
            |reply| avm_vm::supervisor::Command::Screendump { path, reply },
            crate::lifecycle::COMMAND_TIMEOUT,
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
    }

    /// The file for a picture among the target's artifacts. A second one of
    /// the same name gets a number and leaves the first as it is.
    fn picture_file(&self, name: &str) -> std::io::Result<String> {
        std::fs::create_dir_all(&self.artifacts_dir)?;
        let free = |file: &String| !self.artifacts_dir.join(file).exists();
        let first = format!("screenshot-{name}.png");
        if free(&first) {
            return Ok(first);
        }
        let mut more = (2..).map(|n: u32| format!("screenshot-{name}-{n}.png"));
        Ok(more.find(free).expect("some number is free"))
    }

    /// Keeps the screen as a picture `name` with the target's artifacts, for
    /// a wait that failed; the file name, or `None` without a screen.
    fn keep_failure_screen(&self, name: &str) -> Option<String> {
        let file = self.picture_file(name).ok()?;
        let path = self.artifacts_dir.join(&file);
        self.screendump(&path).ok()?;
        let bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        self.artifact_bytes.fetch_add(bytes, Ordering::SeqCst);
        Some(file)
    }

    /// A step failed: keeps the screen and says where, in the step's output.
    fn keep_picture_of(&self, step: &str, timed_out: bool, output: &mut dyn FnMut(Stream, &[u8])) {
        let name = format!("failure-{}", safe_component(step));
        if let Some(f) = self.keep_failure_screen(&name) {
            let when = if timed_out { "timeout" } else { "failure" };
            output(
                Stream::Stdout,
                format!("A-VM: the screen at the {when} is {f} with the artifacts\n").as_bytes(),
            );
        }
    }

    /// Why a wait on the VM has to end now, if it has to.
    fn wait_ends(&self, what: &str) -> Option<String> {
        if self.is_cancelled() {
            return Some("the command was cancelled".into());
        }
        match self.vm_state() {
            Ok(s) if s.is_active() => None,
            Ok(_) => Some(format!("the VM stopped while waiting for {what}")),
            Err(e) => Some(e),
        }
    }

    /// Turns the live system off, takes the ISO out and starts the VM from
    /// its disk (`boot: disk`).
    fn boot_from_disk(
        &mut self,
        timeout_secs: u32,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> std::result::Result<ExecDone, String> {
        let started = Instant::now();
        let deadline = started + Duration::from_secs(timeout_secs.into());
        let done = |exit_code: Option<i32>| ExecDone {
            exit_code,
            timed_out: exit_code.is_none(),
            seconds: started.elapsed().as_secs_f64(),
        };
        let vm = self.vm()?.to_owned();
        let mut config = self.ctl.show_vm(&vm).map_err(|e| e.to_string())?.config;
        if config.live_iso.is_none() {
            return Err("the VM does not run from an ISO".into());
        }

        // The power may go off hard below: what the installer wrote has to
        // be on the disk by then.
        if self.serial_login {
            let sync = avm_guest::serialshell::ShellCommand {
                argv: Some(vec!["sync".into()]),
                ..avm_guest::serialshell::ShellCommand::default()
            };
            let synced = self.exec_in_session(&sync, timeout_secs, output)?;
            if synced.timed_out || synced.exit_code != Some(0) {
                return Ok(ExecDone {
                    seconds: started.elapsed().as_secs_f64(),
                    ..synced
                });
            }
        }
        if let Some(session) = self.session.take() {
            session.close();
        }

        let boot = self.boots();
        let request = ShutdownVm {
            vm: vm.clone(),
            // Forced off below, at LIVE_OFF_SECS.
            timeout_secs: LIVE_OFF_SECS + 60,
            force_after_timeout: false,
        };
        let mut force = self
            .ctl
            .shutdown_vm_as(self.client, self.actor(), &request)
            .err()
            .map(|e| format!("did not take the power button ({e})"));
        let pressed = Instant::now();
        let mut forced = None;
        while self.vm_state()?.is_active() {
            if self.is_cancelled() {
                return Err("the command was cancelled".into());
            }
            if Instant::now() >= deadline {
                return Ok(done(None));
            }
            if force.is_none() && matches!((boot, self.boots()), (Some(a), Some(b)) if a != b) {
                force = Some("rebooted instead of turning itself off".into());
            }
            if force.is_none() && pressed.elapsed() >= Duration::from_secs(LIVE_OFF_SECS.into()) {
                force = Some(format!("did not turn itself off within {LIVE_OFF_SECS} s"));
            }
            if let Some(why) = force.as_ref().filter(|_| forced.is_none()) {
                if let Err(e) = self.ctl.force_stop_vm_as(self.client, self.actor(), &vm)
                    && self.vm_state()?.is_active()
                {
                    return Err(e.to_string());
                }
                forced = Some(why.clone());
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        if self.vm_state()? == VmState::Crashed {
            return Err("the VM crashed while it was turned off".into());
        }
        let how = match forced {
            Some(why) => format!("the live system {why}; its power was cut"),
            None => "the live system turned itself off".to_owned(),
        };
        output(Stream::Stdout, format!("A-VM: {how}\n").as_bytes());

        // Neither log may be kept a second time as the installed system's.
        self.copy_serial_logs("serial-live.log", "console-live.log");
        let serial = self.serial_log()?;
        let _ = std::fs::remove_file(serial.with_file_name(avm_vm::serialline::CONSOLE_LOG));
        let _ = std::fs::remove_file(serial);
        if self.is_cancelled() {
            return Err("the command was cancelled".into());
        }

        config.boot = avm_domain::BootDevice::Disk;
        config.cdroms.clear();
        config.live_iso = None;
        self.ctl
            .store()
            .update_vm_config(&vm, &config)
            .map_err(|e| e.to_string())?;
        self.from_disk = true;
        self.serial_login = false;
        self.ctl
            .start_vm_as(self.client, self.actor(), &vm, None)
            .map_err(|e| format!("starting the VM from its disk: {e}"))?;
        output(
            Stream::Stdout,
            b"A-VM: took the ISO out and started the VM from its disk\n",
        );
        Ok(done(Some(0)))
    }

    /// Runs a step that passes or fails by itself: serial waits, faults, the
    /// start from the disk, and what `screen.rs` has.
    fn exec_on_vm(
        &mut self,
        step: &PlannedStep,
        timeout_secs: u32,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> std::result::Result<ExecDone, String> {
        let command = &step.command;
        let started = Instant::now();
        let deadline = started + Duration::from_secs(timeout_secs.into());
        let done = |exit_code: Option<i32>, timed_out: bool| ExecDone {
            exit_code,
            timed_out,
            seconds: started.elapsed().as_secs_f64(),
        };
        match command {
            Command::WaitSerial(pattern) => {
                let regex = match pattern {
                    SerialPattern::Matches(p) => {
                        Some(avm_test_spec::compile_pattern(p).map_err(|e| e.to_string())?)
                    }
                    SerialPattern::Contains(_) => None,
                };
                let log = self.serial_log()?;
                let boot = self.boots();
                loop {
                    // Read whole and lossily: the guest may write anything,
                    // and a text may arrive in several writes.
                    let text = std::fs::read(&log)
                        .map(|b| String::from_utf8_lossy(&b).into_owned())
                        .unwrap_or_default();
                    let seen = match (pattern, &regex) {
                        (_, Some(re)) => re.is_match(text.as_bytes()),
                        (SerialPattern::Contains(t), None) => text.contains(t.as_str()),
                        (SerialPattern::Matches(_), None) => false,
                    };
                    if seen {
                        return Ok(done(Some(0), false));
                    }
                    if let Some(why) = self
                        .wait_ends("serial text")
                        .or_else(|| self.rebooted_since(boot))
                    {
                        return Err(why);
                    }
                    if Instant::now() >= deadline {
                        self.keep_picture_of(&step.name, true, output);
                        return Ok(done(None, true));
                    }
                    std::thread::sleep(SERIAL_POLL.min(deadline - Instant::now()));
                }
            }
            Command::Screenshot { .. }
            | Command::Keys { .. }
            | Command::Input { .. }
            | Command::Shows { .. }
            | Command::Login
            | Command::Open { .. } => self.exec_on_screen(step, timeout_secs, output),
            Command::BootDisk => self.boot_from_disk(timeout_secs, output),
            Command::Network(fault) => {
                let network = self
                    .network
                    .as_ref()
                    .ok_or("the target has no test network")?;
                network.set_fault(self.at, link_fault(*fault));
                Ok(done(Some(0), false))
            }
            Command::Power(PowerFault::Cut) => {
                let vm = self.vm()?.to_owned();
                self.ctl
                    .cut_power_as(self.client, self.actor(), &vm)
                    .map_err(|e| e.to_string())?;
                while self.vm_state()?.is_active() {
                    if Instant::now() >= deadline {
                        return Ok(done(None, true));
                    }
                    std::thread::sleep(SERIAL_POLL);
                }
                self.without_power.insert(self.at);
                Ok(done(Some(0), false))
            }
            Command::Power(PowerFault::Restore) => {
                self.ctl
                    .start_vm_as(self.client, self.actor(), self.vm()?, self.test_port())
                    .map_err(|e| e.to_string())?;
                self.without_power.remove(&self.at);
                if let Err(e) = self.wait_one_ready(timeout_secs) {
                    if self.is_cancelled() {
                        return Err(e);
                    }
                    // Whether it comes back is what the step tests.
                    let ended = !self.vm_state()?.is_active();
                    let what = if ended {
                        "the VM did not start again: "
                    } else {
                        ""
                    };
                    output(Stream::Stderr, format!("A-VM: {what}{e}\n").as_bytes());
                    return Ok(done(ended.then_some(1), !ended));
                }
                self.join_network(seconds_left(deadline))?;
                Ok(done(Some(0), false))
            }
            other => Err(format!("not a step on the VM: {other:?}")),
        }
    }

    fn vm_is_windows(&self) -> std::result::Result<bool, String> {
        let os = self
            .ctl
            .show_vm(self.vm()?)
            .map_err(|e| e.to_string())?
            .config
            .guest_os;
        Ok(matches!(
            os,
            avm_domain::GuestOs::Windows10 | avm_domain::GuestOs::Windows11
        ))
    }

    /// Waits in short slices, so that a cancel is seen within seconds.
    fn wait_one_ready(&mut self, timeout_secs: u32) -> std::result::Result<(), String> {
        let vm = self.vm()?.to_owned();
        if let Some(live) = self.live_iso()? {
            // Readiness of a live ISO needs a still screen for some seconds
            // at a time, so it is one wait that looks at the cancel itself.
            let cancel = self.cancel;
            let started = Instant::now();
            self.ctl
                .wait_ready_while(
                    &vm,
                    Some(timeout_secs.clamp(1, crate::guest::MAX_READY_TIMEOUT_SECS)),
                    &|| !cancel.load(Ordering::SeqCst),
                )
                .map(|_| ())
                .map_err(|e| {
                    let mut message = e.to_string();
                    if !cancel.load(Ordering::SeqCst)
                        && let Some(f) = self.keep_failure_screen("not-ready")
                    {
                        message.push_str(&format!(" (the screen is {f} with the artifacts)"));
                    }
                    message
                })?;
            let left = Duration::from_secs(timeout_secs.into())
                .saturating_sub(started.elapsed())
                .as_secs()
                .max(30);
            return self.log_in(&live, u32::try_from(left).unwrap_or(u32::MAX));
        }
        let deadline = Instant::now() + Duration::from_secs(timeout_secs.into());
        loop {
            if self.is_cancelled() {
                return Err("cancelled".into());
            }
            let left = deadline.saturating_duration_since(Instant::now()).as_secs();
            let slice = u32::try_from(left.min(READY_SLICE_SECS))
                .unwrap_or(1)
                .max(1);
            let tried = Instant::now();
            match self.ctl.wait_ready(&vm, Some(slice)) {
                Ok(_) => return Ok(()),
                Err(e) if Instant::now() >= deadline || !self.vm_state()?.is_active() => {
                    return Err(e.to_string());
                }
                Err(_) => {
                    // A check that failed at once is not retried in a loop.
                    if tried.elapsed() < Duration::from_secs(1) {
                        std::thread::sleep(Duration::from_secs(1));
                    }
                }
            }
        }
    }

    fn upload_to_one(
        &mut self,
        upload: &Upload,
        timeout_secs: u32,
    ) -> std::result::Result<(), String> {
        let req = GuestUpload {
            vm: self.vm()?.to_owned(),
            source: upload.source.clone(),
            dest: upload.dest.clone(),
            exclude: upload.exclude.clone(),
            timeout_secs: Some(timeout_secs.min(DEFAULT_TRANSFER_TIMEOUT_SECS)),
        };
        let sent = if self.serial_login {
            self.transfer_in_session(|ctl, client, session, vm, go| {
                ctl.upload_over_serial(client, session, vm, &req, go)
            })?
        } else {
            let cancel = self.cancel;
            self.ctl
                .upload_as(self.client, self.actor(), &req, &mut |_| {
                    !cancel.load(Ordering::SeqCst)
                })
        }
        .map_err(|e| e.to_string())?;
        // Only the history needs it: without it, this run is not compared.
        if let Some(sha256) = &sent.content_sha256
            && let Err(e) = self
                .ctl
                .store()
                .set_target_project(self.run_id, self.idx, sha256)
        {
            eprintln!("avm-controller: {e}");
        }
        Ok(())
    }

    fn stop_one(&mut self, keep: bool) -> std::result::Result<(), String> {
        if !self.vm_state()?.is_active() {
            self.keep_serial_log();
            return Ok(());
        }
        let vm = self.vm()?.to_owned();
        if !keep {
            // Deleted next: the guest need not shut down.
            if let Err(e) = self.ctl.force_stop_vm_as(self.client, self.actor(), &vm)
                && self.vm_state()?.is_active()
            {
                return Err(e.to_string());
            }
        } else {
            self.power_off(&vm)?;
        }
        let deadline = Instant::now() + Duration::from_secs(u64::from(STOP_TIMEOUT_SECS) + 30);
        while self.vm_state()?.is_active() {
            if Instant::now() > deadline {
                return Err("the VM did not stop".into());
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        self.keep_serial_log();
        Ok(())
    }

    fn delete_one(&mut self) -> std::result::Result<(), String> {
        let vm = self.vm()?.to_owned();
        let deleted = self
            .ctl
            .delete_run_vm(self.client, self.run_id, &vm)
            .map_err(|e| e.to_string())?;
        if !deleted.leftover_files.is_empty() {
            return Err(format!(
                "{} file(s) were left behind",
                deleted.leftover_files.len()
            ));
        }
        Ok(())
    }
}

/// The suite's words for the switch.
fn link_fault(fault: NetworkFault) -> avm_vm::switch::Fault {
    match fault {
        NetworkFault::Cut => avm_vm::switch::Fault::Cut,
        NetworkFault::Restore => avm_vm::switch::Fault::None,
        NetworkFault::Slow {
            delay_ms,
            loss_percent,
        } => avm_vm::switch::Fault::Slow {
            delay: Duration::from_millis(delay_ms.into()),
            // The suite's check allows less than 100.
            loss_percent: u8::try_from(loss_percent).unwrap_or(99),
        },
    }
}

/// What a VM looks like to its guest.
fn vm_environment(c: &avm_domain::VmConfig) -> serde_json::Map<String, serde_json::Value> {
    let mut env = serde_json::Map::new();
    env.insert("guest_os".into(), c.guest_os.as_str().into());
    env.insert(
        "firmware".into(),
        serde_json::to_value(c.firmware).unwrap_or_default(),
    );
    env.insert("vcpus".into(), c.vcpus.into());
    env.insert("memory_mib".into(), c.memory_mib.into());
    env
}

/// How long a script of A-VM's own may take in a guest.
const SET_UP_TIMEOUT_SECS: u32 = 180;
/// What it printed that goes into the error, in bytes.
const MAX_SET_UP_OUTPUT: usize = 2 << 10;

/// The whole seconds until `deadline`, at least one.
fn seconds_left(deadline: Instant) -> u32 {
    let left = deadline.saturating_duration_since(Instant::now()).as_secs();
    u32::try_from(left).unwrap_or(u32::MAX).max(1)
}

/// Why nothing more runs in the guest after its shell broke. What broke it
/// was that command's own error.
const SESSION_LOST: &str = "the login on the serial console was lost";

impl RunDriver for TargetDriver<'_> {
    fn create_vm(&mut self) -> std::result::Result<(), String> {
        if self.persistent {
            let store = self.ctl.store();
            let target = store
                .run(self.run_id)
                .map_err(|e| e.to_string())?
                .and_then(|r| r.targets.into_iter().find(|t| t.idx == self.idx))
                .ok_or("the run's target vanished")?;
            let vm_id = target.vm_id.ok_or("the VM was deleted")?;
            let vm = store
                .vm(&vm_id)
                .map_err(|e| e.to_string())?
                .ok_or("the VM was deleted")?;
            if vm.state != VmState::Running {
                return Err(format!(
                    "VM {:?} is {}; a run on an existing VM needs it running",
                    vm.config.name, vm.state
                ));
            }
            self.vms = vec![vm_id];
            return Ok(());
        }
        for at in 0..=self.helpers.len() {
            let helper = at.checked_sub(1).map(|h| h as u32);
            let made = self
                .ctl
                .create_run_vm(self.client, self.run_id, self.idx, helper);
            match made {
                Ok(vm) => self.vms.push(vm.id),
                Err(e) => {
                    // The engine cleans up only after a whole target.
                    let _ = self.each_vm(true, Self::delete_one);
                    self.vms.clear();
                    return Err(self.of_vm(at, e.to_string()));
                }
            }
        }
        Ok(())
    }

    fn start_vm(&mut self) -> std::result::Result<(), String> {
        let vm = self.vm()?.to_owned();
        if self.persistent {
            self.record_environment(&vm);
            return Ok(());
        }
        if !self.helpers.is_empty() {
            let network = avm_vm::switch::Switch::default();
            for vm in &self.vms {
                network.plug(avm_vm::switch::socket(&self.ctl.vm_run_dir(vm)));
            }
            self.network = Some(network);
        }
        self.each_vm(false, |d| {
            d.ctl
                .start_vm_as(d.client, d.actor(), d.vm()?, d.test_port())
                .map(|_| ())
                .map_err(|e| e.to_string())
        })?;
        self.record_environment(&vm);
        Ok(())
    }

    fn wait_ready(&mut self, timeout_secs: u32) -> std::result::Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(timeout_secs.into());
        self.each_vm(false, |d| {
            d.wait_one_ready(seconds_left(deadline))?;
            d.join_network(seconds_left(deadline))
        })
    }

    fn upload(&mut self, upload: &Upload, timeout_secs: u32) -> std::result::Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(timeout_secs.into());
        self.each_vm(false, |d| d.upload_to_one(upload, seconds_left(deadline)))
    }

    fn flush(&mut self, timeout_secs: u32) -> std::result::Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(timeout_secs.into());
        self.each_vm(false, |d| {
            let (script, shell) = if d.vm_is_windows()? {
                let script = "Write-VolumeCache -DriveLetter $env:SystemDrive[0]";
                (script, ExecShell::Powershell)
            } else {
                ("sync", ExecShell::Sh)
            };
            d.set_up(script.to_owned(), shell, seconds_left(deadline))
                .map_err(|e| format!("it did not write its disk; {e}"))
        })
    }

    fn exec(
        &mut self,
        step: &PlannedStep,
        timeout_secs: u32,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> std::result::Result<ExecDone, String> {
        self.turn_to(step.on.as_deref())?;
        if !matches!(step.command, Command::Power(_) | Command::Network(_)) {
            self.has_power()?;
        }
        if !step.command.runs_in_guest() {
            return self.exec_on_vm(step, timeout_secs, output);
        }
        if self.serial_login {
            let cmd = Self::shell_command(step)?;
            return self.exec_in_session(&cmd, timeout_secs, output);
        }
        let req = self.exec_request(step, timeout_secs)?;
        let cancel = self.cancel;
        let result = self
            .ctl
            .exec_guest_as(self.client, self.actor(), &req, &mut |event| {
                if let ExecEvent::Output { stream, data, .. } = event {
                    let stream = match stream {
                        OutputStream::Stdout => Stream::Stdout,
                        OutputStream::Stderr => Stream::Stderr,
                    };
                    output(stream, data);
                }
                // `false` ends the command: the run was cancelled.
                !cancel.load(Ordering::SeqCst)
            })
            .map_err(|e| e.to_string())?;
        match result.outcome {
            ExecOutcome::Exited | ExecOutcome::TimedOut => Ok(ExecDone {
                exit_code: result.exit_code,
                timed_out: result.outcome == ExecOutcome::TimedOut,
                seconds: result.seconds,
            }),
            ExecOutcome::Cancelled | ExecOutcome::Disconnected => {
                Err("the command was cancelled".into())
            }
        }
    }

    fn file_exists(&mut self, step: &PlannedStep, path: &str) -> std::result::Result<bool, String> {
        self.turn_to(step.on.as_deref())?;
        if self.serial_login {
            let cmd = avm_guest::serialshell::ShellCommand {
                argv: Some(vec!["test".into(), "-e".into(), path.into()]),
                cwd: step.cwd.clone(),
                ..avm_guest::serialshell::ShellCommand::default()
            };
            let done = self.exec_in_session(&cmd, FILE_CHECK_TIMEOUT_SECS, &mut |_, _| {})?;
            return match done.exit_code {
                Some(0) => Ok(true),
                Some(1) => Ok(false),
                code => Err(format!(
                    "the check ended with exit code {}",
                    code.map_or("none".into(), |c| c.to_string())
                )),
            };
        }
        let probe = match step.command {
            Command::Script {
                shell: avm_test_spec::Shell::Powershell,
                ..
            } => file_probe(path, true),
            _ if self.vm_is_windows()? => file_probe(path, true),
            _ => file_probe(path, false),
        };
        let mut req = self.exec_request(step, FILE_CHECK_TIMEOUT_SECS)?;
        req.program = probe.0;
        req.args = probe.1;
        req.shell = probe.2;
        req.stream = false;
        let cancel = self.cancel;
        let result = self
            .ctl
            .exec_guest_as(self.client, self.actor(), &req, &mut |_| {
                !cancel.load(Ordering::SeqCst)
            })
            .map_err(|e| e.to_string())?;
        match (result.outcome, result.exit_code) {
            (ExecOutcome::Exited, Some(0)) => Ok(true),
            (ExecOutcome::Exited, Some(1)) => Ok(false),
            (ExecOutcome::Exited, code) => Err(format!(
                "the check ended with exit code {}",
                code.map_or("none".into(), |c| c.to_string())
            )),
            (other, _) => Err(format!("the check ended: {other:?}")),
        }
    }

    fn download(
        &mut self,
        index: usize,
        artifact: &PlannedArtifact,
        timeout_secs: u32,
    ) -> std::result::Result<(), String> {
        self.turn_to(artifact.on.as_deref())?;
        self.has_power()?;
        let path = artifact.path.as_str();
        std::fs::create_dir_all(&self.artifacts_dir)
            .map_err(|e| format!("{}: {e}", self.artifacts_dir.display()))?;
        let name = artifact_name(path);
        let req = GuestDownload {
            vm: self.vm()?.to_owned(),
            source: path.to_owned(),
            dest: self.artifacts_dir.join(match &artifact.on {
                None => format!("{index}-{name}"),
                Some(on) => format!("{index}-{on}-{name}"),
            }),
            force: false,
            timeout_secs: Some(timeout_secs.min(DEFAULT_TRANSFER_TIMEOUT_SECS)),
        };
        let cancel = self.cancel;
        let max = self.max_artifact_bytes;
        let before = self.artifact_bytes.load(Ordering::SeqCst);
        let mut exceeded = false;
        let too_big = || {
            format!(
                "the run's artifacts are larger than max_artifact_bytes ({})",
                avm_domain::format_size(max)
            )
        };
        let result = if self.serial_login {
            self.transfer_in_session(|ctl, client, session, vm, go| {
                ctl.download_over_serial(client, session, vm, &req, go)
            })?
        } else {
            self.ctl
                .download_as(self.client, self.actor(), &req, &mut |p| {
                    if before.saturating_add(p.bytes) > max {
                        exceeded = true;
                    }
                    !exceeded && !cancel.load(Ordering::SeqCst)
                })
        };
        match result {
            Ok(r) => {
                let total = self.artifact_bytes.fetch_add(r.bytes, Ordering::SeqCst) + r.bytes;
                if total > max {
                    // Over the serial console the size shows only now.
                    self.artifact_bytes.fetch_sub(r.bytes, Ordering::SeqCst);
                    return Err(discard_partial(&req.dest, false, too_big()).to_string());
                }
                Ok(())
            }
            Err(_) if exceeded => Err(too_big()),
            Err(e) => Err(e.to_string()),
        }
    }

    fn stop_vm(&mut self, keep: bool) -> std::result::Result<(), String> {
        if let Some(session) = self.session.take() {
            session.close();
        }
        if self.persistent {
            return Ok(());
        }
        let stopped = self.each_vm(true, |d| d.stop_one(keep));
        self.network = None;
        stopped
    }

    fn delete_vm(&mut self) -> std::result::Result<(), String> {
        if self.persistent {
            return Ok(());
        }
        self.each_vm(true, Self::delete_one)
    }

    fn keep_vm(&mut self) -> std::result::Result<(), String> {
        self.ctl
            .store()
            .set_target_preserved(self.run_id, self.idx)
            .map_err(|e| e.to_string())
    }

    fn cancelled(&self) -> bool {
        self.is_cancelled()
    }
}

/// The guest command that exits 0 if `path` exists and 1 if not:
/// program, arguments and shell.
fn file_probe(path: &str, windows: bool) -> (String, Vec<String>, Option<ExecShell>) {
    if windows {
        let quoted = path.replace('\'', "''");
        (
            format!("if (Test-Path -LiteralPath '{quoted}') {{ exit 0 }} else {{ exit 1 }}"),
            Vec::new(),
            Some(ExecShell::Powershell),
        )
    } else {
        ("test".into(), vec!["-e".into(), path.into()], None)
    }
}

/// Records a target's progress in the store and the log files and sends
/// it to the run's watchers.
struct Recorder<'a> {
    ctl: &'a Controller,
    run_id: &'a str,
    idx: u32,
    name: &'a str,
    logs_dir: PathBuf,
    /// The running step's stdout and stderr logs.
    files: Option<(File, File)>,
    started_ms: i64,
}

fn open_log(dir: &Path, file: String) -> Option<File> {
    match File::create(dir.join(&file)) {
        Ok(f) => Some(f),
        Err(e) => {
            eprintln!(
                "avm-controller: cannot write {}: {e}",
                dir.join(file).display()
            );
            None
        }
    }
}

impl Recorder<'_> {
    fn publish(&self, event: RunEvent) {
        self.ctl.live.publish_run(self.run_id, &event);
    }
}

impl RunObserver for Recorder<'_> {
    fn state(&mut self, state: TargetState, error: Option<&str>) {
        if let Err(e) = self
            .ctl
            .store()
            .set_target_state(self.run_id, self.idx, state, error)
            && !matches!(e, StorageError::Conflict(_))
        {
            eprintln!(
                "avm-controller: cannot record target {} of run {}: {e}",
                self.idx, self.run_id
            );
        }
        self.publish(RunEvent::Target {
            run_id: self.run_id.to_owned(),
            target: self.idx,
            name: self.name.to_owned(),
            state,
            error: error.map(str::to_owned),
        });
    }

    fn step_started(&mut self, index: usize, step: &PlannedStep) {
        self.started_ms = avm_storage::now_ms();
        let stem = format!("{index:02}-{}", safe_component(&step.name));
        self.files = std::fs::create_dir_all(&self.logs_dir).ok().and_then(|()| {
            Some((
                open_log(&self.logs_dir, format!("{stem}.stdout"))?,
                open_log(&self.logs_dir, format!("{stem}.stderr"))?,
            ))
        });
        self.publish(RunEvent::StepStarted {
            run_id: self.run_id.to_owned(),
            target: self.idx,
            step: index as u32,
            name: step.name.clone(),
            phase: step.phase.as_str(),
            on: step.on.clone(),
        });
    }

    fn output(&mut self, index: usize, stream: Stream, data: &[u8]) {
        if let Some((out, err)) = &mut self.files {
            let file = match stream {
                Stream::Stdout => out,
                Stream::Stderr => err,
            };
            let _ = file.write_all(data);
        }
        self.publish(RunEvent::Output {
            run_id: self.run_id.to_owned(),
            target: self.idx,
            step: index as u32,
            stream: match stream {
                Stream::Stdout => OutputStream::Stdout,
                Stream::Stderr => OutputStream::Stderr,
            },
            base64: avm_guest::encoding::base64_encode(data),
        });
    }

    fn step_finished(&mut self, index: usize, step: &PlannedStep, outcome: &StepOutcome) {
        let ran = self.files.take().is_some() || outcome.result != StepResult::Skipped;
        let now = avm_storage::now_ms();
        let assertions: Vec<AssertionView> = outcome
            .assertions
            .iter()
            .map(|a| AssertionView {
                check: a.check.clone(),
                passed: a.passed,
                detail: a.detail.clone(),
            })
            .collect();
        let details = serde_json::json!({
            "seconds": outcome.seconds,
            "message": outcome.message,
            "assertions": assertions,
            "on": step.on,
        });
        let record = NewRunStep {
            idx: index as u32,
            phase: step.phase.as_str().to_owned(),
            name: step.name.clone(),
            result: outcome.result,
            exit_code: outcome.exit_code,
            details_json: Some(details.to_string()),
            started_ms: ran.then_some(self.started_ms),
            finished_ms: ran.then_some(now),
        };
        if let Err(e) = self.ctl.store().insert_step(self.run_id, self.idx, &record) {
            eprintln!(
                "avm-controller: cannot record step {index} of run {}: {e}",
                self.run_id
            );
        }
        self.publish(RunEvent::StepFinished {
            run_id: self.run_id.to_owned(),
            target: self.idx,
            step: index as u32,
            name: step.name.clone(),
            result: outcome.result,
            exit_code: outcome.exit_code,
            seconds: outcome.seconds,
            message: outcome.message.clone(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_state_follows_the_worst_target() {
        use TargetState::*;
        assert_eq!(run_state(&[Passed, Passed]), RunState::Passed);
        assert_eq!(run_state(&[Passed, Failed]), RunState::Failed);
        assert_eq!(run_state(&[Failed, Error]), RunState::Error);
        assert_eq!(run_state(&[Failed, Cancelled]), RunState::Cancelled);
    }

    #[test]
    fn events_serialize_with_their_kind() {
        let e = RunEvent::Finished {
            run_id: "r".into(),
            state: RunState::Passed,
            error: None,
        };
        assert_eq!(
            serde_json::to_value(&e).unwrap(),
            serde_json::json!({"event": "finished", "run_id": "r", "state": "passed"})
        );
    }
}
