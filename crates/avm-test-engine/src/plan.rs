// SPDX-License-Identifier: Apache-2.0

//! What one target runs, resolved from the suite.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use avm_test_spec::input::{ScreenAction, parse_step_actions};
use avm_test_spec::{
    DEFAULT_RUN_TIMEOUT_SECS, DEFAULT_STEP_TIMEOUT_SECS, EnvValue, Expect, Family, NetworkFault,
    PowerFault, Shell, Step, Suite,
};

/// Setup steps prepare the guest; a failure there is an infrastructure
/// error. Test steps are the tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Phase {
    Setup,
    Test,
}

impl Phase {
    pub fn as_str(self) -> &'static str {
        match self {
            Phase::Setup => "setup",
            Phase::Test => "test",
        }
    }
}

/// What a `serial` or `serial_matches` step waits for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SerialPattern {
    Contains(String),
    /// A regular expression, compiled with [`avm_test_spec::compile_pattern`].
    Matches(String),
}

/// What a step does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// A program with its arguments, no shell.
    Run { program: String, args: Vec<String> },
    /// A script for `shell`.
    Script { shell: Shell, text: String },
    /// Wait for output on the VM's first serial port.
    WaitSerial(SerialPattern),
    /// Save the screen with the run's artifacts as `screenshot-<name>.png`,
    /// once it stood still if `when_still`.
    Screenshot { name: String, when_still: bool },
    /// Press keys, after the screen stood still if `when_still`.
    Keys { keys: Vec<String>, when_still: bool },
    /// Use the mouse and the keyboard, with the secrets in their places.
    Input {
        actions: Vec<ScreenAction>,
        when_still: bool,
    },
    /// Wait until the screen shows the excerpt in this file, as the suite
    /// names it.
    Shows { picture: String },
    /// Open the desktop of the template's account.
    Login,
    /// Start a program on the desktop.
    Open { program: String, args: Vec<String> },
    /// Turn the VM off, take its ISO out and start it from its disk.
    BootDisk,
    /// Break or repair the VM's connection to the test network.
    Network(NetworkFault),
    /// Cut the VM's power, or start it again and wait until it is ready.
    Power(PowerFault),
}

impl Command {
    /// Whether the step runs a command in the guest (`run`, `script`).
    /// The other kinds pass or fail by themselves.
    pub fn runs_in_guest(&self) -> bool {
        matches!(self, Command::Run { .. } | Command::Script { .. })
    }

    /// Why the step failed when it timed out.
    pub fn timeout_message(&self, secs: u32) -> String {
        match self {
            Command::WaitSerial(SerialPattern::Contains(t)) => {
                format!("serial text {t:?} not seen within {secs} s")
            }
            Command::WaitSerial(SerialPattern::Matches(p)) => {
                format!("serial output did not match /{p}/ within {secs} s")
            }
            Command::BootDisk => {
                format!("the VM was not turned off and started from its disk within {secs} s")
            }
            Command::Power(PowerFault::Restore) => {
                format!("the VM was not ready again within {secs} s")
            }
            Command::Keys { .. } | Command::Screenshot { .. } => {
                format!("the screen did not stand still within {secs} s")
            }
            Command::Shows { picture } => {
                format!("{picture:?} was not on the screen within {secs} s")
            }
            Command::Input { when_still, .. } => {
                let first = if *when_still {
                    "the screen did not stand still, or the input was not finished,"
                } else {
                    "the input was not finished"
                };
                format!("{first} within {secs} s")
            }
            Command::Login => format!("the desktop was not open within {secs} s"),
            Command::Open { .. } => format!("the program was not started within {secs} s"),
            _ => format!("timed out after {secs} s"),
        }
    }
}

/// One step as a target runs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedStep {
    pub phase: Phase,
    /// The step's name, or `setup N` / `step N` by its place in the suite.
    pub name: String,
    /// The helper it runs on; `None` is the target's own VM.
    pub on: Option<String>,
    pub command: Command,
    /// Guest working directory; `None` is the account's home.
    pub cwd: Option<String>,
    /// The suite's environment overlaid with the step's own.
    pub env: BTreeMap<String, String>,
    /// Names in `env` whose values are secret.
    pub secret_env: BTreeSet<String>,
    pub timeout_secs: u32,
    pub expect: Expect,
    pub continue_on_failure: bool,
}

impl PlannedStep {
    /// The exit codes this step accepts, for messages.
    pub fn accepted_codes(&self) -> String {
        match &self.expect.exit_code {
            None => "0".into(),
            Some(avm_test_spec::ExitCodes::One(c)) => c.to_string(),
            Some(avm_test_spec::ExitCodes::Any(cs)) => {
                let all: Vec<String> = cs.iter().map(i32::to_string).collect();
                format!("one of {}", all.join(", "))
            }
        }
    }

    /// Whether the step accepts `code`; the default is 0.
    pub fn accepts(&self, code: i32) -> bool {
        match &self.expect.exit_code {
            None => code == 0,
            Some(codes) => codes.accepts(code),
        }
    }
}

/// The project upload of a target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upload {
    /// Host directory, as `test.validate` resolved it.
    pub source: PathBuf,
    /// Guest path the copy gets.
    pub dest: String,
    pub exclude: Vec<String>,
}

/// A guest path to download after the steps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedArtifact {
    pub path: String,
    /// The helper it is on; `None` is the target's own VM.
    pub on: Option<String>,
    /// What to say when there is nothing at `path`
    /// ([`avm_test_spec::artifact_hint`]).
    pub hint: Option<String>,
}

/// Everything one target runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetPlan {
    pub family: Family,
    pub upload: Option<Upload>,
    /// Setup steps first, then test steps; only those for `family`.
    pub steps: Vec<PlannedStep>,
    pub artifacts: Vec<PlannedArtifact>,
    pub timeout_secs: u32,
    /// Keep the VM when the target fails or errors.
    pub preserve: bool,
}

fn env_of(
    base: &BTreeMap<String, EnvValue>,
    own: &BTreeMap<String, EnvValue>,
) -> (BTreeMap<String, String>, BTreeSet<String>) {
    let mut env = BTreeMap::new();
    let mut secret = BTreeSet::new();
    for (k, v) in base.iter().chain(own) {
        env.insert(k.clone(), v.value.clone());
        if v.secret {
            secret.insert(k.clone());
        } else {
            secret.remove(k);
        }
    }
    (env, secret)
}

/// A program and its arguments.
fn words(words: &[String]) -> (String, Vec<String>) {
    let mut words = words.iter().cloned();
    (words.next().unwrap_or_default(), words.collect())
}

fn planned(
    suite: &Suite,
    step: &Step,
    phase: Phase,
    position: usize,
    family: Family,
    default_cwd: Option<&str>,
) -> PlannedStep {
    let command = if let Some(text) = &step.serial {
        Command::WaitSerial(SerialPattern::Contains(text.clone()))
    } else if let Some(pattern) = &step.serial_matches {
        Command::WaitSerial(SerialPattern::Matches(pattern.clone()))
    } else if let Some(name) = &step.screenshot {
        Command::Screenshot {
            name: name.clone(),
            when_still: step.when_still,
        }
    } else if let Some(keys) = &step.keys {
        Command::Keys {
            keys: keys.clone(),
            when_still: step.when_still,
        }
    } else if let Some(actions) = &step.input {
        let secret = |name: &str| suite.secret(step, name).map(str::to_owned);
        Command::Input {
            actions: parse_step_actions(actions, &secret).expect("a suite that was checked"),
            when_still: step.when_still,
        }
    } else if let Some(picture) = &step.shows {
        Command::Shows {
            picture: picture.clone(),
        }
    } else if step.login.is_some() {
        Command::Login
    } else if let Some(open) = &step.open {
        let (program, args) = words(open);
        Command::Open { program, args }
    } else if step.boot.is_some() {
        Command::BootDisk
    } else if let Some(fault) = step.network {
        Command::Network(fault)
    } else if let Some(fault) = step.power {
        Command::Power(fault)
    } else {
        match (&step.run, &step.script) {
            (Some(run), _) => {
                let (program, args) = words(run);
                Command::Run { program, args }
            }
            (None, script) => Command::Script {
                shell: step.shell.unwrap_or_else(|| family.default_shell()),
                text: script.clone().unwrap_or_default(),
            },
        }
    };
    let (env, secret_env) = env_of(&suite.env, &step.env);
    PlannedStep {
        phase,
        name: step
            .name
            .clone()
            .unwrap_or_else(|| format!("{} {}", phase_word(phase), position + 1)),
        on: step.on.clone(),
        command,
        cwd: step.cwd.clone().or_else(|| default_cwd.map(str::to_owned)),
        env,
        secret_env,
        timeout_secs: step.timeout_secs.unwrap_or(DEFAULT_STEP_TIMEOUT_SECS),
        expect: step.expect.clone().unwrap_or_default(),
        continue_on_failure: step.continue_on_failure,
    }
}

fn phase_word(phase: Phase) -> &'static str {
    match phase {
        Phase::Setup => "setup",
        Phase::Test => "step",
    }
}

/// The plan of one target of a validated suite. `helpers` are the guest
/// families of the suite's helpers, in their order; `project_dir` is the
/// project directory `test.validate` resolved; `preserve` is the run's
/// `--preserve`, which adds to the suite's `preserve_on_failure`.
pub fn plan_target(
    suite: &Suite,
    family: Family,
    helpers: &[Family],
    project_dir: Option<&Path>,
    preserve: bool,
) -> TargetPlan {
    let upload = suite
        .project
        .as_ref()
        .zip(project_dir)
        .map(|(p, dir)| Upload {
            source: dir.to_path_buf(),
            dest: p.dest().to_owned(),
            exclude: p.exclude.clone(),
        });
    let default_cwd = upload.as_ref().map(|u| u.dest.as_str());
    let family_of = |on: &Option<String>| {
        let helper = suite.helpers.iter().zip(helpers);
        helper
            .filter(|(h, _)| Some(&h.name) == on.as_ref())
            .map(|(_, f)| *f)
            .next()
            .unwrap_or(family)
    };
    let mut steps = Vec::new();
    for (phase, list) in [(Phase::Setup, &suite.setup), (Phase::Test, &suite.steps)] {
        for (i, step) in list.iter().enumerate() {
            if step.applies_to(family) {
                let runs_on = family_of(&step.on);
                steps.push(planned(suite, step, phase, i, runs_on, default_cwd));
            }
        }
    }
    TargetPlan {
        family,
        upload,
        steps,
        artifacts: suite
            .artifacts
            .iter()
            .filter(|a| a.when.is_none_or(|w| w == family))
            .map(|a| PlannedArtifact {
                path: a.path.clone(),
                on: a.on.clone(),
                hint: avm_test_spec::artifact_hint(suite, &a.path),
            })
            .collect(),
        timeout_secs: suite.timeout_secs.unwrap_or(DEFAULT_RUN_TIMEOUT_SECS),
        preserve: preserve || suite.preserve_on_failure,
    }
}
