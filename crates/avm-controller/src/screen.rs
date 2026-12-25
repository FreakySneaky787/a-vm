// SPDX-License-Identifier: Apache-2.0

//! `vm.screen` and `vm.input`: a picture of a running VM's screen, and the
//! use of its mouse and keyboard (ADR-0043). Both work from outside,
//! through the VM's supervisor and QEMU, so they need nothing in the guest.
//!
//! What is typed may be a password, and a picture may show one. So the
//! audit log gets counts, never the text, the keys or the positions; a
//! refused action is only counted there, too; and the file of a picture is
//! gone once it is read.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use avm_domain::png::png_size;
use avm_domain::{ClientKind, VmState};
use avm_guest::encoding::base64_encode;
use avm_storage::VmRecord;
use avm_test_spec::input::{ScreenAction, parse_actions, summary};
use avm_vm::bootmenu::fingerprint;
use avm_vm::supervisor::{Command, request};
use serde::{Deserialize, Serialize};

use crate::console::ensure_display;
use crate::excerpts::Excerpts;
use crate::find::Finder;
use crate::inputplan::batches;
use crate::lifecycle::{COMMAND_TIMEOUT, now_ms};
use crate::{Actor, Caller, Controller, ControllerError, Live, Result, vm_target};

/// The longest wait for a still screen.
pub const MAX_STILL_WAIT_SECS: u32 = 60;
const DEFAULT_STILL_WAIT_SECS: u32 = 5;
/// A screen is still when nothing new came for this long.
const STILL_FOR: Duration = Duration::from_secs(1);
/// So many of the pictures that clients got of a VM can still be cut.
const KEPT_PICTURES: usize = 3;
/// The pause between two pictures of a wait.
pub(crate) const LOOK_EVERY: Duration = Duration::from_millis(250);
/// After input, before the first look: the guest has to react first.
const FIRST_LOOK: Duration = Duration::from_millis(500);
/// How long an input waits for another one on the same VM.
pub(crate) const INPUT_WAIT: Duration = Duration::from_secs(10);
/// How long `vm.input` may look for excerpts, all of them together.
pub const MAX_FIND_SECS: u32 = 60;
const DEFAULT_FIND_SECS: u32 = 10;
/// How often a wait asks whether the caller is still there.
const ASK_EVERY: Duration = Duration::from_millis(250);
/// The looks of one client on one VM are one entry of the audit log in this
/// time.
const LOOKS_IN_ONE_ENTRY: Duration = Duration::from_secs(60);

/// `vm.screen` parameters.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScreenRequest {
    pub vm: String,
    /// Wait up to this long until the screen stands still; default 5, at
    /// most [`MAX_STILL_WAIT_SECS`]. 0 takes the picture at once.
    pub wait_still_secs: Option<u32>,
}

/// `vm.input` parameters.
#[derive(Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VmInput {
    pub vm: String,
    /// See [`avm_test_spec::input`].
    pub actions: Vec<serde_json::Value>,
    /// Answer with a picture of the screen afterwards.
    #[serde(default = "yes")]
    pub screen: bool,
    /// The absolute folder where the relative path of an excerpt starts.
    #[serde(default)]
    pub base_dir: Option<PathBuf>,
    /// Wait up to this long for the excerpts, all of them together; default
    /// 10, at most [`MAX_FIND_SECS`].
    #[serde(default)]
    pub find_secs: Option<u32>,
}

pub(crate) fn yes() -> bool {
    true
}

/// Without the actions: they may type a password.
impl std::fmt::Debug for VmInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VmInput")
            .field("vm", &self.vm)
            .field("actions", &self.actions.len())
            .field("screen", &self.screen)
            .finish()
    }
}

/// A picture of a screen.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    /// Whether the screen stood still; missing when nothing was waited for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub still: Option<bool>,
    /// Its name for `picture.cut`, as long as it is one of the last three of
    /// this VM. Missing if the VM ended right after it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub picture_id: Option<String>,
    pub png_base64: String,
}

impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Picture({}x{}, still: {:?})",
            self.width, self.height, self.still
        )
    }
}

/// Result of `vm.screen`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScreenView {
    pub vm_id: String,
    pub vm_name: String,
    #[serde(flatten)]
    pub picture: Picture,
}

/// Result of `vm.input`: every action was carried out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InputDone {
    pub vm_id: String,
    pub vm_name: String,
    /// How many.
    pub actions: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen: Option<Picture>,
    /// Why there is no picture although one was asked for, for example
    /// because the input turned the VM off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen_error: Option<String>,
}

/// An agent looked at a VM's screen, or used it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScreenUse {
    /// The agent's name, as it gave it.
    pub by: String,
    pub at_ms: i64,
}

/// What a run of a VM knows about the use of its screen.
#[derive(Default)]
pub(crate) struct ScreenLog {
    used: Option<ScreenUse>,
    /// When a look of each client was last written into the audit log.
    audited: HashMap<(ClientKind, Option<String>), Instant>,
    /// Held while an input runs.
    input: Arc<AtomicBool>,
    /// The last pictures that a client got, the newest at the end. In memory
    /// only: they may show a password.
    kept: VecDeque<(String, Arc<[u8]>)>,
}

/// The right to use a VM's mouse and keyboard; given back when dropped. It
/// belongs to one run of the VM: the next one has its own.
#[derive(Debug)]
pub(crate) struct InputClaim {
    held: Arc<AtomicBool>,
    /// To the supervisor of that run.
    commands: Sender<Command>,
    /// The test run that uses it, if one does.
    test_run: Option<String>,
}

impl InputClaim {
    fn actor(&self) -> Actor<'_> {
        match &self.test_run {
            Some(run) => Actor::Run(run),
            None => Actor::Client,
        }
    }
}

impl Drop for InputClaim {
    fn drop(&mut self) {
        self.held.store(false, Ordering::SeqCst);
    }
}

/// Removes the file of a picture.
struct PictureFile(PathBuf);

impl Drop for PictureFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Decides when a screen stands still: for a second, there was only one
/// picture, or two that took turns. So a blinking cursor stands still, and a
/// progress bar or a turning circle does not.
#[derive(Default)]
pub(crate) struct Stillness {
    seen: HashSet<u64>,
    /// Since when only the pictures in `last` have been there.
    changed: Option<Instant>,
    /// The last picture, and the one that takes turns with it.
    last: [Option<u64>; 2],
}

impl Stillness {
    /// `picture` is a fingerprint. Returns whether the screen is still.
    pub(crate) fn see(&mut self, picture: u64, now: Instant) -> bool {
        self.seen.insert(picture);
        let [last, before] = self.last;
        if Some(picture) != last {
            self.last = [Some(picture), last];
            if Some(picture) != before {
                self.changed = Some(now);
            }
        }
        self.changed
            .is_some_and(|t| now.saturating_duration_since(t) >= STILL_FOR)
    }

    /// Whether it stands still by now.
    pub(crate) fn is_still(&self) -> bool {
        self.is_still_for(STILL_FOR)
    }

    /// ... for this long.
    pub(crate) fn is_still_for(&self, time: Duration) -> bool {
        self.changed.is_some_and(|t| t.elapsed() >= time)
    }

    fn has_seen(&self, picture: u64) -> bool {
        self.seen.contains(&picture)
    }
}

pub(crate) const GONE: &str = "the caller stopped waiting";

/// What the audit log gets of an input.
#[derive(Default)]
struct InputAudit {
    target: Option<String>,
    detail: Option<String>,
    /// An excerpt was not where it should be.
    missed: bool,
}

impl Live {
    /// Keeps a picture that a client gets; its id, unless the VM has ended.
    fn keep_picture(&self, vm: &str, png: &[u8]) -> Option<String> {
        let mut runs = self.runs();
        let kept = &mut runs.get_mut(vm)?.screen.kept;
        let same = kept.iter().position(|(_, old)| **old == *png);
        let picture = match same.and_then(|i| kept.remove(i)) {
            Some(picture) => picture,
            None => (picture_id()?, png.into()),
        };
        let id = picture.0.clone();
        kept.push_back(picture);
        if kept.len() > KEPT_PICTURES {
            kept.pop_front();
        }
        Some(id)
    }

    /// A picture that a client got of this run of the VM.
    pub(crate) fn kept_picture(&self, vm: &str, id: &str) -> Option<Arc<[u8]>> {
        let runs = self.runs();
        let kept = &runs.get(vm)?.screen.kept;
        (kept.iter().find(|(name, _)| name == id)).map(|(_, png)| png.clone())
    }

    pub(crate) fn screen_used(&self, id: &str) -> Option<ScreenUse> {
        self.runs().get(id).and_then(|r| r.screen.used.clone())
    }

    /// Remembers that an agent used the screen. A person sees what they do
    /// themselves.
    pub(crate) fn note_screen_use(&self, id: &str, client: &Caller) {
        if client.is_agent()
            && let Some(run) = self.runs().get_mut(id)
        {
            run.screen.used = Some(ScreenUse {
                by: client.agent.clone().unwrap_or_else(|| "an agent".into()),
                at_ms: now_ms(),
            });
        }
    }

    /// Whether a look of `client` belongs into the audit log: the first one
    /// of each minute.
    fn note_look(&self, id: &str, client: &Caller) -> bool {
        let mut runs = self.runs();
        let Some(run) = runs.get_mut(id) else {
            return true;
        };
        let now = Instant::now();
        let last = run
            .screen
            .audited
            .entry((client.kind, client.agent.clone()));
        match last {
            std::collections::hash_map::Entry::Occupied(mut last) => {
                let due = now.duration_since(*last.get()) >= LOOKS_IN_ONE_ENTRY;
                if due {
                    last.insert(now);
                }
                due
            }
            std::collections::hash_map::Entry::Vacant(first) => {
                first.insert(now);
                true
            }
        }
    }
}

impl Controller {
    /// `vm.screen`: a picture of a running VM's screen. `going` is asked at
    /// least once a second whether the caller still waits.
    pub fn vm_screen(
        &self,
        client: &Caller,
        req: &ScreenRequest,
        going: &mut dyn FnMut() -> bool,
    ) -> Result<ScreenView> {
        let mut target = None;
        let result = self.see(req, &mut target, going);
        let first = match &result {
            Ok(view) => {
                self.live.note_screen_use(&view.vm_id, client);
                self.live.note_look(&view.vm_id, client)
            }
            Err(_) => true,
        };
        if first {
            self.audit_result(
                client,
                "vm.screen",
                target,
                result.as_ref().map(|_| ()),
                None,
            )?;
        }
        result
    }

    fn see(
        &self,
        req: &ScreenRequest,
        target: &mut Option<String>,
        going: &mut dyn FnMut() -> bool,
    ) -> Result<ScreenView> {
        let wait = req.wait_still_secs.unwrap_or(DEFAULT_STILL_WAIT_SECS);
        if wait > MAX_STILL_WAIT_SECS {
            return Err(ControllerError::invalid(format!(
                "wait_still_secs: at most {MAX_STILL_WAIT_SECS}"
            )));
        }
        let vm = Self::find_vm(&self.store(), &req.vm)?;
        *target = vm_target(&vm.id);
        ensure_display(&vm)?;
        ensure_on(&vm, "its screen exists")?;
        let picture = self.wait_for_picture(&vm, Duration::from_secs(u64::from(wait)), going)?;
        Ok(ScreenView {
            vm_id: vm.id,
            vm_name: vm.config.name,
            picture,
        })
    }

    /// `vm.input`: uses the mouse and the keyboard of a running VM. Either
    /// all actions make sense, or nothing is done. `going` is asked at least
    /// once a second whether the caller still waits; without it, the rest is
    /// not done.
    pub fn vm_input(
        &self,
        client: &Caller,
        req: &VmInput,
        going: &mut dyn FnMut() -> bool,
    ) -> Result<InputDone> {
        let mut audit = InputAudit::default();
        let result = self.act(client, req, &mut audit, going);
        self.audit_input(client, audit, &result)?;
        result
    }

    /// The same for a step of a test run: the actions are read already, and
    /// nobody gets a picture.
    pub(crate) fn vm_input_as(
        &self,
        client: &Caller,
        actor: Actor<'_>,
        reference: &str,
        actions: &[ScreenAction],
        finder: &mut Finder<'_>,
        going: &mut dyn FnMut() -> bool,
    ) -> Result<()> {
        let mut audit = InputAudit {
            detail: Some(summary(actions)),
            ..InputAudit::default()
        };
        let result = self
            .vm_for_input(reference, actor, &mut audit.target)
            .and_then(|vm| self.act_on(client, actor, &vm, actions, finder, going));
        audit.missed = finder.missed.is_some();
        self.audit_input(client, audit, &result)?;
        result
    }

    fn audit_input<T>(&self, client: &Caller, audit: InputAudit, result: &Result<T>) -> Result<()> {
        // What is wrong with an action may tell what it was to type, and a
        // miss says where the screen came close.
        let hidden = match audit.missed {
            true => ControllerError::Failed(
                "the screen did not show an excerpt, or showed it several times".into(),
            ),
            false => ControllerError::invalid("an action was refused"),
        };
        let outcome = match result {
            Ok(_) => Ok(()),
            Err(ControllerError::Invalid { .. }) => Err(&hidden),
            Err(_) if audit.missed => Err(&hidden),
            Err(e) => Err(e),
        };
        self.audit_result(client, "vm.input", audit.target, outcome, audit.detail)
    }

    fn vm_for_input(
        &self,
        reference: &str,
        actor: Actor<'_>,
        target: &mut Option<String>,
    ) -> Result<VmRecord> {
        let store = self.store();
        let vm = Self::find_vm(&store, reference)?;
        *target = vm_target(&vm.id);
        self.live.ensure_free(&store, &vm, actor)?;
        Ok(vm)
    }

    fn act(
        &self,
        client: &Caller,
        req: &VmInput,
        audit: &mut InputAudit,
        going: &mut dyn FnMut() -> bool,
    ) -> Result<InputDone> {
        let vm = self.vm_for_input(&req.vm, Actor::Client, &mut audit.target)?;
        let actions = parse_actions(&req.actions).map_err(|wrong| {
            let wrong: Vec<String> = wrong
                .into_iter()
                .map(|(i, why)| format!("actions[{i}]: {why}"))
                .collect();
            ControllerError::invalid(wrong.join("; "))
        })?;
        audit.detail = Some(summary(&actions));
        let excerpts = self.excerpts_of(client, req, &actions)?;
        let find_secs = req.find_secs.unwrap_or(DEFAULT_FIND_SECS);
        let mut finder = Finder::within(&excerpts, Duration::from_secs(find_secs.into()));
        let done = self.act_on(client, Actor::Client, &vm, &actions, &mut finder, going);
        audit.missed = finder.missed.is_some();
        done?;
        let (screen, screen_error) = self.picture_after(&vm, req.screen, going);
        Ok(InputDone {
            vm_id: vm.id,
            vm_name: vm.config.name,
            actions: actions.len(),
            screen,
            screen_error,
        })
    }

    /// The files with excerpts that the actions of a request name.
    fn excerpts_of(
        &self,
        client: &Caller,
        req: &VmInput,
        actions: &[ScreenAction],
    ) -> Result<Excerpts> {
        if !(1..=MAX_FIND_SECS).contains(&req.find_secs.unwrap_or(DEFAULT_FIND_SECS)) {
            return Err(ControllerError::invalid(format!(
                "find_secs: 1 to {MAX_FIND_SECS}"
            )));
        }
        if let Some(dir) = &req.base_dir
            && !dir.is_absolute()
        {
            return Err(ControllerError::invalid(format!(
                "base_dir {} must be an absolute host path",
                dir.display()
            )));
        }
        let names = actions.iter().filter_map(ScreenAction::picture);
        let no_base = "a relative path needs base_dir, the folder where it starts";
        let (excerpts, mut wrong) =
            self.read_excerpts(client, req.base_dir.as_deref(), no_base, names);
        let first =
            (actions.iter().enumerate()).find_map(|(i, a)| Some((i, wrong.remove(a.picture()?)?)));
        match first {
            None => Ok(excerpts),
            Some((i, ControllerError::Invalid { message, .. })) => Err(ControllerError::invalid(
                format!("actions[{i}].click.picture: {message}"),
            )),
            Some((_, e)) => Err(e),
        }
    }

    /// Carries out the actions one after the other.
    fn act_on(
        &self,
        client: &Caller,
        actor: Actor<'_>,
        vm: &VmRecord,
        actions: &[ScreenAction],
        finder: &mut Finder<'_>,
        going: &mut dyn FnMut() -> bool,
    ) -> Result<()> {
        let name = &vm.config.name;
        ensure_display(vm)?;
        if vm.state == VmState::Paused {
            return Err(ControllerError::InvalidState(format!(
                "VM {name:?} is paused and takes no input; resume it first"
            )));
        }
        ensure_on(vm, "it takes input")?;
        let claim = self.claim_input(&vm.id, name, actor, INPUT_WAIT, going)?;
        self.ensure_ours(&vm.id, &claim)?;
        // The list's name in what was asked for.
        let field = match actor {
            Actor::Client => "actions",
            Actor::Run(_) => "input",
        };
        let size = self.check_positions(vm, field, actions)?;
        for (i, action) in actions.iter().enumerate() {
            // Also when the action is not finished.
            self.live.note_screen_use(&vm.id, client);
            let done = match action.picture() {
                Some(file) => self.click_on_excerpt(vm, &claim, finder, (file, action), going),
                None => self.carry_out(&vm.id, &claim, action, size, going),
            };
            done.map_err(|why| {
                ControllerError::Failed(format!(
                    "the input into VM {name:?} ended after {i} of {} actions: {why}",
                    actions.len()
                ))
            })?;
        }
        self.live.note_screen_use(&vm.id, client);
        Ok(())
    }

    /// The screen after something was done to it, or why there is no picture;
    /// neither unless it is `wanted`.
    pub(crate) fn picture_after(
        &self,
        vm: &VmRecord,
        wanted: bool,
        going: &mut dyn FnMut() -> bool,
    ) -> (Option<Picture>, Option<String>) {
        if !wanted {
            return (None, None);
        }
        let picture = pause(FIRST_LOOK, going)
            .map_err(ControllerError::Failed)
            .and_then(|()| {
                let wait = Duration::from_secs(u64::from(DEFAULT_STILL_WAIT_SECS));
                self.wait_for_picture(vm, wait, going)
            });
        match picture {
            Ok(picture) => (Some(picture), None),
            Err(e) => (None, Some(e.to_string())),
        }
    }

    /// Waits until the screen stands still, at most `wait`, or until `going`
    /// says no. A screen that cannot be read just takes the whole time.
    /// Returns what it saw.
    pub(crate) fn settle(
        &self,
        vm: &VmRecord,
        wait: Duration,
        going: &mut dyn FnMut() -> bool,
    ) -> Stillness {
        let deadline = Instant::now() + wait;
        let mut stillness = Stillness::default();
        while Instant::now() < deadline && going() {
            let now = Instant::now();
            if self
                .take_picture(&vm.id)
                .is_ok_and(|png| stillness.see(fingerprint(&png), now))
            {
                break;
            }
            let _ = pause(LOOK_EVERY, going);
        }
        stillness
    }

    /// Whether the screen shows, within `wait`, something that `before` has
    /// not seen.
    pub(crate) fn shows_something_new(
        &self,
        vm: &VmRecord,
        before: &Stillness,
        wait: Duration,
        going: &mut dyn FnMut() -> bool,
    ) -> bool {
        let deadline = Instant::now() + wait;
        while Instant::now() < deadline && going() {
            if self
                .take_picture(&vm.id)
                .is_ok_and(|png| !before.has_seen(fingerprint(&png)))
            {
                return true;
            }
            let _ = pause(LOOK_EVERY, going);
        }
        false
    }

    /// One input at a time: two that type at once would mix their texts.
    /// Waits up to `wait` for the other one.
    pub(crate) fn claim_input(
        &self,
        id: &str,
        name: &str,
        actor: Actor<'_>,
        wait: Duration,
        going: &mut dyn FnMut() -> bool,
    ) -> Result<InputClaim> {
        let (held, commands) = self
            .live
            .runs()
            .get(id)
            .map(|r| (Arc::clone(&r.screen.input), r.commands.clone()))
            .ok_or_else(|| {
                ControllerError::InvalidState(format!("VM {name:?} is no longer running"))
            })?;
        let deadline = Instant::now() + wait;
        while held.swap(true, Ordering::SeqCst) {
            if Instant::now() >= deadline {
                return Err(ControllerError::InvalidState(format!(
                    "another input into VM {name:?} is not finished yet; try again"
                )));
            }
            pause(ASK_EVERY, going).map_err(ControllerError::Failed)?;
        }
        let test_run = match actor {
            Actor::Run(run) => Some(run.to_owned()),
            Actor::Client => None,
        };
        Ok(InputClaim {
            held,
            commands,
            test_run,
        })
    }

    /// The VM is still in the run that `claim` belongs to, and no test run
    /// or slow operation has taken it since. An input can last minutes, so
    /// this is asked before each part of it.
    fn ensure_ours(&self, id: &str, claim: &InputClaim) -> Result<()> {
        let same = self
            .live
            .runs()
            .get(id)
            .is_some_and(|r| Arc::ptr_eq(&r.screen.input, &claim.held));
        if !same {
            return Err(ControllerError::InvalidState("the VM stopped".into()));
        }
        let store = self.store();
        let vm = Self::find_vm(&store, id)?;
        self.live.ensure_free(&store, &vm, claim.actor())
    }

    /// Refuses a position that is not on the screen as it is now. Returns
    /// the size of the screen, if the actions need it.
    fn check_positions(
        &self,
        vm: &VmRecord,
        field: &str,
        actions: &[ScreenAction],
    ) -> Result<(u32, u32)> {
        if actions.iter().all(|a| a.points().is_empty()) {
            return Ok((1, 1));
        }
        let name = &vm.config.name;
        let png = self
            .take_picture(&vm.id)
            .map_err(|why| ControllerError::Failed(format!("the screen of VM {name:?}: {why}")))?;
        let (width, height) = png_size(&png).ok_or_else(|| unreadable(name))?;
        let outside: Vec<String> = actions
            .iter()
            .enumerate()
            .flat_map(|(i, a)| a.points().into_iter().map(move |p| (i, p)))
            .filter(|(_, p)| p.x >= width || p.y >= height)
            .map(|(i, p)| format!("{field}[{i}]: [{}, {}] is outside", p.x, p.y))
            .collect();
        if outside.is_empty() {
            return Ok((width, height));
        }
        Err(ControllerError::invalid(format!(
            "{}; the screen of VM {name:?} is {width}x{height} now, counted from 0 at the top \
             left",
            outside.join("; ")
        )))
    }

    pub(crate) fn carry_out(
        &self,
        id: &str,
        claim: &InputClaim,
        action: &ScreenAction,
        size: (u32, u32),
        going: &mut dyn FnMut() -> bool,
    ) -> std::result::Result<(), String> {
        let ours = || self.ensure_ours(id, claim).map_err(|e| e.to_string());
        if let ScreenAction::Wait(ms) = action {
            pause(Duration::from_millis(u64::from(*ms)), going)?;
            return ours();
        }
        for events in batches(action, size) {
            if !going() {
                return Err(GONE.into());
            }
            ours()?;
            request(
                &claim.commands,
                |reply| Command::Input { events, reply },
                COMMAND_TIMEOUT,
            )?;
        }
        Ok(())
    }

    /// Takes pictures until the screen stands still, at most for `wait`; the
    /// last one is the answer.
    fn wait_for_picture(
        &self,
        vm: &VmRecord,
        wait: Duration,
        going: &mut dyn FnMut() -> bool,
    ) -> Result<Picture> {
        let deadline = Instant::now() + wait;
        let mut stillness = Stillness::default();
        let mut last = None;
        let (png, still) = loop {
            let now = Instant::now();
            match self.take_picture(&vm.id) {
                Ok(png) if wait.is_zero() => break (png, None),
                Ok(png) => {
                    if stillness.see(fingerprint(&png), now) {
                        break (png, Some(true));
                    }
                    last = Some(png);
                }
                // While a guest restarts there may be no screen for a moment.
                Err(why) if self.live.commands(&vm.id).is_none() || now >= deadline => {
                    if self.live.commands(&vm.id).is_some()
                        && let Some(png) = last.take()
                    {
                        break (png, Some(false));
                    }
                    return Err(self.no_picture(vm, &why));
                }
                Err(_) => {}
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero()
                && let Some(png) = last.take()
            {
                break (png, Some(false));
            }
            pause(LOOK_EVERY.min(left), going).map_err(ControllerError::Failed)?;
        };
        let (width, height) = png_size(&png).ok_or_else(|| unreadable(&vm.config.name))?;
        Ok(Picture {
            width,
            height,
            still,
            picture_id: self.live.keep_picture(&vm.id, &png),
            png_base64: base64_encode(&png),
        })
    }

    /// Why there is no picture: the VM ended, or QEMU's reason.
    pub(crate) fn no_picture(&self, vm: &VmRecord, why: &str) -> ControllerError {
        let name = &vm.config.name;
        match self.store().vm(&vm.id) {
            Ok(Some(now)) if !is_on(now.state) => ControllerError::InvalidState(format!(
                "VM {name:?} is {} now, so it has no screen",
                now.state
            )),
            _ => ControllerError::Failed(format!("the screen of VM {name:?}: {why}")),
        }
    }

    pub(crate) fn take_picture(&self, id: &str) -> std::result::Result<Vec<u8>, String> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let commands = self.live.commands(id).ok_or("the VM is not running")?;
        let number = NEXT.fetch_add(1, Ordering::SeqCst);
        let file = PictureFile(self.vm_run_dir(id).join(format!("screen-{number}.png")));
        request(
            &commands,
            |reply| Command::Screendump {
                path: file.0.clone(),
                reply,
            },
            COMMAND_TIMEOUT,
        )?;
        std::fs::read(&file.0).map_err(|e| format!("cannot read the picture: {e}"))
    }
}

/// Random: a counter would name another picture once `avmd` began anew.
fn picture_id() -> Option<String> {
    let mut bytes = [0u8; 4];
    getrandom::fill(&mut bytes).ok()?;
    Some(format!("{:08x}", u32::from_be_bytes(bytes)))
}

fn unreadable(name: &str) -> ControllerError {
    ControllerError::Failed(format!(
        "the screen of VM {name:?}: QEMU wrote no readable picture"
    ))
}

/// A guest that shuts down still shows its screen, and may ask something.
fn is_on(state: VmState) -> bool {
    matches!(
        state,
        VmState::Running | VmState::Paused | VmState::ShuttingDown
    )
}

fn ensure_on(vm: &VmRecord, what: &str) -> Result<()> {
    if is_on(vm.state) {
        return Ok(());
    }
    Err(ControllerError::InvalidState(format!(
        "VM {:?} is {}; {what} only while it runs",
        vm.config.name, vm.state
    )))
}

/// Waits, and asks meanwhile whether the caller is still there.
pub(crate) fn pause(
    time: Duration,
    going: &mut dyn FnMut() -> bool,
) -> std::result::Result<(), String> {
    let end = Instant::now() + time;
    loop {
        if !going() {
            return Err(GONE.into());
        }
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        std::thread::sleep(left.min(ASK_EVERY));
    }
}
