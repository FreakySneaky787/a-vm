// SPDX-License-Identifier: Apache-2.0

//! The steps of a run that use the screen (ADR-0043): pictures, keys, the
//! mouse and the keyboard, the login to a desktop, programs on it, and
//! waiting for an excerpt of the screen (ADR-0044).
//!
//! What such a step cannot do is what the test found out: the step fails,
//! says why and keeps a picture. Only a VM that is gone is an error.

use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use avm_test_engine::{Command, ExecDone, PlannedStep, Stream};
use avm_test_spec::input::{ScreenAction, summary};
use avm_vm::bootmenu::fingerprint;

use super::{KEY_PAUSE, TargetDriver};
use crate::console::ensure_display;
use crate::desktop::{GuestLogin, GuestOpen};
use crate::find::{Finder, Missed};
use crate::runs::safe_component;
use crate::screen::{INPUT_WAIT, LOOK_EVERY, Stillness};
use crate::{Controller, ControllerError};

/// A screen stands still for a step when nothing new came for this long.
/// Longer than for an agent, who can look again: a program that was just
/// opened or clicked needs a moment before anything changes.
const STILL_FOR: Duration = Duration::from_secs(2);

/// How a step on the screen went, but for its time.
enum Went {
    /// Done; what the step's log says about it.
    Well(String),
    /// Not done until the deadline.
    TooLate,
    Wrong(String),
}

impl TargetDriver<'_> {
    pub(super) fn exec_on_screen(
        &mut self,
        step: &PlannedStep,
        timeout_secs: u32,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecDone, String> {
        let started = Instant::now();
        let deadline = started + Duration::from_secs(timeout_secs.into());
        let vm = Controller::find_vm(&self.ctl.store(), self.vm()?).map_err(|e| e.to_string())?;
        ensure_display(&vm).map_err(|e| e.to_string())?;
        let excerpts = Arc::clone(&self.excerpts);
        let mut finder = Finder::until(&excerpts, deadline);
        let mut went = self.use_screen(step, deadline, &mut finder)?;
        for note in &finder.notes {
            output(Stream::Stdout, format!("A-VM: {note}\n").as_bytes());
        }
        let cut_short = timeout_secs < step.timeout_secs && Instant::now() >= deadline;
        if finder.missed.is_some() && cut_short {
            // The run had no more time; the excerpt might have come.
            went = Went::TooLate;
        }
        let exit_code = match &went {
            Went::Well(said) => {
                if !said.is_empty() {
                    output(Stream::Stdout, format!("A-VM: {said}\n").as_bytes());
                }
                Some(0)
            }
            Went::TooLate => None,
            Went::Wrong(why) => {
                output(Stream::Stderr, format!("A-VM: {why}\n").as_bytes());
                Some(1)
            }
        };
        if exit_code != Some(0) {
            match &finder.missed {
                Some(missed) => self.keep_missed(&step.name, missed, output),
                None => self.keep_picture_of(&step.name, exit_code.is_none(), output),
            }
        }
        Ok(ExecDone {
            exit_code,
            timed_out: exit_code.is_none(),
            seconds: started.elapsed().as_secs_f64(),
        })
    }

    fn use_screen(
        &mut self,
        step: &PlannedStep,
        deadline: Instant,
        finder: &mut Finder<'_>,
    ) -> Result<Went, String> {
        if let Command::Keys {
            when_still: true, ..
        }
        | Command::Screenshot {
            when_still: true, ..
        }
        | Command::Input {
            when_still: true, ..
        } = &step.command
            && let Some(why_not) = self.wait_still(deadline)?
        {
            return Ok(why_not);
        }
        match &step.command {
            Command::Screenshot { name, .. } => self.keep_screenshot(name, step.on.as_deref()),
            Command::Keys { keys, .. } => self.press_keys(keys),
            Command::Input { actions, .. } => self.act(actions, deadline, finder),
            Command::Shows { picture } => self.wait_until_shown(picture, deadline, finder),
            Command::Login => self.log_in_to_desktop(deadline),
            Command::Open { program, args } => self.open_program(step, program, args, deadline),
            other => Err(format!("not a step on the screen: {other:?}")),
        }
    }

    /// Waits until the screen stands still; how the step went when it did not
    /// until `deadline`.
    fn wait_still(&self, deadline: Instant) -> Result<Option<Went>, String> {
        let vm = self.vm()?;
        let boot = self.boots();
        let mut stillness = Stillness::default();
        loop {
            let unseen = match self.ctl.take_picture(vm) {
                Ok(png) => {
                    stillness.see(fingerprint(&png), Instant::now());
                    if stillness.is_still_for(STILL_FOR) {
                        return Ok(None);
                    }
                    None
                }
                // While a guest restarts there may be no screen for a moment.
                Err(why) => Some(format!("the screen could not be seen: {why}")),
            };
            if let Some(why) = self
                .wait_ends("a still screen")
                .or_else(|| self.rebooted_since(boot))
            {
                return Err(why);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(Some(unseen.map_or(Went::TooLate, Went::Wrong)));
            }
            std::thread::sleep(LOOK_EVERY.min(left));
        }
    }

    fn keep_screenshot(&self, name: &str, on: Option<&str>) -> Result<Went, String> {
        let name = safe_component(name);
        let file = self
            .picture_file(&match on {
                None => name,
                Some(on) => format!("{on}-{name}"),
            })
            .map_err(|e| format!("cannot create {}: {e}", self.artifacts_dir.display()))?;
        let path = self.artifacts_dir.join(file);
        self.screendump(&path)?;
        let bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let total = self.artifact_bytes.fetch_add(bytes, Ordering::SeqCst) + bytes;
        if total > self.max_artifact_bytes {
            return Err(format!(
                "the run's artifacts are larger than max_artifact_bytes ({})",
                avm_domain::format_size(self.max_artifact_bytes)
            ));
        }
        Ok(Went::Well(String::new()))
    }

    fn press_keys(&self, keys: &[String]) -> Result<Went, String> {
        let commands = self.vm_commands()?;
        for (i, key) in keys.iter().enumerate() {
            if i > 0 {
                std::thread::sleep(KEY_PAUSE);
            }
            let qcode = key.clone();
            avm_vm::supervisor::request(
                &commands,
                |reply| avm_vm::supervisor::Command::SendKey { qcode, reply },
                crate::lifecycle::COMMAND_TIMEOUT,
            )
            .map_err(|e| format!("pressing {key}: {e}"))?;
        }
        Ok(Went::Well(String::new()))
    }

    fn act(
        &self,
        actions: &[ScreenAction],
        deadline: Instant,
        finder: &mut Finder<'_>,
    ) -> Result<Went, String> {
        let vm = self.vm()?;
        let (boot, looking) = (self.boots(), Rc::clone(&finder.looking));
        // What it looks for does not come back with another session.
        let mut ended = None;
        let result =
            self.ctl
                .vm_input_as(self.client, self.actor(), vm, actions, finder, &mut || {
                    if looking.get() {
                        ended = self.rebooted_since(boot);
                    }
                    ended.is_none() && self.goes_on(deadline)
                });
        if let Some(why) = ended {
            return Err(why);
        }
        if finder.missed.is_some() {
            return self.judge_missed(result);
        }
        self.judge(deadline, result.map(|()| summary(actions)))
    }

    /// `shows`: it holds the VM's input meanwhile, because it may move the
    /// pointer.
    fn wait_until_shown(
        &self,
        picture: &str,
        deadline: Instant,
        finder: &mut Finder<'_>,
    ) -> Result<Went, String> {
        let vm = Controller::find_vm(&self.ctl.store(), self.vm()?).map_err(|e| e.to_string())?;
        let boot = self.boots();
        let name = &vm.config.name;
        let claim = self
            .ctl
            .claim_input(&vm.id, name, self.actor(), INPUT_WAIT, &mut || {
                self.goes_on(deadline)
            });
        let claim = match claim {
            Ok(claim) => claim,
            Err(e) => return self.judge(deadline, Err(e)),
        };
        let mut ended = None;
        let result = self
            .ctl
            .wait_for_excerpt(&vm, &claim, finder, picture, &mut || {
                ended = (self.wait_ends("the screen")).or_else(|| self.rebooted_since(boot));
                ended.is_none()
            });
        if let Some(why) = ended {
            return Err(why);
        }
        let result = result.map_err(ControllerError::Failed);
        if finder.missed.is_some() {
            return self.judge_missed(result);
        }
        self.judge(deadline, result.map(|()| String::new()))
    }

    /// An excerpt was not where it should be: the test found that out, also
    /// when the time is up, unless the VM is gone.
    fn judge_missed(&self, result: crate::Result<()>) -> Result<Went, String> {
        // No deadline: the reason says more than that it was too late.
        let never = Instant::now() + Duration::from_secs(60);
        self.judge(never, result.map(|()| String::new()))
    }

    /// Keeps the screen on which an excerpt was missing, and the excerpt.
    fn keep_missed(&self, step: &str, missed: &Missed, output: &mut dyn FnMut(Stream, &[u8])) {
        let step = safe_component(step);
        let mut keep = |what: &str, says: &str, png: &[u8]| {
            let kept = self
                .picture_file(&format!("{what}-{step}"))
                .and_then(|file| {
                    std::fs::write(self.artifacts_dir.join(&file), png)?;
                    Ok(file)
                });
            if let Ok(file) = kept {
                self.artifact_bytes
                    .fetch_add(png.len() as u64, Ordering::SeqCst);
                let line = format!("A-VM: {says} is {file} with the artifacts\n");
                output(Stream::Stdout, line.as_bytes());
            }
        };
        if let Some(screen) = &missed.screen {
            keep("failure", "the screen at the failure", screen);
        }
        keep("expected", "what was looked for", &missed.excerpt);
    }

    fn log_in_to_desktop(&self, deadline: Instant) -> Result<Went, String> {
        let req = GuestLogin {
            vm: self.vm()?.to_owned(),
            password: None,
            screen: false,
        };
        let result = self
            .ctl
            .guest_login_as(self.client, self.actor(), &req, &mut || {
                self.goes_on(deadline)
            });
        let said = result.map(|done| match done.opened {
            true => format!("opened the desktop of the account {:?}", done.user),
            false => "the desktop was open already".to_owned(),
        });
        self.judge(deadline, said)
    }

    fn open_program(
        &self,
        step: &PlannedStep,
        program: &str,
        args: &[String],
        deadline: Instant,
    ) -> Result<Went, String> {
        let req = GuestOpen {
            vm: self.vm()?.to_owned(),
            program: program.to_owned(),
            args: args.to_vec(),
            cwd: step.cwd.clone(),
            env: step.env.clone(),
            screen: false,
        };
        let result = self
            .ctl
            .guest_open_as(self.client, self.actor(), &req, &mut || {
                self.goes_on(deadline)
            });
        let said = result.map(|done| match done.asks {
            false => format!("started {program:?}"),
            true => format!(
                "Windows asks something on the screen before it starts {program:?}; an `input` \
                 step can answer"
            ),
        });
        self.judge(deadline, said)
    }

    /// Whether an operation of a step may go on.
    fn goes_on(&self, deadline: Instant) -> bool {
        !self.is_cancelled() && Instant::now() < deadline
    }

    /// Tells what the test found out from what keeps it from finding out.
    fn judge(&self, deadline: Instant, result: crate::Result<String>) -> Result<Went, String> {
        let why = match result {
            Ok(said) => return Ok(Went::Well(said)),
            Err(ControllerError::Internal(why)) => return Err(why),
            Err(e) => e.to_string(),
        };
        if self.is_cancelled() {
            return Err("the command was cancelled".into());
        }
        if self.vm_commands().is_err() || !self.vm_state()?.is_active() {
            return Err(format!("the VM stopped: {why}"));
        }
        if Instant::now() >= deadline {
            return Ok(Went::TooLate);
        }
        Ok(Went::Wrong(why))
    }
}
