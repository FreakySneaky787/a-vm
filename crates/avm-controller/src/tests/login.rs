// SPDX-License-Identifier: Apache-2.0

//! `guest.login` and `guest.open` (ADR-0043), and whose VM it is.

use avm_test_spec::input::{ScreenAction, TypedText};
use avm_vm::InputEvent;

use super::screen::{input_of, last_audit, png, run_on, typed};
use super::*;
use crate::inputplan::batches;

fn claude() -> Caller {
    Caller {
        agent: Some("claude-code 2.1".into()),
        ..Caller::of(ClientKind::Mcp)
    }
}

fn agents(env: &Env, vm: &str) -> bool {
    let id = env.ctl.show_vm(vm).unwrap().id;
    env.ctl.store().vm_made_by_agent(&id).unwrap()
}

#[test]
fn a_vm_belongs_to_whoever_made_it() {
    let env = Env::new("dsk1");
    env.no_disk_floor();
    env.build_template("debian", true);
    let template = |name: &str| from_template(name, "debian", None);
    env.ctl
        .create_vm_from_template(CLI, &template("mine"))
        .unwrap();
    env.ctl
        .create_vm_from_template(&claude(), &template("its"))
        .unwrap();
    env.ctl
        .create_vm(&claude(), &create("empty", Some(GIB)))
        .unwrap();
    assert!(!agents(&env, "mine"));
    assert!(agents(&env, "its"));
    assert!(agents(&env, "empty"));

    // A clone belongs to whoever made the clone.
    let clone = |client: &Caller, vm: &str, name: &str| {
        let req = CloneVm {
            vm: vm.into(),
            name: name.into(),
        };
        env.ctl.clone_vm(client, &req, &mut |_| true).unwrap();
    };
    clone(CLI, "its", "my-copy");
    clone(&claude(), "mine", "its-copy");
    assert!(!agents(&env, "my-copy"));
    assert!(agents(&env, "its-copy"));
}

#[test]
fn imported_vms_and_those_of_runs_have_a_maker_too() {
    let env = Env::new("dsk3");
    let template = env.build_template("debian", true);
    let project = env.user_dir().join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let image = write_image(
        &project,
        "disk.qcow2",
        r#"{"format": "qcow2", "virtual-size": 3221225472}"#,
    );
    let agent = agent_in(&env, &project);
    env.ctl
        .import_vm(&agent, &import("its", &image, None))
        .unwrap();
    env.ctl
        .import_vm(CLI, &import("mine", &image, None))
        .unwrap();
    assert!(agents(&env, "its"));
    assert!(!agents(&env, "mine"));

    for (client, theirs) in [(CLI, false), (&agent, true)] {
        let run = record_run(&env, &template);
        let vm = env.ctl.create_run_vm(client, &run, 0, None).unwrap();
        assert_eq!(agents(&env, &vm.config.name), theirs);
    }
}

#[test]
fn a_password_makes_the_vm_the_users() {
    for client in [CLI, &claude()] {
        let env = Env::new("dsk2");
        env.build_template("debian", true);
        env.ctl
            .create_vm_from_template(&claude(), &from_template("g", "debian", None))
            .unwrap();
        env.ctl.start_vm(&claude(), "g").unwrap();
        // A password that could not be set changes nothing.
        *env.channel.exec.lock().unwrap() = FakeExec {
            code: Some(1),
            ..FakeExec::default()
        };
        env.ctl
            .set_guest_password(client, &password_req("g", "abc"))
            .unwrap_err();
        assert!(agents(&env, "g"));
        *env.channel.exec.lock().unwrap() = FakeExec {
            code: Some(0),
            ..FakeExec::default()
        };
        env.ctl
            .set_guest_password(client, &password_req("g", "abc"))
            .unwrap();
        assert!(!agents(&env, "g"));
    }
}

// ---- guest.login ----------------------------------------------------------

/// Windows 11's login screen, as far as the keyboard goes (tried out on
/// 2026-12-24).
pub(super) struct LoginScreen {
    at: At,
    ctrl: bool,
    all_selected: bool,
    /// Somebody else opens the desktop just when a character is typed.
    overtaken: bool,
    /// The keys that type the right password.
    password: Box<dyn Fn() -> Vec<String> + Send>,
}

#[derive(PartialEq)]
enum At {
    /// The clock; any key brings up the field.
    Clock,
    /// The password field, with the keys typed into it.
    Field(Vec<String>),
    /// "The password is incorrect"; only its button leads back.
    Message,
    /// No key changes anything.
    Stuck,
    Desktop,
}

impl LoginScreen {
    /// Its password is the one in the first script that the guest got.
    fn new(env: &Env, at: At) -> LoginScreen {
        let channel = Arc::clone(&env.channel);
        LoginScreen {
            at,
            ctrl: false,
            all_selected: false,
            overtaken: false,
            password: Box::new(move || {
                let input = channel.input.0.lock().unwrap().clone();
                let password = &values_in(&input).0["password"];
                keys_of(&[ScreenAction::Type(TypedText::new(password))])
            }),
        }
    }

    pub(super) fn of(env: &Env, locked: bool) -> LoginScreen {
        LoginScreen::new(env, if locked { At::Clock } else { At::Desktop })
    }

    pub(super) fn is_open(&self) -> bool {
        self.at == At::Desktop
    }

    pub(super) fn input(&mut self, events: &[InputEvent]) {
        for event in events {
            if let InputEvent::Key { qcode, down } = event {
                if qcode == "ctrl" {
                    self.ctrl = *down;
                }
                if *down {
                    self.press(qcode);
                }
            }
        }
    }

    fn press(&mut self, qcode: &str) {
        match &mut self.at {
            At::Clock => self.at = At::Field(Vec::new()),
            At::Field(_) if self.overtaken && qcode == "a" => self.at = At::Desktop,
            At::Field(typed) => match qcode {
                "ctrl" => {}
                "a" if self.ctrl => self.all_selected = true,
                "ret" if *typed == (self.password)() => self.at = At::Desktop,
                "ret" => self.at = At::Message,
                key => {
                    if std::mem::take(&mut self.all_selected) {
                        typed.clear();
                    }
                    if key != "backspace" {
                        typed.push(key.to_owned());
                    }
                }
            },
            At::Message if qcode == "ret" => self.at = At::Field(Vec::new()),
            At::Message | At::Stuck | At::Desktop => {}
        }
    }

    pub(super) fn picture(&self) -> Vec<u8> {
        let shows = match &self.at {
            At::Clock => "the clock".to_owned(),
            At::Field(typed) => format!("a field with {} dots", typed.len()),
            At::Message => "The password is incorrect. Try again.".into(),
            At::Stuck => "Getting Windows ready".into(),
            At::Desktop => "the desktop".into(),
        };
        png(1280, 800, &shows)
    }
}

/// The running Windows VM `g` with this on its screen. Its login script is
/// ready at once and ends when the desktop is open.
fn locked_env(tag: &str, at: At) -> Env {
    let env = running_windows_guest(tag);
    let screen = LoginScreen::new(&env, at);
    let machine = env.backend.last_machine();
    machine.lock().unwrap().screen = screen.picture();
    machine.lock().unwrap().login = Some(screen);
    // The script looks a few times a second.
    let open_since = Mutex::new(None);
    *env.channel.exec.lock().unwrap() = FakeExec {
        stdout: format!("{READY}\r\n").into_bytes(),
        ends: Some(Arc::new(move || {
            if machine.lock().unwrap().login.as_ref()?.at != At::Desktop {
                return None;
            }
            let since = *open_since.lock().unwrap().get_or_insert_with(Instant::now);
            (since.elapsed() >= Duration::from_millis(400)).then_some(0)
        })),
        ..FakeExec::default()
    };
    env
}

/// The running Windows VM `g`, whose login script prints `line` and ends
/// with `code`.
fn ended_env(tag: &str, line: &str, code: i32) -> Env {
    let env = running_windows_guest(tag);
    env.backend.last_machine().lock().unwrap().screen = png(1280, 800, "a screen");
    *env.channel.exec.lock().unwrap() = FakeExec {
        stdout: format!("{line}\r\n").into_bytes(),
        code: Some(code),
        ..FakeExec::default()
    };
    env
}

const READY: &str = "avm-login: ready";

fn login(password: Option<&str>) -> GuestLogin {
    GuestLogin {
        vm: "g".into(),
        password: password.map(str::to_owned),
        screen: false,
    }
}

fn give_to_agent(env: &Env) {
    let id = env.ctl.show_vm("g").unwrap().id;
    env.ctl.store().set_vm_made_by_agent(&id, true).unwrap();
}

/// The keys that go down for these actions.
pub(super) fn keys_of(actions: &[ScreenAction]) -> Vec<String> {
    actions
        .iter()
        .flat_map(|a| batches(a, (1, 1)))
        .flatten()
        .filter_map(|e| match e {
            InputEvent::Key { qcode, down: true } => Some(qcode),
            _ => None,
        })
        .collect()
}

fn keys(k: &str) -> ScreenAction {
    ScreenAction::Keys(vec![k.into()])
}

/// The keys of a login: one that wakes the screen, one that shows whether
/// the field is there, and the password in the emptied field.
fn typing(password: &str) -> Vec<String> {
    keys_of(&[
        keys("ctrl"),
        keys("a"),
        keys("ctrl-a"),
        keys("backspace"),
        ScreenAction::Type(TypedText::new(password)),
        keys("ret"),
    ])
}

/// The value `name` that the guest got with its script.
fn value_of(env: &Env, name: &str) -> String {
    windows_values(env).0.remove(name).unwrap()
}

#[test]
fn the_password_of_the_user_opens_the_desktop() {
    let env = locked_env("dsko", At::Clock);
    let req = GuestLogin {
        screen: true,
        ..login(Some("Pa ss!"))
    };
    let done = env.ctl.guest_login(&claude(), &req, &mut || true).unwrap();
    assert!(done.opened);
    assert_eq!(done.user, DEFAULT_GUEST_USER);
    assert_eq!(done.screen.unwrap().width, 1280);
    assert_eq!(typed(&env), typing("Pa ss!"));
    assert_eq!(value_of(&env, "mode"), "check");
    assert_eq!(value_of(&env, "password"), "Pa ss!");
    let (action, ok, detail) = last_audit(&env);
    assert_eq!((action.as_str(), ok), ("guest.login", true));
    assert!(detail.contains(DEFAULT_GUEST_USER), "{detail}");
    assert!(!detail.contains("ss!"), "{detail}");
    assert!(!format!("{req:?}").contains("ss!"));
    // The window names the agent, as after any input.
    assert!(env.ctl.show_vm("g").unwrap().screen_used.is_some());
}

#[test]
fn an_agent_s_own_vm_gets_a_password_that_nobody_knows() {
    let mut passwords = Vec::new();
    for tag in ["dsk4", "dsk5"] {
        let env = locked_env(tag, At::Clock);
        give_to_agent(&env);
        env.ctl
            .guest_login(&claude(), &login(None), &mut || true)
            .unwrap();
        assert_eq!(value_of(&env, "mode"), "set");
        let password = value_of(&env, "password");
        assert!(password.len() >= 20, "{password}");
        // These keys lie elsewhere on a German or French keyboard.
        assert!(password.chars().all(|c| c.is_ascii_alphanumeric()));
        assert!(
            !password
                .to_lowercase()
                .contains(['a', 'q', 'w', 'y', 'z', 'm'])
        );
        // The usual rules for passwords.
        assert!(password.contains(|c: char| c.is_ascii_digit()));
        assert!(password.contains(|c: char| c.is_ascii_uppercase()));
        assert!(password.contains(|c: char| c.is_ascii_lowercase()));
        assert_eq!(typed(&env), typing(&password));
        assert!(!last_audit(&env).2.contains(&password));
        assert!(agents(&env, "g"), "it stays the agent's");
        passwords.push(password);
    }
    assert_ne!(passwords[0], passwords[1]);
}

#[test]
fn a_vm_of_the_user_needs_the_users_password() {
    let env = ended_env("dsku", "", avm_guest::LOGIN_CLOSED);
    let e = env
        .ctl
        .guest_login(&claude(), &login(None), &mut || true)
        .unwrap_err();
    assert!(e.to_string().contains("ask the user"), "{e}");
    assert_eq!(value_of(&env, "mode"), "look");
    assert!(typed(&env).is_empty());
    assert!(!last_audit(&env).1);
}

#[test]
fn an_open_desktop_is_left_alone() {
    // The user opened it at the console: no password is needed.
    let env = ended_env("dski", "avm-login: open", 0);
    let done = env
        .ctl
        .guest_login(&claude(), &login(None), &mut || true)
        .unwrap();
    assert!(!done.opened);
    assert!(input_of(&env).is_empty());
    assert!(last_audit(&env).2.contains("open already"));
}

#[test]
fn nothing_is_typed_on_the_desktop_of_another_account() {
    // Its program would get the password.
    let env = ended_env("dskz", "", avm_guest::LOGIN_OTHER_ACCOUNT);
    let e = env
        .ctl
        .guest_login(CLI, &login(Some("s3cret")), &mut || true)
        .unwrap_err();
    assert!(e.to_string().contains("another account"), "{e}");
    assert!(input_of(&env).is_empty());
}

#[test]
fn a_password_is_not_typed_into_a_desktop_that_just_opened() {
    // The user logged in at the console while A-VM looked for the field.
    // Whatever is in front there would lose its text and get the password.
    let env = locked_env("dskg", At::Clock);
    let machine = env.backend.last_machine();
    machine.lock().unwrap().login.as_mut().unwrap().overtaken = true;
    let done = env
        .ctl
        .guest_login(CLI, &login(Some("pw")), &mut || true)
        .unwrap();
    assert!(done.opened);
    assert_eq!(typed(&env), ["ctrl", "a"]);
}

#[test]
fn another_account_that_logs_in_meanwhile_gets_nothing() {
    let env = ended_env("dskh", READY, avm_guest::LOGIN_OTHER_ACCOUNT);
    let e = env
        .ctl
        .guest_login(CLI, &login(Some("pw")), &mut || true)
        .unwrap_err();
    assert!(e.to_string().contains("another account"), "{e}");
    assert!(input_of(&env).is_empty());
}

#[test]
fn a_guest_that_does_not_react_gets_few_tries() {
    // Each may be a wrong password; Windows locks an account after ten.
    let env = locked_env("dskq", At::Stuck);
    let started = Instant::now();
    let e = env
        .ctl
        .guest_login(CLI, &login(Some("pw")), &mut || true)
        .unwrap_err();
    assert!(e.to_string().contains("did not open"), "{e}");
    let tries = typed(&env).iter().filter(|k| *k == "ret").count();
    assert!((2..=5).contains(&tries), "{tries}");
    assert!(started.elapsed() < Duration::from_secs(62));
}

#[test]
fn a_password_that_the_user_sets_meanwhile_stays() {
    let env = locked_env("dskr", At::Clock);
    give_to_agent(&env);
    let id = env.ctl.show_vm("g").unwrap().id;
    let claim = env
        .ctl
        .claim_input(&id, "g", Actor::Client, Duration::ZERO, &mut || true)
        .unwrap();
    // While something else uses the keyboard, both have to wait.
    std::thread::scope(|s| {
        let agent = s.spawn(|| {
            env.ctl
                .guest_login(&claude(), &login(None), &mut || true)
                .unwrap()
        });
        std::thread::sleep(Duration::from_millis(300));
        assert!(env.channel.spawned.lock().unwrap().is_empty());
        env.ctl.store().set_vm_made_by_agent(&id, false).unwrap();
        env.backend
            .last_machine()
            .lock()
            .unwrap()
            .login
            .as_mut()
            .unwrap()
            .at = At::Desktop;
        drop(claim);
        agent.join().unwrap();
    });
    assert_eq!(value_of(&env, "mode"), "look", "it is the user's now");
}

#[test]
fn a_password_waits_for_the_login_that_is_under_way() {
    let env = locked_env("dsks", At::Clock);
    give_to_agent(&env);
    let id = env.ctl.show_vm("g").unwrap().id;
    let claim = env
        .ctl
        .claim_input(&id, "g", Actor::Client, Duration::ZERO, &mut || true)
        .unwrap();
    std::thread::scope(|s| {
        let user = s.spawn(|| env.ctl.set_guest_password(CLI, &password_req("g", "abc")));
        std::thread::sleep(Duration::from_millis(300));
        assert!(env.channel.spawned.lock().unwrap().is_empty());
        assert!(agents(&env, "g"));
        *env.channel.exec.lock().unwrap() = FakeExec {
            code: Some(0),
            ..FakeExec::default()
        };
        drop(claim);
        user.join().unwrap().unwrap();
    });
    assert!(!agents(&env, "g"));
}

#[test]
fn a_wrong_password_is_not_typed() {
    let env = ended_env("dskw", "", avm_guest::LOGIN_WRONG_PASSWORD);
    let e = env
        .ctl
        .guest_login(CLI, &login(Some("nope")), &mut || true)
        .unwrap_err();
    assert!(e.to_string().contains("wrong password"), "{e}");
    assert!(!e.to_string().contains("nope"), "{e}");
    assert!(input_of(&env).is_empty());
}

#[test]
fn a_message_in_the_way_is_closed_first() {
    // Somebody typed a wrong password before.
    let env = locked_env("dsk6", At::Message);
    let started = Instant::now();
    env.ctl
        .guest_login(CLI, &login(Some("pw")), &mut || true)
        .unwrap();
    // The password is typed only where a character shows up.
    let mut all = keys_of(&[keys("ctrl"), keys("a"), keys("ret")]);
    all.extend(typing("pw"));
    assert_eq!(typed(&env), all);
    assert!(started.elapsed() < Duration::from_secs(12));
}

#[test]
fn what_somebody_left_in_the_field_is_replaced() {
    let env = locked_env("dskf", At::Field(vec!["x".into(), "y".into()]));
    env.ctl
        .guest_login(CLI, &login(Some("Pw1")), &mut || true)
        .unwrap();
    assert_eq!(typed(&env), typing("Pw1"));
}

#[test]
fn a_desktop_that_opens_by_itself_gets_no_password() {
    // The first start of a VM from an older template logs in by itself.
    let env = locked_env("dsk7", At::Desktop);
    env.channel.exec.lock().unwrap().delay = Duration::from_millis(500);
    let done = env
        .ctl
        .guest_login(CLI, &login(Some("pw")), &mut || true)
        .unwrap();
    assert!(done.opened);
    assert!(input_of(&env).is_empty(), "{:?}", typed(&env));
}

#[test]
fn a_login_that_nobody_waits_for_types_no_further() {
    let env = locked_env("dsk8", At::Clock);
    let machine = env.backend.last_machine();
    let mut going = || machine.lock().unwrap().input.is_empty();
    let started = Instant::now();
    env.ctl
        .guest_login(CLI, &login(Some("pw")), &mut going)
        .unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(typed(&env), ["ctrl"]);
}

#[test]
fn what_cannot_be_opened_is_refused_before_anything_is_done() {
    // No script, no key.
    let untouched = |env: &Env| {
        assert!(env.channel.spawned.lock().unwrap().is_empty());
        assert!(input_of(env).is_empty());
    };
    let env = locked_env("dskx", At::Clock);
    for (password, part) in [
        ("Pässword", "US keyboard"),
        ("", "empty"),
        ("a\tb", "control"),
    ] {
        let e = env
            .ctl
            .guest_login(CLI, &login(Some(password)), &mut || true)
            .unwrap_err();
        assert!(matches!(e, ControllerError::Invalid { .. }), "{e}");
        assert!(e.to_string().contains(part), "{e}");
    }
    untouched(&env);

    let linux = running_guest("dskl");
    let e = linux
        .ctl
        .guest_login(CLI, &login(Some("pw")), &mut || true)
        .unwrap_err();
    assert!(e.to_string().contains("Linux"), "{e}");
    assert!(linux.channel.spawned.lock().unwrap().is_empty());
}

#[test]
fn a_guest_that_never_opens_ends_with_a_reason() {
    let env = ended_env("dsk9", READY, avm_guest::LOGIN_NOT_OPENED);
    let e = env
        .ctl
        .guest_login(CLI, &login(Some("pw")), &mut || true)
        .unwrap_err();
    assert!(e.to_string().contains("did not open"), "{e}");
    assert!(e.to_string().contains("picture"), "{e}");
    // What the script itself could not do is told with its own words.
    *env.channel.exec.lock().unwrap() = FakeExec {
        stderr: b"avm-login: The user name could not be found.\r\n".to_vec(),
        code: Some(1),
        ..FakeExec::default()
    };
    let e = env
        .ctl
        .guest_login(CLI, &login(Some("pw")), &mut || true)
        .unwrap_err();
    assert!(e.to_string().contains("could not be found"), "{e}");
}

// ---- guest.open -----------------------------------------------------------

/// The running Windows VM `g`, whose open script prints `line` and ends
/// with `code`.
fn open_env(tag: &str, line: &str, stderr: &str, code: i32) -> Env {
    let env = running_windows_guest(tag);
    env.backend.last_machine().lock().unwrap().screen = png(1280, 800, "a window");
    *env.channel.exec.lock().unwrap() = FakeExec {
        stdout: format!("{line}\r\n").into_bytes(),
        stderr: stderr.as_bytes().to_vec(),
        code: Some(code),
        ..FakeExec::default()
    };
    env
}

fn open(program: &str) -> GuestOpen {
    GuestOpen {
        vm: "g".into(),
        program: program.into(),
        args: vec!["a b.txt".into()],
        cwd: Some("work".into()),
        env: [("TOKEN".to_owned(), "s3cret".to_owned())].into(),
        screen: true,
    }
}

#[test]
fn a_program_opens_on_the_desktop() {
    let env = open_env("dop", "avm-open: started 4711", "", 0);
    let done = env
        .ctl
        .guest_open(&claude(), &open("notepad.exe"), &mut || true)
        .unwrap();
    assert_eq!((done.pid, done.asks), (Some(4711), false));
    assert_eq!(done.screen.unwrap().height, 800);
    let values = values_of(&value_of(&env, "values"));
    assert_eq!(values["prog"], "notepad.exe");
    assert_eq!(values["cmdArgs"], "\"a b.txt\"");
    assert_eq!(values["cwd"], "work");
    assert_eq!(values["env.TOKEN"], "s3cret");
    // The program and how many arguments, nothing else.
    let (action, ok, detail) = last_audit(&env);
    assert_eq!((action.as_str(), ok), ("guest.open", true));
    assert!(
        detail.contains("notepad.exe") && detail.contains('1'),
        "{detail}"
    );
    assert!(
        !detail.contains("a b.txt") && !detail.contains("s3cret"),
        "{detail}"
    );
    assert!(!format!("{:?}", open("x")).contains("s3cret"));
    assert!(env.ctl.show_vm("g").unwrap().screen_used.is_some());
}

#[test]
fn a_program_that_windows_asks_about_has_not_started() {
    let env = open_env("dos", "avm-open: asks", "", 0);
    let req = GuestOpen {
        screen: false,
        ..open("regedit.exe")
    };
    let done = env.ctl.guest_open(CLI, &req, &mut || true).unwrap();
    assert_eq!((done.pid, done.asks), (None, true));
    assert_eq!((done.screen, done.screen_error), (None, None));
}

#[test]
fn a_program_that_cannot_open_says_why() {
    let env = open_env("dox", "", "", avm_guest::OPEN_NO_DESKTOP);
    let e = env
        .ctl
        .guest_open(CLI, &open("a.exe"), &mut || true)
        .unwrap_err();
    assert!(e.to_string().contains("no desktop is open"), "{e}");
    assert!(e.to_string().contains("guest_login"), "{e}");
    *env.channel.exec.lock().unwrap() = FakeExec {
        stderr: b"The system cannot find the file specified\r\n".to_vec(),
        code: Some(avm_guest::OPEN_REFUSED),
        ..FakeExec::default()
    };
    let e = env
        .ctl
        .guest_open(CLI, &open("a.exe"), &mut || true)
        .unwrap_err();
    let text = e.to_string();
    assert!(
        text.contains("\"a.exe\"") && text.contains("cannot find the file"),
        "{e}"
    );
    // A problem report leaves out what the guest said.
    let report = avm_domain::report::without_guest_output(&text);
    assert!(!report.contains("cannot find"), "{report}");
}

#[test]
fn a_program_that_makes_no_sense_reaches_no_guest() {
    let env = open_env("dow", "avm-open: started 1", "", 0);
    let bad_env = GuestOpen {
        env: [("A B".to_owned(), "x".to_owned())].into(),
        ..open("a.exe")
    };
    let nul = GuestOpen {
        args: vec!["a\0b".into()],
        ..open("a.exe")
    };
    for req in [open(""), bad_env, nul] {
        let e = env.ctl.guest_open(CLI, &req, &mut || true).unwrap_err();
        assert!(matches!(e, ControllerError::Invalid { .. }), "{e}");
    }
    assert!(env.channel.spawned.lock().unwrap().is_empty());
    let linux = running_guest("dol");
    let e = linux
        .ctl
        .guest_open(CLI, &open("xterm"), &mut || true)
        .unwrap_err();
    assert!(e.to_string().contains("Linux"), "{e}");
}

#[test]
fn nobody_opens_a_desktop_in_the_vm_of_a_run() {
    let env = locked_env("dor", At::Clock);
    let vm = env.ctl.show_vm("g").unwrap();
    let run = run_on(&env, &vm.id, "g");
    for e in [
        env.ctl
            .guest_login(CLI, &login(Some("pw")), &mut || true)
            .unwrap_err(),
        env.ctl
            .guest_open(CLI, &open("a.exe"), &mut || true)
            .unwrap_err(),
    ] {
        assert!(e.to_string().contains(&run[..8]), "{e}");
    }
    assert!(input_of(&env).is_empty());
}
