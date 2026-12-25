// SPDX-License-Identifier: Apache-2.0

//! Suites that log in to a desktop, open programs and use the mouse and the
//! keyboard (ADR-0043).

use avm_domain::{Display, StepResult};
use avm_test_spec::input::{ScreenAction, TypedText};
use serde_json::json;

use super::login::{LoginScreen, keys_of};
use super::screen::{input_of, png, typed};
use super::*;

const SECRET: &str = "Se cret#1";

/// A guest whose login script waits for the desktop, and whose open script
/// starts everything.
fn desktop_env(tag: &str, locked: bool) -> Env {
    let env = run_env(tag, 0);
    env.windows_template("win");
    let screen = LoginScreen::of(&env, locked);
    *env.backend.run_login.lock().unwrap() = Some(screen);
    let backend = Arc::clone(&env.backend);
    *env.channel.exec.lock().unwrap() = FakeExec {
        stdout: b"avm-login: ready\r\navm-open: started 4711\r\n".to_vec(),
        ends: Some(Arc::new(move || {
            let machine = backend.last_machine();
            let machine = machine.lock().unwrap();
            machine.login.as_ref()?.is_open().then_some(0)
        })),
        ..FakeExec::default()
    };
    env
}

/// The run of these steps on one Windows target.
fn windows_run(env: &Env, steps: &str) -> RunView {
    let yaml = format!(
        "schema: 4\nname: gui\ntargets: [{{template: win, name: w}}]\n\
         env: {{PIN: {{value: '{SECRET}', secret: true}}}}\nsteps:\n{steps}"
    );
    run_suite(env, &yaml, false).0
}

fn linux_run(env: &Env, steps: &str) -> RunView {
    let yaml = format!(
        "schema: 4\nname: gui\ntargets: [{{template: debian, name: deb}}]\nsteps:\n{steps}"
    );
    run_suite(env, &yaml, false).0
}

fn stdout_of(run: &RunView, step: usize) -> String {
    let logs = std::fs::read_dir(run.dir.join("logs")).unwrap().next();
    let logs = std::fs::read_dir(logs.unwrap().unwrap().path()).unwrap();
    let of_step = |path: &PathBuf| {
        let name = path.file_name().unwrap().to_string_lossy();
        name.starts_with(&format!("{step:02}-")) && name.ends_with(".stdout")
    };
    let mut found = logs.map(|e| e.unwrap().path()).filter(of_step);
    std::fs::read_to_string(found.next().unwrap()).unwrap()
}

/// Every file of a run as text.
fn all_text(dir: &Path) -> String {
    let mut out = String::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.push_str(&all_text(&path));
        } else {
            out.push_str(&String::from_utf8_lossy(&std::fs::read(&path).unwrap()));
        }
    }
    out
}

#[test]
fn a_suite_works_on_a_desktop() {
    let env = desktop_env("ssc", true);
    let run = windows_run(
        &env,
        "  - {name: log in, login: desktop}
  - {name: start, open: [notepad.exe, 'a b.txt'], cwd: work}
  - name: write
    input:
      - click: [500, 300]
      - type: Hello
      - type: {secret: PIN}
      - keys: [ctrl-s]
  - {name: look, screenshot: saved, when_still: true}
",
    );
    assert_eq!(run.state, RunState::Passed, "{run:#?}");

    // A password that nobody gave opened the desktop.
    let scripts = values_of_each(&env);
    assert_eq!(scripts.len(), 2);
    assert_eq!(scripts[0]["mode"], "set");
    let opened = values_of(&scripts[1]["values"]);
    assert_eq!(opened["prog"], "notepad.exe");
    assert_eq!(opened["cmdArgs"], "\"a b.txt\"");
    assert_eq!(opened["cwd"], "work");
    assert_eq!(opened["env.PIN"], SECRET);
    let written = keys_of(&[
        ScreenAction::Type(TypedText::new("Hello")),
        ScreenAction::Type(TypedText::new(SECRET)),
        ScreenAction::Keys(vec!["ctrl-s".into()]),
    ]);
    assert!(typed(&env).ends_with(&written), "{:?}", typed(&env));

    // What was done, not what was typed.
    assert_eq!(
        stdout_of(&run, 0),
        "A-VM: opened the desktop of the account \"avm\"\n"
    );
    assert_eq!(stdout_of(&run, 1), "A-VM: started \"notepad.exe\"\n");
    assert_eq!(
        stdout_of(&run, 2),
        "A-VM: 1 click, 14 typed characters, 1 key press\n"
    );
    let picture = first_artifacts(&run).join("screenshot-saved.png");
    assert_eq!(
        std::fs::read(picture).unwrap(),
        png(1280, 800, "the desktop")
    );
    let password = &scripts[0]["password"];
    let dir = env.ctl.layout().run_dir(&run.id).unwrap();
    let kept = all_text(&dir) + &format!("{:?}", env.ctl.audit(200).unwrap());
    let stored = env.ctl.store().run(&run.id).unwrap().unwrap().spec_json;
    for text in [SECRET, password.as_str()] {
        assert!(!kept.contains(text), "{kept}");
        assert!(!stored.contains(text), "{stored}");
    }
    let audit = env.ctl.audit(200).unwrap();
    for action in ["guest.login", "guest.open", "vm.input"] {
        assert!(audit.iter().any(|e| e.action == action && e.ok), "{action}");
    }
    // Nothing is left of the VM.
    assert!(env.ctl.list_vms(true).unwrap().is_empty());
}

#[test]
fn a_program_that_windows_asks_about_is_named_in_the_log() {
    let env = desktop_env("sscu", false);
    env.channel.exec.lock().unwrap().stdout = b"avm-open: asks\r\n".to_vec();
    let run = windows_run(&env, "  - {open: [setup.exe]}\n");
    assert_eq!(run.state, RunState::Passed, "{run:#?}");
    let said = stdout_of(&run, 0);
    assert!(
        said.contains("\"setup.exe\"") && said.contains("asks"),
        "{said}"
    );
}

/// The displays of the VMs that the last run made, by the ends of their
/// names.
fn displays(env: &Env) -> Vec<Display> {
    env.backend
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.config.name.starts_with("run-"))
        .map(|r| r.config.display)
        .collect()
}

#[test]
fn a_vm_gets_a_screen_when_a_step_needs_one() {
    let env = run_env("sscd", 0);
    *env.backend.run_screen.lock().unwrap() = png(800, 600, "a console");
    let run = linux_run(&env, "  - {input: [{keys: [ret]}]}\n");
    assert_eq!(run.state, RunState::Passed, "{run:#?}");
    assert_eq!(typed(&env), ["ret"]);
    linux_run(&env, "  - {run: [x]}\n");
    let yaml = "schema: 4
name: pair
targets: [{template: debian, name: deb}]
helpers: [{name: server, template: debian}]
steps:
  - {run: [x]}
  - {on: server, input: [{wait: 1}]}
  - {when: windows, screenshot: a}
";
    let (run, _) = run_suite(&env, yaml, false);
    assert_eq!(run.state, RunState::Passed, "{run:#?}");
    use Display::{None as No, Vga};
    assert_eq!(displays(&env), [Vga, No, No, Vga]);
}

/// The one step failed; its reason, and that its picture was kept.
fn failed(run: &RunView, step: &str) -> String {
    assert_eq!(run.state, RunState::Failed, "{run:#?}");
    let s = &run.targets[0].steps[0];
    assert_eq!(s.result, StepResult::Fail);
    let picture = format!("screenshot-failure-{step}.png");
    assert!(first_artifacts(run).join(&picture).is_file());
    assert!(stdout_of(run, 0).contains(&picture));
    s.message.clone().unwrap()
}

#[test]
fn an_input_that_cannot_be_done_fails_the_step() {
    let env = run_env("sscf", 0);
    *env.backend.run_screen.lock().unwrap() = png(800, 600, "a console");
    let run = linux_run(
        &env,
        "  - {name: click, input: [{click: [900, 5]}, {type: abc}]}\n  - {run: [x]}\n",
    );
    let why = failed(&run, "click");
    assert!(
        why.contains("input[0]: [900, 5] is outside") && why.contains("800x600"),
        "{why}"
    );
    assert!(input_of(&env).is_empty());
    assert_eq!(run.targets[0].steps[1].result, StepResult::Skipped);

    // Not finished in its time.
    let started = Instant::now();
    let run = linux_run(
        &env,
        "  - {name: slow, timeout_secs: 1, input: [{wait: 40000}, {type: abc}]}\n",
    );
    let why = failed(&run, "slow");
    assert!(why.contains("not finished within 1 s"), "{why}");
    assert!(started.elapsed() < Duration::from_secs(20));
    assert!(input_of(&env).is_empty());
}

#[test]
fn a_desktop_that_does_not_open_fails_the_step() {
    let env = desktop_env("sscl", true);
    *env.channel.exec.lock().unwrap() = FakeExec {
        stdout: b"avm-login: ready\r\n".to_vec(),
        code: Some(avm_guest::LOGIN_NOT_OPENED),
        ..FakeExec::default()
    };
    let run = windows_run(&env, "  - {name: in, login: desktop}\n");
    let why = failed(&run, "in");
    assert!(why.contains("did not open"), "{why}");

    // A program without a desktop says what is missing.
    *env.channel.exec.lock().unwrap() = FakeExec {
        code: Some(avm_guest::OPEN_NO_DESKTOP),
        ..FakeExec::default()
    };
    let run = windows_run(&env, "  - {name: go, open: [notepad.exe]}\n");
    let why = failed(&run, "go");
    assert!(why.contains("`login: desktop`"), "{why}");
}

#[test]
fn a_cancelled_run_ends_in_the_middle_of_an_input() {
    let env = run_env("sscc", 0);
    *env.backend.run_screen.lock().unwrap() = png(800, 600, "a console");
    let (tx, rx) = std::sync::mpsc::channel();
    let yaml = "schema: 4\nname: gui\ntargets: [{template: debian}]\nsteps:\n  \
                - {input: [{type: a}, {wait: 50000}, {type: b}]}\n";
    let run = env
        .ctl
        .submit_run(CLI, &suite_req(yaml, false), Some(tx))
        .unwrap();
    let started = Instant::now();
    while env.backend.machines.lock().unwrap().len() < 2 || typed(&env).is_empty() {
        assert!(started.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(20));
    }
    env.ctl.cancel_run(CLI, &run.id).unwrap();
    while rx.recv_timeout(Duration::from_secs(20)).is_ok() {}
    assert!(started.elapsed() < Duration::from_secs(20));
    let run = env.ctl.show_run(&run.id).unwrap();
    assert_eq!(run.state, RunState::Cancelled, "{run:#?}");
    assert_eq!(typed(&env), ["a"]);
    assert!(env.ctl.list_vms(true).unwrap().is_empty());
}

#[test]
fn a_vm_that_ends_during_an_input_is_no_failed_test() {
    let env = run_env("ssce", 0);
    *env.backend.run_screen.lock().unwrap() = png(800, 600, "a console");
    *env.backend.click_powers_off.lock().unwrap() = true;
    let run = linux_run(
        &env,
        "  - {input: [{click: [1, 1]}, {wait: 1500}, {type: a}]}\n",
    );
    assert_eq!(run.state, RunState::Error, "{run:#?}");
    let why = run.targets[0].steps[0].message.clone().unwrap();
    assert!(why.contains("stopped"), "{why}");
}

#[test]
fn a_picture_waits_for_the_screen() {
    let env = run_env("sscw", 0);
    *env.backend.run_screen.lock().unwrap() = png(800, 600, "done");
    *env.backend.run_screens.lock().unwrap() =
        (0..4).map(|i| png(800, 600, &format!("{i} %"))).collect();
    let run = linux_run(&env, "  - {screenshot: now, when_still: true}\n");
    assert_eq!(run.state, RunState::Passed, "{run:#?}");
    let picture = first_artifacts(&run).join("screenshot-now.png");
    assert_eq!(std::fs::read(picture).unwrap(), png(800, 600, "done"));
}

#[test]
fn a_screen_that_never_stands_still_fails_the_step() {
    let env = run_env("sscn", 0);
    *env.backend.run_screen.lock().unwrap() = png(800, 600, "end");
    *env.backend.run_screens.lock().unwrap() =
        (0..500).map(|i| png(800, 600, &format!("{i}"))).collect();
    let run = linux_run(
        &env,
        "  - {name: film, input: [{type: a}], when_still: true, timeout_secs: 3}\n",
    );
    let why = failed(&run, "film");
    assert!(why.contains("did not stand still"), "{why}");
    assert!(input_of(&env).is_empty());
}

/// Only a live ISO loses something when it restarts. An installer restarts
/// its system on purpose, and the next step wants to see it.
#[test]
fn a_restart_of_an_installed_system_does_not_end_a_wait() {
    let env = run_env("ssr2", 0);
    *env.backend.run_screen.lock().unwrap() = png(800, 600, "back again");
    *env.backend.run_screens.lock().unwrap() =
        (0..8).map(|i| png(800, 600, &format!("{i}"))).collect();
    let head = "schema: 4\nname: gui\ntargets: [{template: debian}]\nsteps:\n";
    let look = format!("{head}  - {{screenshot: after, when_still: true}}\n");
    let (_, run) = time_after_start(&env, &look, reset_the_guest);
    assert_eq!(run.state, RunState::Passed, "{run:#?}");

    let wait = format!("{head}  - {{serial: never printed, timeout_secs: 2}}\n");
    let (_, run) = time_after_start(&env, &wait, reset_the_guest);
    assert_eq!(run.state, RunState::Failed, "{run:#?}");
}

#[test]
fn a_screen_that_cannot_be_seen_says_why() {
    let env = run_env("sscb", 0);
    *env.backend.run_broken_screen.lock().unwrap() = true;
    let run = linux_run(
        &env,
        "  - {keys: [ret], when_still: true, timeout_secs: 2}\n",
    );
    assert_eq!(run.state, RunState::Failed, "{run:#?}");
    let why = run.targets[0].steps[0].message.clone().unwrap();
    assert!(why.contains("no surface"), "{why}");
}

/// Two pictures of the same name are two pictures.
#[test]
fn no_picture_replaces_another() {
    let env = run_env("ssc2", 0);
    *env.backend.run_screen.lock().unwrap() = png(800, 600, "second");
    *env.backend.run_screens.lock().unwrap() = [png(800, 600, "first")].into();
    let run = linux_run(&env, "  - {screenshot: a}\n  - {screenshot: a}\n");
    assert_eq!(run.state, RunState::Passed, "{run:#?}");
    let picture = |name: &str| std::fs::read(first_artifacts(&run).join(name)).unwrap();
    assert_eq!(picture("screenshot-a.png"), png(800, 600, "first"));
    assert_eq!(picture("screenshot-a-2.png"), png(800, 600, "second"));
}

/// On a VM of the user, whose password nobody told A-VM.
#[test]
fn a_vm_of_the_user_needs_an_open_desktop() {
    let env = running_windows_guest("sscv");
    env.no_disk_floor();
    env.backend.last_machine().lock().unwrap().screen = png(1280, 800, "a screen");
    let run_on_it = |line: &str, code: i32| {
        *env.channel.exec.lock().unwrap() = FakeExec {
            stdout: format!("{line}\r\n").into_bytes(),
            code: Some(code),
            ..FakeExec::default()
        };
        let yaml = "schema: 4\nname: gui\ntargets: [{template: win}]\nsteps:\n  \
                    - {name: in, login: desktop}\n";
        let req = RunSuite {
            vm: Some("g".into()),
            ..suite_req(yaml, false)
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let run = env.ctl.submit_run(CLI, &req, Some(tx)).unwrap();
        while rx.recv_timeout(Duration::from_secs(30)).is_ok() {}
        env.ctl.show_run(&run.id).unwrap()
    };
    let run = run_on_it("", avm_guest::LOGIN_CLOSED);
    let why = failed(&run, "in");
    assert!(why.contains("log in at the console before"), "{why}");
    assert!(typed(&env).is_empty());
    let run = run_on_it("avm-login: open", 0);
    assert_eq!(run.state, RunState::Passed, "{run:#?}");
    assert_eq!(stdout_of(&run, 0), "A-VM: the desktop was open already\n");
}

#[test]
fn a_vm_without_a_display_says_so() {
    let env = run_env("sscx", 0);
    running_user_vm(&env, "mine");
    for step in ["input: [{wait: 1}]", "keys: [ret]", "screenshot: a"] {
        let yaml =
            format!("schema: 4\nname: gui\ntargets: [{{template: debian}}]\nsteps: [{{{step}}}]\n");
        let req = RunSuite {
            vm: Some("mine".into()),
            ..suite_req(&yaml, false)
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let run = env.ctl.submit_run(CLI, &req, Some(tx)).unwrap();
        while rx.recv_timeout(Duration::from_secs(30)).is_ok() {}
        let run = env.ctl.show_run(&run.id).unwrap();
        assert_eq!(run.state, RunState::Error, "{step}: {run:#?}");
        let why = run.targets[0].steps[0].message.clone().unwrap();
        assert!(why.contains("has no display"), "{step}: {why}");
    }
}

#[test]
fn the_report_shows_the_pictures() {
    let env = run_env("sscr", 0);
    *env.backend.run_screen.lock().unwrap() = png(800, 600, "a console");
    let run = linux_run(
        &env,
        "  - {screenshot: z-first}\n  - {screenshot: a-second}\n  \
         - {name: bad, input: [{click: [900, 5]}]}\n",
    );
    assert_eq!(run.state, RunState::Failed, "{run:#?}");
    let read = |name: &str| std::fs::read_to_string(run.dir.join(name)).unwrap();
    let json: serde_json::Value = serde_json::from_str(&read("report.json")).unwrap();
    let pictures = &json["targets"][0]["pictures"];
    let of = |name: &str| format!("artifacts/0-deb/screenshot-{name}.png");
    assert_eq!(
        *pictures,
        json!([of("z-first"), of("a-second"), of("failure-bad")])
    );
    let html = read("report.html");
    let data = avm_guest::encoding::base64_encode(&png(800, 600, "a console"));
    assert_eq!(html.matches(&data).count(), 3, "{html}");

    // Asked for as text, it has links.
    let text = env.ctl.run_html(&run.id, None).unwrap().text;
    assert!(!text.contains("<img"), "{text}");
    assert!(text.contains(&format!("href=\"{}\"", of("a-second"))));

    // One that was cut off and one that is something else are links, too.
    let dir = first_artifacts(&run);
    let whole = png(800, 600, "a console");
    std::fs::write(
        dir.join("screenshot-z-first.png"),
        &whole[..whole.len() - 3],
    )
    .unwrap();
    std::fs::write(dir.join("screenshot-a-second.png"), "<svg/>").unwrap();
    env.ctl.write_run_report(&run.id).unwrap();
    let html = read("report.html");
    assert_eq!(html.matches("<img").count(), 1);
    assert_eq!(html.matches("screenshot-z-first.png").count(), 2, "{html}");
}

#[test]
fn an_installed_system_is_used_through_its_screen() {
    let env = boot_disk_env("ssci", true);
    *env.backend.run_screen.lock().unwrap() = png(800, 600, "installed");
    let yaml = "schema: 4\nname: iso\ntargets: [{template: simple-os, name: os}]\nsteps:\n  \
                - {input: [{keys: [ret]}]}\n  - {boot: disk}\n  \
                - {input: [{click: [799, 599]}]}\n  - {screenshot: after, when_still: true}\n";
    let (run, _) = run_suite(&env, yaml, false);
    assert_eq!(run.state, RunState::Passed, "{run:#?}");
    // The new machine has the click only.
    assert!(typed(&env).is_empty());
    assert!(!input_of(&env).is_empty());
}
