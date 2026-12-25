// SPDX-License-Identifier: Apache-2.0

//! `guest.login` and `guest.open` (ADR-0043): opening the desktop of a VM
//! from a Windows template, and starting programs on it.
//!
//! The login works from both sides: a script in the guest checks or sets the
//! password and watches for the desktop ([`avm_guest::windesktop`]), and the
//! password is typed at the VM's keyboard, as a person would. It is never
//! logged, audited, returned or part of an error.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use avm_domain::{ClientKind, GuestProfile};
use avm_guest::{
    LOGIN_CLOSED, LOGIN_NOT_OPENED, LOGIN_OTHER_ACCOUNT, LOGIN_WRONG_PASSWORD, LoginLine,
    LoginPassword, OPEN_NO_DESKTOP, OPEN_REFUSED, WindowsOp, check_guest_password, is_env_name,
    login_line, started_line, windows_login_op, windows_open_op,
};
use avm_storage::VmRecord;
use avm_test_spec::input::{ScreenAction, TypedText};
use serde::{Deserialize, Serialize};

use crate::console::ensure_display;
use crate::exec::{GuestProcess, audited_program, check_words};
use crate::guest::GuestTarget;
use crate::screen::{GONE, INPUT_WAIT, InputClaim, Picture, Stillness, yes};
use crate::{Actor, Caller, Controller, ControllerError, Result, ssh_failure_reason, vm_target};

/// From the first key to the open desktop.
const OPENS_WITHIN: Duration = Duration::from_secs(60);
/// How long the script in the guest watches: longer than anything here, but
/// not for ever if nobody ends it.
const WATCH_SECS: u32 = 120;
/// Until the script has dealt with the password.
const ANSWERS_WITHIN: Duration = Duration::from_secs(60);
/// Before the first key: the guest may still be greeting.
const FIRST_STILL: Duration = Duration::from_secs(15);
/// Until the password field is there.
const FIELD_STILL: Duration = Duration::from_secs(4);
/// Until a character shows in the field.
const CHARACTER_SHOWS: Duration = Duration::from_secs(2);
/// Until the script says that the desktop is open, once it is.
const SCRIPT_SEES: Duration = Duration::from_millis(1500);
/// Until a typed password has opened the desktop.
const OPENS_AFTER: Duration = Duration::from_secs(14);
/// How often Enter is pressed at most, in case keys get lost. Each may be a
/// wrong password, and Windows locks an account after ten.
const TRIES: usize = 5;
/// stderr kept for the error message.
const MAX_STDERR: u64 = 8 << 10;

/// `guest.login` parameters.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuestLogin {
    pub vm: String,
    /// The password of the template's account. Without one, A-VM chooses it
    /// itself, but only in a VM that an agent made.
    pub password: Option<String>,
    /// Answer with a picture of the desktop.
    #[serde(default = "yes")]
    pub screen: bool,
}

impl std::fmt::Debug for GuestLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GuestLogin")
            .field("vm", &self.vm)
            .field("password", &self.password.as_ref().map(|_| "<hidden>"))
            .field("screen", &self.screen)
            .finish()
    }
}

/// Result of `guest.login`: the desktop is open.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LoggedIn {
    pub vm_id: String,
    pub vm_name: String,
    /// The guest account whose desktop it is.
    pub user: String,
    /// `false`: it was open already, and nothing was done.
    pub opened: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen: Option<Picture>,
    /// Why there is no picture although one was asked for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen_error: Option<String>,
}

/// `guest.open` parameters.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuestOpen {
    pub vm: String,
    /// A program, or a document that Windows opens with one.
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Working directory in the guest; default the account's home.
    pub cwd: Option<String>,
    /// Environment variables for the program.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Answer with a picture of the desktop.
    #[serde(default = "yes")]
    pub screen: bool,
}

impl std::fmt::Debug for GuestOpen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GuestOpen")
            .field("vm", &self.vm)
            .field("program", &self.program)
            .field("args", &self.args.len())
            .field("env", &self.env.len())
            .field("screen", &self.screen)
            .finish()
    }
}

/// Result of `guest.open`: Windows started the program, or asks first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Opened {
    pub vm_id: String,
    pub vm_name: String,
    /// The process that it began with. Missing when Windows gave it to a
    /// program that ran already, and while it asks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// The program has not started: Windows asks something on the screen
    /// first, for example whether it may make changes to the computer.
    pub asks: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen: Option<Picture>,
    /// Why there is no picture although one was asked for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen_error: Option<String>,
}

/// A script that runs in the guest, with its output line by line.
struct Script {
    process: Box<dyn GuestProcess>,
    lines: Receiver<String>,
    errors: Option<JoinHandle<Vec<u8>>>,
    ended: Option<Option<i32>>,
}

impl Drop for Script {
    fn drop(&mut self) {
        if self.ended.is_none() {
            self.process.kill();
        }
    }
}

/// What a script did next.
enum Next {
    Line(String),
    Ended(Option<i32>),
    /// Nothing within the time.
    Nothing,
}

impl Script {
    /// The exit code, once the script has ended.
    fn poll(&mut self) -> Result<Option<Option<i32>>> {
        if self.ended.is_none() {
            self.ended = self.process.try_wait().map_err(ControllerError::Failed)?;
        }
        Ok(self.ended)
    }

    /// Waits for a line or the end, at most `within`.
    fn next(&mut self, within: Duration, going: &mut dyn FnMut() -> bool) -> Result<Next> {
        let deadline = Instant::now() + within;
        loop {
            match self.lines.try_recv() {
                Ok(line) => return Ok(Next::Line(line)),
                Err(TryRecvError::Empty) => {
                    // Its last lines may still be on their way.
                    if self.poll()?.is_some() {
                        return Ok(match self.lines.recv_timeout(Duration::from_secs(1)) {
                            Ok(line) => Next::Line(line),
                            Err(_) => Next::Ended(self.ended.flatten()),
                        });
                    }
                }
                Err(TryRecvError::Disconnected) => {
                    if let Some(code) = self.poll()? {
                        return Ok(Next::Ended(code));
                    }
                }
            }
            if !going() {
                return Err(ControllerError::Failed(GONE.into()));
            }
            if Instant::now() >= deadline {
                return Ok(Next::Nothing);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// What the script said about its failure.
    fn stderr(&mut self) -> String {
        let kept = self
            .errors
            .take()
            .and_then(|e| e.join().ok())
            .unwrap_or_default();
        String::from_utf8_lossy(&kept).trim().to_owned()
    }
}

impl Controller {
    /// `guest.login`: opens the desktop of the template's account. `going`
    /// is asked at least once a second whether the caller still waits;
    /// without it, nothing more is typed.
    pub fn guest_login(
        &self,
        client: &Caller,
        req: &GuestLogin,
        going: &mut dyn FnMut() -> bool,
    ) -> Result<LoggedIn> {
        self.guest_login_as(client, Actor::Client, req, going)
    }

    pub(crate) fn guest_login_as(
        &self,
        client: &Caller,
        actor: Actor<'_>,
        req: &GuestLogin,
        going: &mut dyn FnMut() -> bool,
    ) -> Result<LoggedIn> {
        let mut target = None;
        let mut detail = None;
        let result = self.log_in(client, actor, req, &mut target, &mut detail, going);
        self.audit_result(
            client,
            "guest.login",
            target,
            result.as_ref().map(|_| ()),
            detail,
        )?;
        result
    }

    fn log_in(
        &self,
        client: &Caller,
        actor: Actor<'_>,
        req: &GuestLogin,
        target: &mut Option<String>,
        detail: &mut Option<String>,
        going: &mut dyn FnMut() -> bool,
    ) -> Result<LoggedIn> {
        if let Some(password) = &req.password {
            check_guest_password(password).map_err(ControllerError::invalid)?;
            // The other characters that no key makes are refused above.
            if !password.is_ascii() {
                return Err(ControllerError::invalid(
                    "the password has characters that a US keyboard does not type; A-VM types it \
                     at the VM's keyboard, so set another one or log in at the console",
                ));
            }
        }
        let (vm, guest) = self.desktop_guest(&req.vm, actor, target)?;
        let name = &vm.config.name;
        ensure_display(&vm)?;
        // First of all: `guest.set_password` holds it, too, and makes the
        // VM the user's.
        let claim = self.claim_input(&vm.id, name, actor, INPUT_WAIT, going)?;
        // Nobody else ever uses the VM that a test run made for itself.
        let of_run = matches!(actor, Actor::Run(run) if vm.run_id.as_deref() == Some(run));
        let chosen = match req.password {
            Some(_) => None,
            None if of_run || self.store().vm_made_by_agent(&vm.id)? => Some(random_password()?),
            None => None,
        };
        let password = match (&req.password, &chosen) {
            (Some(theirs), _) => LoginPassword::Check(theirs),
            (None, Some(ours)) => LoginPassword::Set(ours),
            (None, None) => LoginPassword::Look,
        };
        let mut script = self.start_script(&guest, &windows_login_op(password, WATCH_SECS))?;
        let user = &guest.user;
        *detail = Some(format!("account {user:?}"));
        let opened = loop {
            match script.next(ANSWERS_WITHIN, going)? {
                Next::Line(line) => match login_line(&line) {
                    Some(LoginLine::WasOpen) => break false,
                    Some(LoginLine::Ready) => {
                        let typed = req.password.as_ref().or(chosen.as_ref());
                        let typed = typed.map(String::as_str).unwrap_or_default();
                        let login = Login {
                            controller: self,
                            client,
                            vm: &vm,
                            user,
                            claim: &claim,
                            script: &mut script,
                            going,
                            until: Instant::now() + OPENS_WITHIN,
                        };
                        login.type_password(typed)?;
                        break true;
                    }
                    None => {}
                },
                Next::Ended(Some(LOGIN_CLOSED)) => {
                    let what_to_do = match (actor, client.kind) {
                        (Actor::Run(_), _) => "log in at the console before the test starts",
                        (_, ClientKind::Mcp) => "ask the user for it, or to log in at the console",
                        _ => "give it, or log in at the console",
                    };
                    return Err(ControllerError::InvalidState(format!(
                        "the desktop of VM {name:?} is locked, and opening it needs the password \
                         of the account {user:?}; {what_to_do}. A-VM chooses one itself only in a \
                         VM that an agent made and nobody has set a password in"
                    )));
                }
                Next::Ended(Some(LOGIN_WRONG_PASSWORD)) => {
                    return Err(ControllerError::InvalidState(format!(
                        "wrong password for the account {user:?} of VM {name:?}; nothing was typed"
                    )));
                }
                Next::Ended(code) => return Err(login_failed(name, user, code, &mut script)),
                Next::Nothing => {
                    return Err(ControllerError::Failed(format!(
                        "the guest of VM {name:?} did not answer within {} s",
                        ANSWERS_WITHIN.as_secs()
                    )));
                }
            }
        };
        *detail = Some(match (opened, &chosen) {
            (false, _) => format!("account {user:?}; its desktop was open already"),
            (true, None) => format!("account {user:?}"),
            (true, Some(_)) => format!("account {user:?}, with a password that A-VM chose"),
        });
        let (screen, screen_error) = self.picture_after(&vm, req.screen, going);
        Ok(LoggedIn {
            vm_id: vm.id,
            vm_name: vm.config.name,
            user: guest.user,
            opened,
            screen,
            screen_error,
        })
    }

    /// `guest.open`: starts a program on the open desktop and leaves it
    /// running. `going` as for [`Controller::guest_login`].
    pub fn guest_open(
        &self,
        client: &Caller,
        req: &GuestOpen,
        going: &mut dyn FnMut() -> bool,
    ) -> Result<Opened> {
        self.guest_open_as(client, Actor::Client, req, going)
    }

    pub(crate) fn guest_open_as(
        &self,
        client: &Caller,
        actor: Actor<'_>,
        req: &GuestOpen,
        going: &mut dyn FnMut() -> bool,
    ) -> Result<Opened> {
        let mut target = None;
        let result = self.open_program(client, actor, req, &mut target, going);
        let detail = format!(
            "program {}, {} arguments",
            audited_program(&req.program),
            req.args.len()
        );
        self.audit_result(
            client,
            "guest.open",
            target,
            result.as_ref().map(|_| ()),
            Some(detail),
        )?;
        result
    }

    fn open_program(
        &self,
        client: &Caller,
        actor: Actor<'_>,
        req: &GuestOpen,
        target: &mut Option<String>,
        going: &mut dyn FnMut() -> bool,
    ) -> Result<Opened> {
        check_open(req)?;
        let (vm, guest) = self.desktop_guest(&req.vm, actor, target)?;
        let name = &vm.config.name;
        let env: Vec<(String, String)> = req
            .env
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let op = windows_open_op(&req.program, &req.args, req.cwd.as_deref(), &env);
        let mut script = self.start_script(&guest, &op)?;
        let mut outcome = None;
        let code = loop {
            match script.next(ANSWERS_WITHIN, going)? {
                Next::Line(line) => outcome = outcome.or(started_line(&line)),
                Next::Ended(code) => break code,
                Next::Nothing => {
                    return Err(ControllerError::Failed(format!(
                        "the guest of VM {name:?} did not answer within {} s",
                        ANSWERS_WITHIN.as_secs()
                    )));
                }
            }
        };
        let started = match (code, outcome) {
            (Some(0), Some(started)) => started,
            (Some(OPEN_NO_DESKTOP), _) => {
                let how = match actor {
                    Actor::Run(_) => "a step `login: desktop`",
                    Actor::Client => "`avm vm login` or the tool guest_login",
                };
                return Err(ControllerError::InvalidState(format!(
                    "no desktop is open in VM {name:?}: log in first, with {how}"
                )));
            }
            (code, _) => {
                let what = if code == Some(OPEN_REFUSED) {
                    "Windows did not start"
                } else {
                    "A-VM could not start"
                };
                return Err(ControllerError::Failed(format!(
                    "{what} {:?} on the desktop of VM {name:?}{}",
                    req.program,
                    script_failure(&guest.user, code, &mut script)
                )));
            }
        };
        self.live.note_screen_use(&vm.id, client);
        let (screen, screen_error) = self.picture_after(&vm, req.screen, going);
        Ok(Opened {
            vm_id: vm.id,
            vm_name: vm.config.name,
            pid: started.pid,
            asks: started.asks,
            screen,
            screen_error,
        })
    }

    /// A running VM with a desktop that A-VM can open.
    fn desktop_guest(
        &self,
        reference: &str,
        actor: Actor<'_>,
        target: &mut Option<String>,
    ) -> Result<(VmRecord, GuestTarget)> {
        let vm = Self::find_vm(&self.store(), reference)?;
        *target = vm_target(&vm.id);
        let (_, _, guest, _) = self.guest_target(&vm.id, Some(actor))?;
        if guest.profile != GuestProfile::Windows {
            return Err(ControllerError::InvalidState(format!(
                "VM {:?} runs Linux: A-VM can open desktops and start programs on them only in \
                 Windows guests so far; use its screen, mouse and keyboard instead",
                vm.config.name
            )));
        }
        Ok((vm, guest))
    }

    fn start_script(&self, guest: &GuestTarget, op: &WindowsOp) -> Result<Script> {
        let mut process = self
            .channel
            .spawn(guest, &op.command)
            .map_err(ControllerError::Failed)?;
        let (stdout, mut stderr) = process.take_output();
        let (tx, lines) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut out = BufReader::new(stdout);
            let mut line = Vec::new();
            while out.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
                let text = String::from_utf8_lossy(&line).trim_end().to_owned();
                if tx.send(text).is_err() {
                    break;
                }
                line.clear();
            }
        });
        let errors = std::thread::spawn(move || {
            let mut kept = Vec::new();
            let _ = (&mut stderr).take(MAX_STDERR).read_to_end(&mut kept);
            let _ = std::io::copy(&mut stderr, &mut std::io::sink());
            kept
        });
        // Dropping the writer closes the guest's stdin.
        let sent = match process.take_input() {
            Some(mut w) => w.write_all(&op.header).and_then(|()| w.flush()),
            None => Err(std::io::Error::other("the SSH session has no input")),
        };
        let script = Script {
            process,
            lines,
            errors: Some(errors),
            ended: None,
        };
        sent.map_err(|e| {
            ControllerError::Failed(format!("cannot send the script to the guest: {e}"))
        })?;
        Ok(script)
    }
}

/// A password that is being typed.
struct Login<'a> {
    controller: &'a Controller,
    client: &'a Caller,
    vm: &'a VmRecord,
    user: &'a str,
    claim: &'a InputClaim,
    script: &'a mut Script,
    going: &'a mut dyn FnMut() -> bool,
    until: Instant,
}

impl Login<'_> {
    /// Types the password until the script says that the desktop is open.
    ///
    /// Ctrl wakes the lock screen, and types nothing where the field is
    /// there already. After a wrong password (somebody else's) there is a
    /// message instead of the field, which only Enter closes; and Enter on
    /// the empty field would bring up the same message. So a character tells
    /// them apart: it shows only in the field. The password is typed nowhere
    /// else.
    fn type_password(mut self, password: &str) -> Result<()> {
        let key = |k: &str| ScreenAction::Keys(vec![k.to_owned()]);
        self.settle(FIRST_STILL);
        let mut tries = 0;
        while tries < TRIES {
            if self.press(&key("ctrl"))? {
                return Ok(());
            }
            let before = self.settle(FIELD_STILL);
            if !before.is_still() {
                // Windows still greets, for example: that is no field.
                continue;
            }
            if self.press(&key("a"))? {
                return Ok(());
            }
            tries += 1;
            if !self.shows_something_new(&before) {
                if self.press(&key("ret"))? {
                    return Ok(());
                }
                continue;
            }
            // It may be the desktop that shows, if somebody opened it just
            // now. Whatever is in front there would get the password.
            if self.opens_within(SCRIPT_SEES)? {
                return Ok(());
            }
            for action in [
                key("ctrl-a"),
                key("backspace"),
                ScreenAction::Type(TypedText::new(password)),
                key("ret"),
            ] {
                if self.press(&action)? {
                    return Ok(());
                }
            }
            if self.opens_within(OPENS_AFTER)? {
                return Ok(());
            }
        }
        Err(not_opened(&self.vm.config.name))
    }

    /// Whether the script has ended because the desktop is open.
    fn is_open(&mut self) -> Result<bool> {
        match self.script.poll()? {
            None => Ok(false),
            code => self.ended(code.flatten()),
        }
    }

    fn ended(&mut self, code: Option<i32>) -> Result<bool> {
        match code {
            Some(0) => Ok(true),
            code => Err(login_failed(
                &self.vm.config.name,
                self.user,
                code,
                self.script,
            )),
        }
    }

    /// `most`, or what is left of the time.
    fn left(&self, most: Duration) -> Duration {
        most.min(self.until.saturating_duration_since(Instant::now()))
    }

    fn opens_within(&mut self, most: Duration) -> Result<bool> {
        let until = Instant::now() + self.left(most);
        loop {
            let left = until.saturating_duration_since(Instant::now());
            match self.script.next(left, self.going)? {
                Next::Line(_) => {}
                Next::Ended(code) => return self.ended(code),
                Next::Nothing => return Ok(false),
            }
        }
    }

    /// Presses these keys, but none on an open desktop. Returns whether it
    /// is open.
    fn press(&mut self, action: &ScreenAction) -> Result<bool> {
        if self.is_open()? {
            return Ok(true);
        }
        let name = &self.vm.config.name;
        if Instant::now() >= self.until {
            return Err(not_opened(name));
        }
        self.controller
            .live
            .note_screen_use(&self.vm.id, self.client);
        let pressed = {
            let mut going = || (self.going)() && matches!(self.script.poll(), Ok(None));
            self.controller
                .carry_out(&self.vm.id, self.claim, action, (1, 1), &mut going)
        };
        if self.is_open()? {
            return Ok(true);
        }
        pressed.map(|()| false).map_err(|why| {
            ControllerError::Failed(format!("the login into VM {name:?} ended early: {why}"))
        })
    }

    fn settle(&mut self, most: Duration) -> Stillness {
        let most = self.left(most);
        let mut going = || (self.going)() && matches!(self.script.poll(), Ok(None));
        self.controller.settle(self.vm, most, &mut going)
    }

    fn shows_something_new(&mut self, before: &Stillness) -> bool {
        let most = self.left(CHARACTER_SHOWS);
        self.controller
            .shows_something_new(self.vm, before, most, self.going)
    }
}

fn check_open(req: &GuestOpen) -> Result<()> {
    if req.program.is_empty() {
        return Err(ControllerError::invalid("program is empty"));
    }
    if let Some(name) = req.env.keys().find(|n| !is_env_name(n)) {
        return Err(ControllerError::invalid(format!(
            "{name:?} is not a valid environment variable name"
        )));
    }
    check_words(
        std::iter::once(&req.program)
            .chain(&req.args)
            .chain(req.cwd.iter())
            .chain(req.env.values()),
    )
}

fn not_opened(name: &str) -> ControllerError {
    ControllerError::Failed(format!(
        "the desktop of VM {name:?} did not open; a picture of its screen shows why"
    ))
}

fn login_failed(name: &str, user: &str, code: Option<i32>, script: &mut Script) -> ControllerError {
    match code {
        Some(LOGIN_NOT_OPENED) => return not_opened(name),
        Some(LOGIN_OTHER_ACCOUNT) => {
            return ControllerError::InvalidState(format!(
                "another account than {user:?} is logged in at the screen of VM {name:?}; sign it \
                 out first"
            ));
        }
        _ => {}
    }
    ControllerError::Failed(format!(
        "opening the desktop of VM {name:?} failed{}",
        script_failure(user, code, script)
    ))
}

/// The end of a message about a script that failed: the reason of `ssh` when
/// the session broke, else what the script said.
fn script_failure(user: &str, code: Option<i32>, script: &mut Script) -> String {
    let said = script.stderr();
    match code {
        Some(code) if (1..255).contains(&code) && said.is_empty() => {
            format!(" in the guest (exit code {code})")
        }
        Some(code) if (1..255).contains(&code) => format!(" in the guest: {said}"),
        _ => format!(": {}", ssh_failure_reason(&said, user)),
    }
}

/// A password that nobody has seen. Its letters are where a US keyboard has
/// them on a German and a French one, too, and its end satisfies the usual
/// rules for passwords.
fn random_password() -> Result<String> {
    const LETTERS: &[u8] = b"bcdefghijklnoprstuvxBCDEFGHIJKLNOPRSTUVX";
    let mut password = String::new();
    while password.len() < 22 {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes)
            .map_err(|e| ControllerError::Internal(format!("OS random source failed: {e}")))?;
        // Every letter as likely as the others.
        let fair = 256 - 256 % LETTERS.len();
        password.extend(
            bytes
                .iter()
                .map(|b| usize::from(*b))
                .filter(|b| *b < fair)
                .map(|b| char::from(LETTERS[b % LETTERS.len()]))
                .take(22 - password.len()),
        );
    }
    Ok(password + "eE2")
}
