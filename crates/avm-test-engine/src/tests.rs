// SPDX-License-Identifier: Apache-2.0

use std::cell::Cell;
use std::collections::HashMap;
use std::path::Path;

use avm_domain::{StepResult, TargetState};
use avm_test_spec::input::{ClickOn, MouseButton, Point, ScreenAction, TypedText};
use avm_test_spec::{Family, Shell};

use crate::*;

const SUITE: &str = "schema: 1
name: t
project: {path: proj, exclude: [target]}
targets: [{template: deb}]
env: {A: '1', TOKEN: {value: s3cret, secret: true}}
setup:
  - run: [apt-get, install, -y, gcc]
    when: linux
  - script: choco install x
    when: windows
steps:
  - name: build
    run: [make]
    env: {A: '2'}
  - script: ./test.sh
    expect: {exit_code: [0, 1]}
  - script: Get-Item x
    when: windows
artifacts:
  - path: project/out
  - path: C:/out
    when: windows
";

fn suite() -> avm_test_spec::Suite {
    avm_test_spec::parse(SUITE).unwrap()
}

#[test]
fn plans_steps_per_family() {
    let plan = plan_target(
        &suite(),
        Family::Linux,
        &[],
        Some(Path::new("/h/proj")),
        false,
    );
    let names: Vec<_> = plan.steps.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["setup 1", "build", "step 2"]);
    assert_eq!(plan.steps[0].phase, Phase::Setup);
    assert_eq!(
        plan.steps[0].command,
        Command::Run {
            program: "apt-get".into(),
            args: vec!["install".into(), "-y".into(), "gcc".into()]
        }
    );
    assert_eq!(
        plan.steps[2].command,
        Command::Script {
            shell: Shell::Sh,
            text: "./test.sh".into()
        }
    );
    // The project is the default working directory.
    let upload = plan.upload.clone().unwrap();
    assert_eq!(
        (upload.dest.as_str(), upload.exclude.as_slice()),
        ("project", &["target".to_owned()][..])
    );
    assert_eq!(plan.steps[1].cwd.as_deref(), Some("project"));
    // The step's env wins; secrets are flagged.
    assert_eq!(plan.steps[1].env["A"], "2");
    assert_eq!(plan.steps[1].env["TOKEN"], "s3cret");
    assert!(plan.steps[1].secret_env.contains("TOKEN"));
    assert!(!plan.steps[1].secret_env.contains("A"));
    assert!(plan.steps[2].accepts(1) && !plan.steps[2].accepts(2));
    assert_eq!(plan.steps[2].accepted_codes(), "one of 0, 1");
    assert_eq!(plan.artifacts.len(), 1);
    assert_eq!(plan.artifacts[0].path, "project/out");
    assert_eq!(plan.timeout_secs, 7200);
    assert!(!plan.preserve);

    let win = plan_target(&suite(), Family::Windows, &[], None, true);
    let names: Vec<_> = win.steps.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["setup 2", "build", "step 2", "step 3"]);
    assert!(matches!(
        win.steps[0].command,
        Command::Script {
            shell: Shell::Powershell,
            ..
        }
    ));
    // Without a resolved project there is no upload and no default cwd.
    assert!(win.upload.is_none() && win.steps[1].cwd.is_none());
    assert_eq!(win.artifacts.len(), 2);
    assert!(win.preserve);
}

/// A driver that answers from a script and records the calls.
#[derive(Default)]
struct Fake {
    calls: Vec<String>,
    /// Failures by operation name (`create`, `start`, `ready`, `upload`,
    /// `download`, `stop`, `delete`).
    fail: HashMap<&'static str, String>,
    /// Exit codes by step name; default 0. `None` means a timeout.
    codes: HashMap<String, Option<i32>>,
    /// Steps whose command cannot run at all.
    broken: Vec<String>,
    /// Output by step name; default the step's name.
    stdout: HashMap<String, String>,
    /// The same for the error output; default nothing.
    stderr: HashMap<String, String>,
    /// Guest files that exist.
    files: Vec<String>,
    /// The call after which the run counts as cancelled.
    cancel_after: Option<String>,
    cancelled: Cell<bool>,
    /// The timeout each command got.
    timeouts: Vec<u32>,
}

impl Fake {
    fn note(&mut self, call: String) {
        if self.cancel_after.as_deref() == Some(call.as_str()) {
            self.cancelled.set(true);
        }
        self.calls.push(call);
    }

    fn op(&mut self, name: &'static str) -> Result<(), String> {
        self.note(name.to_owned());
        if self.cancelled.get() && name != "stop" && name != "delete" {
            return Err("cancelled".into());
        }
        match self.fail.get(name) {
            Some(e) => Err(e.clone()),
            None => Ok(()),
        }
    }
}

impl RunDriver for Fake {
    fn create_vm(&mut self) -> Result<(), String> {
        self.op("create")
    }
    fn start_vm(&mut self) -> Result<(), String> {
        self.op("start")
    }
    fn wait_ready(&mut self, _: u32) -> Result<(), String> {
        self.op("ready")
    }
    fn upload(&mut self, _: &Upload, _: u32) -> Result<(), String> {
        self.op("upload")
    }
    fn flush(&mut self, _: u32) -> Result<(), String> {
        self.op("flush")
    }
    fn exec(
        &mut self,
        step: &PlannedStep,
        timeout_secs: u32,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecDone, String> {
        self.note(format!("exec {}", step.name));
        self.timeouts.push(timeout_secs);
        if self.cancelled.get() {
            return Err("the command was cancelled".into());
        }
        if self.broken.contains(&step.name) {
            return Err("ssh failed".into());
        }
        let out = self
            .stdout
            .get(&step.name)
            .cloned()
            .unwrap_or_else(|| step.name.clone());
        output(Stream::Stdout, out.as_bytes());
        if let Some(err) = self.stderr.get(&step.name) {
            output(Stream::Stderr, err.as_bytes());
        }
        let code = self.codes.get(&step.name).copied().unwrap_or(Some(0));
        Ok(ExecDone {
            exit_code: code,
            timed_out: code.is_none(),
            seconds: 0.5,
        })
    }
    fn file_exists(&mut self, _: &PlannedStep, path: &str) -> Result<bool, String> {
        self.note(format!("exists {path}"));
        Ok(self.files.iter().any(|f| f == path))
    }
    fn download(&mut self, _: usize, a: &PlannedArtifact, _: u32) -> Result<(), String> {
        self.calls.push(format!("download {}", a.path));
        match self.fail.get("download") {
            Some(e) => Err(e.clone()),
            None => Ok(()),
        }
    }
    fn stop_vm(&mut self, _: bool) -> Result<(), String> {
        self.op("stop")
    }
    fn delete_vm(&mut self) -> Result<(), String> {
        self.op("delete")
    }
    fn keep_vm(&mut self) -> Result<(), String> {
        self.op("keep")
    }
    fn cancelled(&self) -> bool {
        self.cancelled.get()
    }
}

#[derive(Default)]
struct Log {
    states: Vec<TargetState>,
    last_error: Option<String>,
    started: Vec<usize>,
    output: Vec<u8>,
    finished: Vec<(usize, StepResult)>,
}

impl RunObserver for Log {
    fn state(&mut self, state: TargetState, error: Option<&str>) {
        self.states.push(state);
        self.last_error = error.map(str::to_owned);
    }
    fn step_started(&mut self, index: usize, _: &PlannedStep) {
        self.started.push(index);
    }
    fn output(&mut self, _: usize, _: Stream, data: &[u8]) {
        self.output.extend_from_slice(data);
    }
    fn step_finished(&mut self, index: usize, _: &PlannedStep, outcome: &StepOutcome) {
        self.finished.push((index, outcome.result));
    }
}

fn run(fake: &mut Fake, preserve: bool) -> (TargetOutcome, Log) {
    let plan = plan_target(
        &suite(),
        Family::Linux,
        &[],
        Some(Path::new("/p")),
        preserve,
    );
    let mut log = Log::default();
    let outcome = run_target(&plan, fake, &mut log);
    (outcome, log)
}

fn results(o: &TargetOutcome) -> Vec<StepResult> {
    o.steps.iter().map(|s| s.result).collect()
}

#[test]
fn a_passing_target_walks_every_state_and_deletes_its_vm() {
    let mut fake = Fake::default();
    let (o, log) = run(&mut fake, false);
    assert_eq!(o.state, TargetState::Passed);
    assert_eq!((o.error.as_deref(), o.failure.as_deref()), (None, None));
    assert_eq!(
        log.states,
        [
            TargetState::Preparing,
            TargetState::Starting,
            TargetState::Provisioning,
            TargetState::Running,
            TargetState::Collecting,
            TargetState::CleaningUp,
            TargetState::Passed
        ]
    );
    assert_eq!(
        fake.calls,
        [
            "create",
            "start",
            "ready",
            "upload",
            "exec setup 1",
            "exec build",
            "exec step 2",
            "download project/out",
            "stop",
            "delete"
        ]
    );
    assert_eq!(results(&o), [StepResult::Pass; 3]);
    assert_eq!(log.output, b"setup 1buildstep 2");
    assert_eq!(log.started, [0, 1, 2]);
    assert!(!o.preserved);
}

#[test]
fn a_failed_step_skips_the_rest_but_artifacts_are_collected() {
    let mut fake = Fake::default();
    fake.codes.insert("build".into(), Some(2));
    let (o, log) = run(&mut fake, false);
    assert_eq!(o.state, TargetState::Failed);
    assert_eq!(
        o.failure.as_deref(),
        Some("step \"build\" failed: exit code 2, expected 0")
    );
    assert_eq!(log.last_error, o.failure);
    assert_eq!(
        results(&o),
        [StepResult::Pass, StepResult::Fail, StepResult::Skipped]
    );
    assert!(fake.calls.contains(&"download project/out".to_owned()));
    assert_eq!(fake.calls.last().unwrap(), "delete");
    assert_eq!(log.finished.len(), 3);
}

#[test]
fn continue_on_failure_runs_the_next_step() {
    let mut suite = suite();
    suite.steps[0].continue_on_failure = true;
    let plan = plan_target(&suite, Family::Linux, &[], None, false);
    let mut fake = Fake::default();
    fake.codes.insert("build".into(), Some(1));
    // A timeout fails the step too.
    fake.codes.insert("step 2".into(), None);
    let o = run_target(&plan, &mut fake, &mut Log::default());
    assert_eq!(o.state, TargetState::Failed);
    assert_eq!(
        results(&o),
        [StepResult::Pass, StepResult::Fail, StepResult::Fail]
    );
    assert_eq!(o.steps[2].message.as_deref(), Some("timed out after 600 s"));
}

#[test]
fn a_failed_setup_step_is_an_error() {
    let mut fake = Fake::default();
    fake.codes.insert("setup 1".into(), Some(100));
    let (o, _) = run(&mut fake, false);
    assert_eq!(o.state, TargetState::Error);
    assert_eq!(
        o.error.as_deref(),
        Some("setup step \"setup 1\" failed: exit code 100, expected 0")
    );
    assert_eq!(
        results(&o),
        [StepResult::Fail, StepResult::Skipped, StepResult::Skipped]
    );
}

#[test]
fn infrastructure_failures_are_errors() {
    // No VM: nothing to start, collect or clean up.
    let mut fake = Fake::default();
    fake.fail.insert("create", "no disk space".into());
    let (o, log) = run(&mut fake, true);
    assert_eq!(o.state, TargetState::Error);
    assert_eq!(
        o.error.as_deref(),
        Some("cannot create the VM: no disk space")
    );
    assert_eq!(fake.calls, ["create"]);
    assert_eq!(results(&o), [StepResult::Skipped; 3]);
    assert_eq!(log.states, [TargetState::Preparing, TargetState::Error]);
    assert!(!o.preserved);

    // Not ready: no artifacts, but the VM is cleaned up.
    let mut fake = Fake::default();
    fake.fail.insert("ready", "no SSH".into());
    let (o, _) = run(&mut fake, false);
    assert_eq!(
        o.error.as_deref(),
        Some("the guest did not become ready: no SSH")
    );
    assert_eq!(fake.calls, ["create", "start", "ready", "stop", "delete"]);

    // A command that cannot run.
    let mut fake = Fake::default();
    fake.broken.push("build".into());
    let (o, _) = run(&mut fake, false);
    assert_eq!(o.state, TargetState::Error);
    assert_eq!(
        results(&o),
        [StepResult::Pass, StepResult::Error, StepResult::Skipped]
    );

    // A failed download turns a pass into an error.
    let mut fake = Fake::default();
    fake.fail.insert("download", "no such file".into());
    let (o, _) = run(&mut fake, false);
    assert_eq!(o.state, TargetState::Error);
    assert_eq!(
        o.error.as_deref(),
        Some("cannot download artifact \"project/out\": no such file")
    );

    // One that is not there because its path starts somewhere else: the
    // message has the path that was meant.
    let mut suite = suite();
    suite.artifacts[0].path = "out".into();
    let plan = plan_target(&suite, Family::Linux, &[], Some(Path::new("/src")), false);
    let error_of = |why: &str| {
        let mut fake = Fake::default();
        fake.fail.insert("download", why.into());
        run_target(&plan, &mut fake, &mut Log::default())
            .error
            .unwrap()
    };
    let error = error_of("out: No such file or directory");
    assert!(error.contains("home folder"), "{error}");
    assert!(error.contains("\"project/out\""), "{error}");
    // Another reason has nothing to do with the path.
    assert!(!error_of("the VM is gone").contains("home folder"));

    // So does a VM that cannot be deleted.
    let mut fake = Fake::default();
    fake.fail.insert("delete", "locked".into());
    let (o, _) = run(&mut fake, false);
    assert_eq!(o.error.as_deref(), Some("cannot delete the VM: locked"));
}

#[test]
fn preserve_keeps_only_unsuccessful_vms() {
    let mut fake = Fake::default();
    fake.codes.insert("step 2".into(), Some(9));
    let (o, _) = run(&mut fake, true);
    assert_eq!(o.state, TargetState::Failed);
    assert!(o.preserved);
    assert_eq!(&fake.calls[fake.calls.len() - 2..], ["stop", "keep"]);

    let mut fake = Fake::default();
    let (o, _) = run(&mut fake, true);
    assert_eq!(o.state, TargetState::Passed);
    assert!(!o.preserved);
    assert_eq!(fake.calls.last().unwrap(), "delete");
}

const CHECKED: &str = "schema: 1
name: c
targets: [{template: deb}]
steps:
  - name: build
    run: [make]
    expect:
      stdout: {contains: [ok], not_contains: [panic], matches: ['v\\d+']}
      files: [out/a, out/b]
  - name: after
    run: ['true']
";

fn checked(fake: &mut Fake) -> TargetOutcome {
    let suite = avm_test_spec::parse(CHECKED).unwrap();
    let plan = plan_target(&suite, Family::Linux, &[], None, false);
    run_target(&plan, fake, &mut Log::default())
}

#[test]
fn output_and_file_checks_decide_the_step() {
    let mut fake = Fake::default();
    fake.stdout.insert("build".into(), "ok v12\n".into());
    fake.files = vec!["out/a".into(), "out/b".into()];
    let o = checked(&mut fake);
    assert_eq!(o.state, TargetState::Passed, "{o:?}");
    let checks: Vec<_> = o.steps[0]
        .assertions
        .iter()
        .map(|a| (a.check.as_str(), a.passed))
        .collect();
    assert_eq!(
        checks,
        [
            ("exit code 0", true),
            ("stdout contains \"ok\"", true),
            ("stdout does not contain \"panic\"", true),
            ("stdout matches \"v\\\\d+\"", true),
            ("file \"out/a\" exists", true),
            ("file \"out/b\" exists", true)
        ]
    );

    // Each kind fails on its own.
    for (stdout, files, why) in [
        (
            "v1\n",
            vec!["out/a", "out/b"],
            "stdout contains \"ok\": not found",
        ),
        (
            "ok v1 panic\n",
            vec!["out/a", "out/b"],
            "stdout does not contain \"panic\": found",
        ),
        (
            "ok\n",
            vec!["out/a", "out/b"],
            "stdout matches \"v\\\\d+\": no match",
        ),
        ("ok v1\n", vec!["out/a"], "file \"out/b\" exists: missing"),
    ] {
        let mut fake = Fake::default();
        fake.stdout.insert("build".into(), stdout.into());
        fake.files = files.into_iter().map(str::to_owned).collect();
        let o = checked(&mut fake);
        assert_eq!(o.state, TargetState::Failed);
        assert_eq!(o.steps[0].message.as_deref(), Some(why));
        assert_eq!(o.steps[1].result, StepResult::Skipped);
    }
}

#[test]
fn the_runs_time_caps_every_command_and_ends_as_an_error() {
    let mut suite = suite();
    suite.timeout_secs = Some(30);
    let plan = plan_target(&suite, Family::Linux, &[], None, false);
    let mut fake = Fake::default();
    // The build hits the run's time, not its own 600 s.
    fake.codes.insert("build".into(), None);
    let o = run_target(&plan, &mut fake, &mut Log::default());
    assert!(
        fake.timeouts.iter().all(|t| *t <= 30),
        "{:?}",
        fake.timeouts
    );
    assert_eq!(o.state, TargetState::Error);
    assert_eq!(o.error.as_deref(), Some("the run timed out after 30 s"));
    assert_eq!(
        results(&o),
        [StepResult::Pass, StepResult::Error, StepResult::Skipped]
    );
    // A step's own timeout is a failure of that step.
    let mut fake = Fake::default();
    fake.codes.insert("build".into(), None);
    let (o, _) = run(&mut fake, false);
    assert_eq!(o.state, TargetState::Failed);
    assert_eq!(o.steps[1].message.as_deref(), Some("timed out after 600 s"));
}

#[test]
fn a_cancel_ends_the_running_step_and_always_deletes_the_vm() {
    let mut fake = Fake {
        cancel_after: Some("exec build".into()),
        ..Fake::default()
    };
    let (o, log) = run(&mut fake, true);
    assert_eq!(o.state, TargetState::Cancelled);
    assert_eq!(o.error, None);
    assert_eq!(log.last_error.as_deref(), Some("cancelled"));
    assert_eq!(
        results(&o),
        [
            StepResult::Pass,
            StepResult::Cancelled,
            StepResult::Cancelled
        ]
    );
    // No artifacts after a cancel, and preserve does not apply.
    assert!(!fake.calls.iter().any(|c| c.starts_with("download")));
    assert_eq!(&fake.calls[fake.calls.len() - 2..], ["stop", "delete"]);
    assert!(!o.preserved);

    // Cancelled while the guest boots: no steps run at all.
    let mut fake = Fake {
        cancel_after: Some("start".into()),
        ..Fake::default()
    };
    let (o, _) = run(&mut fake, false);
    assert_eq!(o.state, TargetState::Cancelled);
    assert_eq!(results(&o), [StepResult::Cancelled; 3]);
    assert_eq!(fake.calls, ["create", "start", "stop", "delete"]);
}

const LIVE: &str = "schema: 2
name: live
targets: [{template: simple-os}]
steps:
  - {name: desktop, serial: 'done failed=0', timeout_secs: 420}
  - {name: state, serial_matches: 'state (running|degraded)'}
  - {name: menu, keys: [ret, f2], when_still: true}
  - {name: shot, screenshot: desktop}
";

fn live_plan() -> TargetPlan {
    plan_target(
        &avm_test_spec::parse(LIVE).unwrap(),
        Family::Linux,
        &[],
        None,
        false,
    )
}

#[test]
fn plans_a_boot_step() {
    let suite = avm_test_spec::parse(
        "schema: 3\nname: i\ntargets: [{template: iso}]\nsteps: [{boot: disk}]\n",
    )
    .unwrap();
    let plan = plan_target(&suite, Family::Linux, &[], None, false);
    assert_eq!(plan.steps[0].command, Command::BootDisk);
    assert!(!plan.steps[0].command.runs_in_guest());
}

#[test]
fn plans_new_step_kinds() {
    let plan = live_plan();
    let commands: Vec<_> = plan.steps.iter().map(|s| s.command.clone()).collect();
    assert_eq!(
        commands,
        [
            Command::WaitSerial(SerialPattern::Contains("done failed=0".into())),
            Command::WaitSerial(SerialPattern::Matches("state (running|degraded)".into())),
            Command::Keys {
                keys: vec!["ret".into(), "f2".into()],
                when_still: true
            },
            Command::Screenshot {
                name: "desktop".into(),
                when_still: false
            },
        ]
    );
    assert_eq!(plan.steps[0].timeout_secs, 420);
    assert!(plan.steps.iter().all(|s| !s.command.runs_in_guest()));
    assert!(
        plan_target(&suite(), Family::Linux, &[], None, false)
            .steps
            .iter()
            .all(|s| s.command.runs_in_guest())
    );
}

#[test]
fn plans_the_steps_for_the_screen() {
    let suite = avm_test_spec::load(
        "schema: 4
name: gui
targets: [{template: win11}]
env: {PIN: {value: s3cret, secret: true}}
steps:
  - {login: desktop}
  - {open: [notepad.exe, a.txt], cwd: work}
  - {input: [{click: [1, 2]}, {type: {secret: PIN}}], when_still: true}
  - {screenshot: s, when_still: true}
",
    )
    .unwrap();
    let plan = plan_target(&suite, Family::Windows, &[], None, false);
    let commands: Vec<_> = plan.steps.iter().map(|s| s.command.clone()).collect();
    let actions = vec![
        ScreenAction::Click {
            on: ClickOn::At(Point { x: 1, y: 2 }),
            button: MouseButton::Left,
            count: 1,
            hold: Vec::new(),
        },
        ScreenAction::Type(TypedText::new("s3cret")),
    ];
    assert_eq!(
        commands,
        [
            Command::Login,
            Command::Open {
                program: "notepad.exe".into(),
                args: vec!["a.txt".into()]
            },
            Command::Input {
                actions,
                when_still: true
            },
            Command::Screenshot {
                name: "s".into(),
                when_still: true
            },
        ]
    );
    assert_eq!(plan.steps[1].cwd.as_deref(), Some("work"));
    assert!(plan.steps.iter().all(|s| !s.command.runs_in_guest()));
    assert!(!format!("{commands:?}").contains("s3cret"));
    let late: Vec<_> = commands.iter().map(|c| c.timeout_message(9)).collect();
    assert_eq!(
        late,
        [
            "the desktop was not open within 9 s",
            "the program was not started within 9 s",
            "the screen did not stand still, or the input was not finished, within 9 s",
            "the screen did not stand still within 9 s",
        ]
    );
}

#[test]
fn a_timed_out_serial_wait_fails_with_its_text() {
    let mut fake = Fake::default();
    fake.codes.insert("desktop".into(), None);
    fake.codes.insert("menu".into(), None);
    let mut plan = live_plan();
    for s in &mut plan.steps {
        s.continue_on_failure = true;
    }
    let o = run_target(&plan, &mut fake, &mut Log::default());
    assert_eq!(o.state, TargetState::Failed);
    assert_eq!(o.steps[0].result, StepResult::Fail);
    assert_eq!(
        o.steps[0].message.as_deref(),
        Some("serial text \"done failed=0\" not seen within 420 s")
    );
    assert_eq!(
        o.steps[2].message.as_deref(),
        Some("the screen did not stand still within 600 s")
    );
}

#[test]
fn a_passed_screenshot_step_passes() {
    let mut fake = Fake::default();
    let o = run_target(&live_plan(), &mut fake, &mut Log::default());
    assert_eq!(o.state, TargetState::Passed, "{:?}", o.steps);
    // These steps have no exit-code or output checks of their own.
    assert!(o.steps.iter().all(|s| s.assertions.is_empty()));
}

#[test]
fn a_serial_pattern_that_times_out_names_the_pattern() {
    let mut fake = Fake::default();
    fake.codes.insert("state".into(), None);
    let o = run_target(&live_plan(), &mut fake, &mut Log::default());
    assert_eq!(
        o.steps[1].message.as_deref(),
        Some("serial output did not match /state (running|degraded)/ within 600 s")
    );
}

#[test]
fn steps_and_artifacts_know_their_vm() {
    let suite = avm_test_spec::parse(
        "schema: 4\nname: t\nproject: {path: p}\ntargets: [{template: deb}]\n\
         helpers: [{name: db, template: deb}, {name: web, template: win11}]\n\
         setup: [{on: web, script: start}]\n\
         steps: [{script: ask}, {on: db, script: look, when: linux}, {on: db, run: [x], when: windows}]\n\
         artifacts: [{path: a}, {path: log/b, on: web}]\n",
    )
    .unwrap();
    let plan = plan_target(
        &suite,
        Family::Linux,
        &[Family::Linux, Family::Windows],
        Some(Path::new("/p")),
        false,
    );
    let steps: Vec<_> = plan
        .steps
        .iter()
        .map(|s| {
            let shell = match &s.command {
                Command::Script { shell, .. } => *shell,
                other => panic!("{other:?}"),
            };
            (s.on.as_deref(), shell, s.cwd.as_deref())
        })
        .collect();
    // A script gets the shell of the guest it runs in; `when` asks for the
    // target. The project is in every VM.
    assert_eq!(
        steps,
        [
            (Some("web"), Shell::Powershell, Some("project")),
            (None, Shell::Sh, Some("project")),
            (Some("db"), Shell::Sh, Some("project")),
        ]
    );
    let artifacts: Vec<_> = plan
        .artifacts
        .iter()
        .map(|a| (a.on.as_deref(), a.path.as_str()))
        .collect();
    assert_eq!(artifacts, [(None, "a"), (Some("web"), "log/b")]);

    // A failure names the VM.
    let mut driver = Fake::default();
    driver.fail.insert("download", "no such file".into());
    let mut seen = Log::default();
    let outcome = run_target(&plan, &mut driver, &mut seen);
    let error = outcome.error.unwrap();
    assert!(error.starts_with("cannot download artifact \"a\": no such file;"));
    let only_web = TargetPlan {
        artifacts: plan.artifacts[1..].to_vec(),
        ..plan
    };
    let mut driver = Fake::default();
    driver.fail.insert("download", "no such file".into());
    let outcome = run_target(&only_web, &mut driver, &mut Log::default());
    let error = outcome.error.unwrap();
    assert!(error.starts_with("cannot download artifact \"log/b\" from helper \"web\": no such"));
}

/// Runs a suite in which the server loses its power.
fn run_power(fake: &mut Fake) -> TargetOutcome {
    let suite = avm_test_spec::parse(
        "schema: 4
name: p
project: {path: proj}
targets: [{template: deb}]
helpers: [{name: server, template: deb}]
steps:
  - {name: cut, on: server, power: cut}
  - {name: ask, run: [ask]}
  - {name: back, on: server, power: restore}
artifacts: [{path: own}, {path: notes, on: server}]
",
    )
    .unwrap();
    let plan = plan_target(
        &suite,
        Family::Linux,
        &[Family::Linux],
        Some(Path::new("/p")),
        false,
    );
    run_target(&plan, fake, &mut Log::default())
}

#[test]
fn a_vm_whose_power_goes_has_its_set_up_on_the_disk() {
    let mut fake = Fake::default();
    assert_eq!(run_power(&mut fake).state, TargetState::Passed);
    assert_eq!(fake.calls[3..6], ["upload", "flush", "exec cut"]);
    // Nobody else waits for it.
    let mut fake = Fake::default();
    run(&mut fake, false);
    assert!(!fake.calls.contains(&"flush".to_owned()));
}

#[test]
fn a_vm_without_power_does_not_hide_what_failed() {
    let mut fake = Fake::default();
    fake.codes.insert("ask".into(), Some(1));
    let o = run_power(&mut fake);
    assert_eq!(o.state, TargetState::Failed, "{o:?}");
    let why = o.failure.unwrap();
    assert!(why.starts_with("step \"ask\" failed"), "{why}");
    assert!(
        why.contains("\"notes\"") && why.contains("\"server\"") && why.contains("is off"),
        "{why}"
    );
    // The other VM's artifact is there, and nobody asked the one that is off.
    assert!(fake.calls.contains(&"download own".to_owned()));
    assert!(!fake.calls.contains(&"download notes".to_owned()));
}

#[test]
fn a_vm_that_does_not_come_back_is_a_failed_step() {
    let mut fake = Fake::default();
    fake.codes.insert("back".into(), Some(1));
    fake.stderr
        .insert("back".into(), "A-VM: the VM ended: no disk\n".into());
    let o = run_power(&mut fake);
    assert_eq!(o.state, TargetState::Failed, "{o:?}");
    assert_eq!(o.steps[2].message.as_deref(), Some("the VM ended: no disk"));
    let why = o.failure.unwrap();
    assert!(why.contains("the VM ended: no disk"), "{why}");
    assert!(why.contains("did not come back"), "{why}");
    assert!(!fake.calls.contains(&"download notes".to_owned()));
}
