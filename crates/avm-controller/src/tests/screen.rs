// SPDX-License-Identifier: Apache-2.0

//! `vm.screen` and `vm.input` (ADR-0043).

use std::sync::atomic::AtomicU32;

use avm_domain::Display;
use avm_test_spec::input::parse_actions;
use avm_vm::InputEvent;
use serde_json::{Value, json};

use super::*;
use crate::inputplan::batches;
use crate::screen::Stillness;

fn agent(name: &str) -> Caller {
    Caller {
        agent: Some(name.into()),
        ..Caller::of(ClientKind::Mcp)
    }
}

/// What A-VM reads of a PNG: its header, and that it differs by `content`.
pub(super) fn png(width: u32, height: u32, content: &str) -> Vec<u8> {
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    png.extend(width.to_be_bytes());
    png.extend(height.to_be_bytes());
    png.extend(content.as_bytes());
    png.extend(b"IEND\xaeB`\x82");
    png
}

/// The running VM `v` with a screen of 1280x800.
fn screen_env(tag: &str) -> Env {
    let env = Env::new(tag);
    let vm = CreateVm {
        display: Some(Display::Vga),
        ..create("v", Some(GIB))
    };
    env.ctl.create_vm(CLI, &vm).unwrap();
    env.ctl.start_vm(CLI, "v").unwrap();
    env.backend.last_machine().lock().unwrap().screen = png(1280, 800, "desktop");
    env
}

fn look(wait: u32) -> ScreenRequest {
    ScreenRequest {
        vm: "v".into(),
        wait_still_secs: Some(wait),
    }
}

/// Input without a picture afterwards.
fn act(actions: Value) -> VmInput {
    VmInput {
        vm: "v".into(),
        actions: actions.as_array().unwrap().clone(),
        screen: false,
        base_dir: None,
        find_secs: None,
    }
}

pub(super) fn input_of(env: &Env) -> Vec<InputEvent> {
    env.backend.last_machine().lock().unwrap().input.clone()
}

/// The keys that went down, in order.
pub(super) fn typed(env: &Env) -> Vec<String> {
    let down = |e| match e {
        InputEvent::Key { qcode, down: true } => Some(qcode),
        _ => None,
    };
    input_of(env).into_iter().filter_map(down).collect()
}

pub(super) fn last_audit(env: &Env) -> (String, bool, String) {
    let e = env.ctl.audit(1).unwrap().remove(0);
    (e.action, e.ok, e.detail.unwrap_or_default())
}

#[test]
fn every_action_is_short_and_lets_go_of_everything() {
    let text = "Aa\n".repeat(300);
    let actions = parse_actions(&[
        json!({"click": {"at": [5, 5], "button": "right", "count": 3, "hold": ["ctrl", "shift"]}}),
        json!({"move": [5, 5]}),
        json!({"drag": {"from": [0, 0], "to": [1279, 799]}}),
        json!({"scroll": {"at": [5, 5], "up": 50}}),
        json!({"type": text}),
        json!({"keys": ["ctrl-alt-delete", "a", "b", "c", "d", "e", "f", "g"]}),
    ])
    .unwrap();
    for action in &actions {
        let batches = batches(action, (1280, 800));
        assert!(!batches.is_empty());
        for batch in batches {
            let mut pauses = Duration::ZERO;
            let mut pressed = Vec::new();
            for event in batch {
                match event {
                    InputEvent::Pause(time) => pauses += time,
                    InputEvent::Key { qcode, down } if down => pressed.push(qcode),
                    InputEvent::Key { qcode, .. } => pressed.retain(|p| *p != qcode),
                    InputEvent::Button { button, down } if down => pressed.push(button.into()),
                    InputEvent::Button { button, .. } => pressed.retain(|p| p != button),
                    InputEvent::Pointer { .. } => {}
                }
            }
            assert!(pressed.is_empty(), "{action:?} leaves {pressed:?}");
            assert!(
                pauses <= avm_vm::supervisor::MAX_INPUT_TIME,
                "{action:?} takes {pauses:?}"
            );
        }
    }
}

#[test]
fn a_position_is_the_middle_of_its_pixel() {
    for (width, height) in [(640, 480), (1280, 800), (3840, 2160)] {
        for x in 0..width {
            let action = parse_actions(&[json!({"move": [x, height - 1]})]).unwrap();
            let Some(InputEvent::Pointer { x: at, y }) =
                batches(&action[0], (width, height))[0].first().cloned()
            else {
                panic!("a move is a position");
            };
            // As a guest scales the tablet's 32768 steps to its pixels.
            assert_eq!(u32::from(at) * width / 32768, x);
            assert_eq!(u32::from(y) * height / 32768, height - 1);
        }
    }
}

#[test]
fn still_means_nothing_new_for_a_second() {
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    // Pictures by number, one every 250 ms; the index of the first that is
    // called still.
    let still = |pictures: &[u64]| {
        let mut s = Stillness::default();
        pictures
            .iter()
            .enumerate()
            .position(|(i, p)| s.see(*p, at(i as u64 * 250)))
    };
    assert_eq!(still(&[1, 1, 1, 1, 1]), Some(4));
    // A blinking cursor: both pictures were there before.
    assert_eq!(still(&[1, 2, 1, 2, 1, 2]), Some(5));
    // A progress bar never comes back to an earlier picture.
    assert_eq!(still(&[1, 2, 3, 4, 5, 6, 7, 8]), None);
    // A program that reacts late.
    assert_eq!(still(&[1, 1, 1, 2, 2, 2, 2, 2]), Some(7));
    // A turning circle comes back to earlier pictures, but does not rest.
    let circle: Vec<u64> = (0..40).map(|i| i % 4).collect();
    assert_eq!(still(&circle), None);
    let then_done = [&circle[..], &[9; 8]].concat();
    assert_eq!(still(&then_done), Some(44));
}

#[test]
fn a_picture_has_its_size_and_leaves_no_file() {
    let env = screen_env("scp");
    let bytes = png(1280, 800, "desktop");
    let seen = env.ctl.vm_screen(CLI, &look(5), &mut || true).unwrap();
    assert_eq!(seen.vm_name, "v");
    let picture = seen.picture;
    assert_eq!((picture.width, picture.height), (1280, 800));
    assert_eq!(picture.still, Some(true));
    assert_eq!(
        picture.png_base64,
        avm_guest::encoding::base64_encode(&bytes)
    );
    // At once: nobody knows whether it stands still.
    let seen = env.ctl.vm_screen(CLI, &look(0), &mut || true).unwrap();
    assert_eq!(seen.picture.still, None);
    let left = std::fs::read_dir(env.ctl.vm_run_dir(&seen.vm_id)).map_or(0, |d| d.count());
    assert_eq!(left, 0, "a picture was left behind");

    // A screen that never stands still is shown at the end of the wait.
    env.backend.last_machine().lock().unwrap().next_screens = (0..100)
        .map(|i| png(1024, 768, &format!("clock {i}")))
        .collect();
    let before = Instant::now();
    let seen = env.ctl.vm_screen(CLI, &look(1), &mut || true).unwrap();
    assert!(before.elapsed() < Duration::from_secs(3));
    assert_eq!(seen.picture.still, Some(false));
    assert_eq!(seen.picture.width, 1024);

    let e = env.ctl.vm_screen(CLI, &look(61), &mut || true).unwrap_err();
    assert!(matches!(e, ControllerError::Invalid { .. }), "{e}");
}

/// What is cut later is what a client saw, not what the screen shows then.
#[test]
fn the_last_three_pictures_of_a_vm_are_kept() {
    let env = screen_env("skp");
    let vm = env.ctl.show_vm("v").unwrap().id;
    let see = |what: &str| {
        env.backend.last_machine().lock().unwrap().screen = png(1280, 800, what);
        let seen = env.ctl.vm_screen(CLI, &look(0), &mut || true).unwrap();
        seen.picture.picture_id.unwrap()
    };
    let kept = |id: &str| env.ctl.live.kept_picture(&vm, id);
    let ids = ["one", "two", "three", "four"].map(see);
    assert_eq!(kept(&ids[0]), None);
    for (id, what) in ids.iter().zip(["one", "two", "three", "four"]).skip(1) {
        assert_eq!(kept(id).unwrap()[..], png(1280, 800, what));
    }
    // The same picture again pushes no other one out, and is new again.
    assert_eq!(see("two"), ids[1]);
    see("five");
    assert_eq!(kept(&ids[2]), None);
    assert!(kept(&ids[1]).is_some());
    // An input shows its picture in the same way.
    let done = env.ctl.vm_input(
        CLI,
        &VmInput {
            screen: true,
            ..act(json!([{"type": "a"}]))
        },
        &mut || true,
    );
    let id = done.unwrap().screen.unwrap().picture_id.unwrap();
    assert!(kept(&id).is_some());
    // The next run of the VM is another screen.
    env.ctl.force_stop_vm(CLI, "v").unwrap();
    env.ctl.start_vm(CLI, "v").unwrap();
    assert_eq!(kept(&id), None);
}

#[test]
fn a_vm_that_has_nothing_to_show_says_why() {
    let env = Env::new("scn");
    let vm = |name: &str, display| CreateVm {
        display: Some(display),
        ..create(name, Some(GIB))
    };
    env.ctl.create_vm(CLI, &vm("v", Display::Vga)).unwrap();
    env.ctl.create_vm(CLI, &vm("blind", Display::None)).unwrap();
    env.ctl.start_vm(CLI, "blind").unwrap();
    let see = |name: &str| {
        let req = ScreenRequest {
            vm: name.into(),
            wait_still_secs: Some(0),
        };
        env.ctl.vm_screen(CLI, &req, &mut || true).unwrap_err()
    };
    let e = see("v");
    assert!(matches!(e, ControllerError::InvalidState(_)));
    assert!(e.to_string().contains("\"v\" is stopped"), "{e}");
    assert_eq!(last_audit(&env).0, "vm.screen");
    let e = see("blind").to_string();
    assert!(e.contains("avm vm edit blind --display vga"), "{e}");
    assert!(matches!(see("nobody"), ControllerError::NotFound(_)));
    let e = env
        .ctl
        .vm_input(CLI, &act(json!([{"keys": ["ret"]}])), &mut || true)
        .unwrap_err();
    assert!(e.to_string().contains("\"v\" is stopped"), "{e}");
}

#[test]
fn a_paused_vm_shows_its_screen_and_takes_no_input() {
    let env = screen_env("scz");
    env.ctl.pause_vm(CLI, "v").unwrap();
    env.ctl.vm_screen(CLI, &look(0), &mut || true).unwrap();
    let e = env
        .ctl
        .vm_input(CLI, &act(json!([{"keys": ["ret"]}])), &mut || true)
        .unwrap_err();
    assert!(e.to_string().contains("paused"), "{e}");
    assert!(input_of(&env).is_empty());
}

#[test]
fn actions_are_done_in_order_and_the_answer_shows_the_screen() {
    let env = screen_env("sca");
    let req = VmInput {
        screen: true,
        ..act(json!([
            {"click": [640, 400]},
            {"type": "Hi!"},
            {"keys": ["ctrl-s"]},
        ]))
    };
    let done = env.ctl.vm_input(CLI, &req, &mut || true).unwrap();
    assert_eq!((done.vm_name.as_str(), done.actions), ("v", 3));
    assert_eq!(done.screen.unwrap().still, Some(true));
    assert_eq!(done.screen_error, None);
    assert_eq!(typed(&env), ["shift", "h", "i", "shift", "1", "ctrl", "s"]);
    let input = input_of(&env);
    let click = input.iter().position(|e| {
        matches!(
            e,
            InputEvent::Button {
                button: "left",
                down: true
            }
        )
    });
    let key = input
        .iter()
        .position(|e| matches!(e, InputEvent::Key { .. }));
    assert!(click < key);
    assert_eq!(
        last_audit(&env),
        (
            "vm.input".into(),
            true,
            "1 click, 3 typed characters, 1 key press".into()
        )
    );
}

#[test]
fn nothing_is_pressed_when_one_action_is_wrong() {
    let env = screen_env("scw");
    let refused = |actions: Value| {
        let e = env
            .ctl
            .vm_input(CLI, &act(actions), &mut || true)
            .unwrap_err();
        assert!(matches!(e, ControllerError::Invalid { .. }), "{e}");
        let (action, ok, detail) = last_audit(&env);
        assert_eq!((action.as_str(), ok), ("vm.input", false));
        assert!(!detail.contains("hunter2"), "{detail}");
        assert!(!detail.contains("1280,"), "{detail}");
        e.to_string()
    };
    let e = refused(json!([{"type": "a"}, {"keys": ["hunter2"]}]));
    assert!(e.contains("actions[1]"), "{e}");
    // The screen as it is now decides, not the one the caller saw.
    let e = refused(json!([{"type": "a"}, {"click": [1280, 5]}]));
    assert!(e.contains("actions[1]") && e.contains("1280x800"), "{e}");
    refused(json!([{"drag": {"from": [5, 5], "to": [5, 800]}}]));
    assert!(input_of(&env).is_empty());
}

/// A queued test run on the VM `name`; returns its id.
pub(super) fn run_on(env: &Env, vm_id: &str, name: &str) -> String {
    env.ctl
        .store()
        .insert_run(&avm_storage::NewRun {
            suite_name: "wc".into(),
            spec_hash: format!("sha256:{}", "ab".repeat(32)),
            spec_json: r#"{"schema":1,"name":"s","targets":[],"steps":[]}"#.into(),
            suite_file: None,
            project_dir: None,
            mode: avm_domain::RunMode::Persistent,
            preserve: false,
            client: ClientKind::Cli,
            targets: vec![avm_storage::NewRunTarget {
                name: "t".into(),
                template_ref: "t".into(),
                template_id: None,
                template_sha512: None,
                vm_id: Some(vm_id.into()),
                vm_name: Some(name.into()),
                helpers: Vec::new(),
            }],
        })
        .unwrap()
        .id
}

fn run_on_v(env: &Env) -> String {
    let vm = env.ctl.show_vm("v").unwrap();
    run_on(env, &vm.id, "v")
}

#[test]
fn nobody_types_into_the_vm_of_a_run() {
    let env = screen_env("scr");
    let run = run_on_v(&env);
    env.ctl.vm_screen(CLI, &look(0), &mut || true).unwrap();
    let e = env
        .ctl
        .vm_input(CLI, &act(json!([{"keys": ["ret"]}])), &mut || true)
        .unwrap_err();
    assert!(e.to_string().contains(&run[..8]), "{e}");
    assert!(input_of(&env).is_empty());
}

#[test]
fn one_input_at_a_time() {
    let env = screen_env("sco");
    let vm = env.ctl.show_vm("v").unwrap();
    let first = env
        .ctl
        .claim_input(&vm.id, "v", Actor::Client, Duration::ZERO, &mut || true)
        .unwrap();
    let e = env
        .ctl
        .claim_input(
            &vm.id,
            "v",
            Actor::Client,
            Duration::from_millis(100),
            &mut || true,
        )
        .err()
        .unwrap();
    assert!(matches!(e, ControllerError::InvalidState(_)), "{e}");
    // The second one waits for the first.
    std::thread::scope(|s| {
        let second = s.spawn(|| {
            env.ctl
                .vm_input(CLI, &act(json!([{"keys": ["ret"]}])), &mut || true)
        });
        std::thread::sleep(Duration::from_millis(200));
        assert!(input_of(&env).is_empty());
        drop(first);
        second.join().unwrap().unwrap();
    });
    assert_eq!(typed(&env), ["ret"]);
}

#[test]
fn a_caller_that_goes_away_types_no_further() {
    let env = screen_env("scg");
    let asked = AtomicU32::new(0);
    let mut going = || asked.fetch_add(1, Ordering::SeqCst) < 3;
    let text = "x".repeat(500);
    let e = env
        .ctl
        .vm_input(
            CLI,
            &act(json!([{"keys": ["esc"]}, {"type": text}])),
            &mut going,
        )
        .unwrap_err();
    assert!(e.to_string().contains("after 1 of 2 actions"), "{e}");
    let typed = typed(&env).len();
    assert!((2..100).contains(&typed), "{typed} keys");
    let (_, ok, detail) = last_audit(&env);
    assert!(!ok && detail.contains("after 1 of 2 actions"), "{detail}");

    // A long wait ends as soon.
    let mut going = || asked.fetch_add(1, Ordering::SeqCst) < 6;
    let before = Instant::now();
    env.ctl
        .vm_input(CLI, &act(json!([{"wait": 60000}])), &mut going)
        .unwrap_err();
    assert!(before.elapsed() < Duration::from_secs(5));
}

#[test]
fn an_input_does_not_go_on_in_the_next_run_of_the_vm() {
    let env = screen_env("sc1");
    std::thread::scope(|s| {
        let input = s.spawn(|| {
            let actions = json!([{"wait": 1500}, {"type": "secret"}]);
            env.ctl.vm_input(CLI, &act(actions), &mut || true)
        });
        std::thread::sleep(Duration::from_millis(300));
        env.ctl.force_stop_vm(CLI, "v").unwrap();
        env.ctl.start_vm(CLI, "v").unwrap();
        let e = input.join().unwrap().unwrap_err();
        assert!(e.to_string().contains("the VM stopped"), "{e}");
    });
    assert!(input_of(&env).is_empty(), "{:?}", input_of(&env));
}

#[test]
fn an_input_ends_when_a_test_run_takes_the_vm() {
    let env = screen_env("sc2");
    std::thread::scope(|s| {
        let input = s.spawn(|| {
            let actions = json!([{"type": "x".repeat(500)}]);
            env.ctl.vm_input(CLI, &act(actions), &mut || true)
        });
        std::thread::sleep(Duration::from_millis(1000));
        let run = run_on_v(&env);
        let e = input.join().unwrap().unwrap_err();
        assert!(e.to_string().contains(&run[..8]), "{e}");
    });
    assert!(typed(&env).len() < 200, "{}", typed(&env).len());
}

#[test]
fn an_agent_is_named_for_an_input_that_was_cancelled() {
    let env = screen_env("sc3");
    let asked = AtomicU32::new(0);
    let mut going = || asked.fetch_add(1, Ordering::SeqCst) < 3;
    let claude = agent("claude-code 2.1");
    let actions = json!([{"type": "x".repeat(500)}]);
    env.ctl
        .vm_input(&claude, &act(actions), &mut going)
        .unwrap_err();
    let used = env.ctl.show_vm("v").unwrap().screen_used.unwrap();
    assert_eq!(used.by, "claude-code 2.1");
    // Its first look afterwards is still told in the audit log.
    env.ctl.vm_screen(&claude, &look(0), &mut || true).unwrap();
    assert_eq!(last_audit(&env).0, "vm.screen");
}

#[test]
fn a_click_that_ends_the_vm_was_done() {
    let env = screen_env("sce");
    env.backend.last_machine().lock().unwrap().click_powers_off = true;
    let req = VmInput {
        screen: true,
        ..act(json!([{"click": [5, 5]}]))
    };
    let done = env.ctl.vm_input(CLI, &req, &mut || true).unwrap();
    assert_eq!(done.screen, None);
    let why = done.screen_error.unwrap();
    assert!(why.contains("\"v\" is stopped"), "{why}");
    assert!(last_audit(&env).1);

    // With more to do, it was not.
    env.ctl.start_vm(CLI, "v").unwrap();
    let machine = env.backend.last_machine();
    machine.lock().unwrap().click_powers_off = true;
    machine.lock().unwrap().screen = png(1280, 800, "desktop");
    let e = env
        .ctl
        .vm_input(
            CLI,
            &act(json!([{"click": [5, 5]}, {"wait": 1000}, {"keys": ["ret"]}])),
            &mut || true,
        )
        .unwrap_err();
    assert!(e.to_string().contains("of 3 actions"), "{e}");
}

#[test]
fn looks_of_one_agent_are_one_entry_a_minute() {
    let env = screen_env("scl");
    let looks = |env: &Env| {
        env.audit()
            .iter()
            .filter(|(action, _)| action == "vm.screen")
            .count()
    };
    assert_eq!(env.ctl.show_vm("v").unwrap().screen_used, None);
    env.ctl.vm_screen(CLI, &look(0), &mut || true).unwrap();
    assert_eq!(
        env.ctl.show_vm("v").unwrap().screen_used,
        None,
        "only what agents do is told"
    );
    let claude = agent("claude-code 2.1");
    for _ in 0..3 {
        env.ctl.vm_screen(&claude, &look(0), &mut || true).unwrap();
    }
    env.ctl
        .vm_screen(&agent("codex 1"), &look(0), &mut || true)
        .unwrap();
    assert_eq!(looks(&env), 3, "one for each of the three");
    let used = env.ctl.show_vm("v").unwrap().screen_used.unwrap();
    assert_eq!(used.by, "codex 1");
    env.ctl
        .vm_input(&claude, &act(json!([{"keys": ["ret"]}])), &mut || true)
        .unwrap();
    let used = env.ctl.show_vm("v").unwrap().screen_used.unwrap();
    assert_eq!(used.by, "claude-code 2.1");
    // The next run of the VM begins without it.
    env.ctl.force_stop_vm(CLI, "v").unwrap();
    env.ctl.start_vm(CLI, "v").unwrap();
    assert_eq!(env.ctl.show_vm("v").unwrap().screen_used, None);
}

#[test]
fn a_request_shows_nothing_of_what_is_typed() {
    let req = act(json!([{"type": "hunter2"}]));
    assert!(!format!("{req:?}").contains("hunter2"));
}
