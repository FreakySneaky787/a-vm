// SPDX-License-Identifier: Apache-2.0

//! `shows` and clicks on an excerpt of the screen (ADR-0044), in suites and
//! in `vm.input`.

use avm_domain::{Display, StepResult};
use avm_vm::InputEvent;
use serde_json::{Value, json};

use super::screen::{input_of, last_audit, typed};
use super::*;

type Colour = [u8; 3];
const WHITE: Colour = [255, 255, 255];
const BLACK: Colour = [0, 0, 0];

/// The screen of the VMs here.
const SIZE: (u32, u32) = (200, 120);

pub(super) fn encode(size: (u32, u32), colour: impl Fn(u32, u32) -> Colour) -> Vec<u8> {
    let mut data = Vec::new();
    for y in 0..size.1 {
        for x in 0..size.0 {
            data.extend(colour(x, y));
        }
    }
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, size.0, size.1);
    encoder.set_color(png::ColorType::Rgb);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&data).unwrap();
    writer.finish().unwrap();
    out
}

/// A plain screen with a black sign of 6 x 6 pixels at each place.
pub(super) fn signs(places: &[(u32, u32)]) -> Vec<u8> {
    encode(SIZE, |x, y| {
        let on =
            |(at, down): &(u32, u32)| (*at..at + 6).contains(&x) && (*down..down + 6).contains(&y);
        if places.iter().any(on) { BLACK } else { WHITE }
    })
}

/// The sign with 3 white pixels around it: 12 x 12.
fn sign() -> Vec<u8> {
    encode((12, 12), |x, y| {
        match (3..9).contains(&x) && (3..9).contains(&y) {
            true => BLACK,
            false => WHITE,
        }
    })
}

/// A folder for suites with the excerpt `a.png` in it.
pub(super) fn folder(env: &Env) -> PathBuf {
    let dir = env.user_dir().join("suite");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.png"), sign()).unwrap();
    dir
}

fn suite(steps: &str) -> String {
    format!("schema: 4\nname: gui\ntargets: [{{template: debian, name: deb}}]\nsteps:\n{steps}")
}

fn request(env: &Env, yaml: &str) -> RunSuite {
    RunSuite {
        base_dir: Some(folder(env)),
        ..suite_req(yaml, false)
    }
}

/// A run of these steps on a VM that shows `first`, one after the other, and
/// then `screen`.
pub(super) fn run_steps(env: &Env, first: Vec<Vec<u8>>, screen: Vec<u8>, steps: &str) -> RunView {
    *env.backend.run_screens.lock().unwrap() = first.into();
    *env.backend.run_screen.lock().unwrap() = screen;
    finished(env, &request(env, &suite(steps)))
}

fn finished(env: &Env, req: &RunSuite) -> RunView {
    let (tx, rx) = std::sync::mpsc::channel();
    let run = env.ctl.submit_run(CLI, req, Some(tx)).unwrap();
    while rx.recv_timeout(Duration::from_secs(60)).is_ok() {}
    env.ctl.show_run(&run.id).unwrap()
}

fn log_of(run: &RunView, step: usize) -> String {
    let logs = std::fs::read_dir(run.dir.join("logs")).unwrap().next();
    let logs = std::fs::read_dir(logs.unwrap().unwrap().path()).unwrap();
    let of_step = |path: &PathBuf| {
        let name = path.file_name().unwrap().to_string_lossy();
        name.starts_with(&format!("{step:02}-")) && name.ends_with(".stdout")
    };
    let mut found = logs.map(|e| e.unwrap().path()).filter(of_step);
    std::fs::read_to_string(found.next().unwrap()).unwrap()
}

/// Where the pointer went, in pixels.
fn pointer_of(env: &Env) -> Vec<(u32, u32)> {
    let pixel = |at: u16, side: u32| u32::from(at) * side / 32768;
    let position = |e| match e {
        InputEvent::Pointer { x, y } => Some((pixel(x, SIZE.0), pixel(y, SIZE.1))),
        _ => None,
    };
    input_of(env).into_iter().filter_map(position).collect()
}

fn clicks_of(env: &Env) -> usize {
    let down = |e: &InputEvent| matches!(e, InputEvent::Button { down: true, .. });
    input_of(env).iter().filter(|e| down(e)).count()
}

/// The lower right corner.
const CORNER: (u32, u32) = (199, 119);

#[test]
fn a_step_waits_until_the_screen_shows_an_excerpt() {
    let env = run_env("fnd", 0);
    let run = run_steps(
        &env,
        vec![signs(&[]), signs(&[(5, 5), (150, 80)])],
        signs(&[(50, 40)]),
        "  - {name: there, shows: a.png}\n  - {shows: a.png}\n",
    );
    assert_eq!(run.state, RunState::Passed, "{run:#?}");
    // At the first find, wherever it is.
    assert_eq!(log_of(&run, 0), "A-VM: \"a.png\" is at (2, 2)\n");
    assert_eq!(log_of(&run, 1), "A-VM: \"a.png\" is at (47, 37)\n");
    assert_eq!(input_of(&env), []);
}

/// The one step failed: its reason, and the two pictures that were kept.
fn missed(run: &RunView, step: &str) -> (String, Vec<u8>, Vec<u8>) {
    assert_eq!(run.state, RunState::Failed, "{run:#?}");
    let s = &run.targets[0].steps[0];
    assert_eq!(s.result, StepResult::Fail);
    let log = log_of(run, 0);
    let kept = |what: &str| {
        let name = format!("screenshot-{what}-{step}.png");
        assert!(log.contains(&name), "{log}");
        std::fs::read(first_artifacts(run).join(name)).unwrap()
    };
    let why = s.message.clone().unwrap();
    (without_time(&why), kept("failure"), kept("expected"))
}

/// The message without how long A-VM looked: a busy computer begins later.
fn without_time(why: &str) -> String {
    let Some((before, after)) = why.split_once(" within ") else {
        return why.to_owned();
    };
    let after = after.trim_start_matches(|c: char| c.is_ascii_digit());
    before.to_owned() + after.strip_prefix(" s").expect("seconds")
}

#[test]
fn an_excerpt_that_never_comes_fails_the_step_with_the_closest_place() {
    let env = run_env("fnn", 0);
    // Six pixels of the sign are missing.
    let screen = encode(SIZE, |x, y| {
        let sign = (50..56).contains(&x) && (40..46).contains(&y);
        if sign && y > 40 { BLACK } else { WHITE }
    });
    let steps = "  - {name: it is there, shows: a.png, timeout_secs: 5}\n";
    let run = run_steps(&env, vec![signs(&[])], screen.clone(), steps);
    let (why, failure, expected) = missed(&run, "it-is-there");
    assert_eq!(
        why,
        "\"a.png\" was not on the screen. The closest place is at (47, 37): 6 of 144 pixels \
         differ."
    );
    assert_eq!((failure, expected), (screen, sign()));
    // The pointer may stand on it, so it moves away, once.
    assert_eq!(pointer_of(&env), [CORNER]);
    let log = log_of(&run, 0);
    assert_eq!(log.matches("lower right corner").count(), 1, "{log}");
    // Nobody asks later: it is with the results, and nothing else is.
    let kept = std::fs::read_dir(first_artifacts(&run)).unwrap().count();
    assert_eq!(kept, 2);
}

#[test]
fn a_screen_with_nothing_of_the_kind_says_so() {
    let env = run_env("fno", 0);
    let dir = folder(&env);
    let large = encode((201, 60), |x, _| if x < 9 { BLACK } else { WHITE });
    std::fs::write(dir.join("large.png"), large).unwrap();
    let step = |file: &str| format!("  - {{name: s, shows: {file}, timeout_secs: 1}}\n");
    let noise = encode(SIZE, |x, y| [(x * 7) as u8, (y * 11) as u8, 128]);
    let (why, ..) = missed(&run_steps(&env, Vec::new(), noise, &step("a.png")), "s");
    assert_eq!(
        why,
        "\"a.png\" was not on the screen. Nothing similar was there."
    );
    let run = run_steps(&env, Vec::new(), signs(&[(50, 40)]), &step("large.png"));
    let (why, ..) = missed(&run, "s");
    assert!(why.contains("201x60") && why.contains("200x120"), "{why}");
}

#[test]
fn a_click_goes_to_the_middle_of_its_excerpt() {
    let env = run_env("fnc", 0);
    let run = run_steps(
        &env,
        vec![signs(&[])],
        signs(&[(150, 80)]),
        "  - input: [{type: a}, {click: {picture: a.png, button: right, count: 2}}, {type: b}]\n",
    );
    assert_eq!(run.state, RunState::Passed, "{run:#?}");
    assert_eq!(pointer_of(&env), [(153, 83)]);
    assert_eq!(clicks_of(&env), 2);
    assert_eq!(typed(&env), ["a", "b"]);
    assert_eq!(
        log_of(&run, 0),
        "A-VM: \"a.png\" is at (147, 77), clicked at (153, 83)\n\
         A-VM: 2 clicks, 2 typed characters\n"
    );
}

/// A click must not depend on which place comes first.
#[test]
fn a_click_on_an_excerpt_in_two_places_clicks_nowhere() {
    let env = run_env("fn2", 0);
    let steps = "  - {name: c, input: [{type: a}, {click: {picture: a.png}}, {type: b}]}\n";
    let two = signs(&[(50, 40), (150, 80)]);
    let started = Instant::now();
    let run = run_steps(&env, Vec::new(), two.clone(), steps);
    let (why, failure, _) = missed(&run, "c");
    assert!(
        why.contains("\"a.png\" is in 2 places: (47, 37) and (147, 77)"),
        "{why}"
    );
    assert!(why.contains("after 1 of 3 actions"), "{why}");
    assert_eq!(failure, two);
    assert_eq!((clicks_of(&env), typed(&env)), (0, vec!["a".to_owned()]));
    // It does not wait for one of them to go.
    assert!(started.elapsed() < Duration::from_secs(20));

    let rows: Vec<_> = (0..9).map(|i| (4 + 20 * i, 40)).collect();
    let (why, ..) = missed(&run_steps(&env, Vec::new(), signs(&rows), steps), "c");
    assert!(why.contains("in more than 5 places"), "{why}");
    // `shows` is content with one.
    let run = run_steps(&env, Vec::new(), two, "  - {shows: a.png}\n");
    assert_eq!(run.state, RunState::Passed, "{run:#?}");
}

/// A button looks different with the pointer on it.
#[test]
fn the_pointer_moves_away_from_what_it_may_cover() {
    let env = run_env("fnh", 0);
    *env.backend.run_uncovered.lock().unwrap() = Some(signs(&[(50, 40)]));
    let started = Instant::now();
    let steps = "  - {input: [{click: {picture: a.png}}, {click: [1, 2]}]}\n";
    let run = run_steps(&env, Vec::new(), signs(&[]), steps);
    assert_eq!(run.state, RunState::Passed, "{run:#?}");
    assert_eq!(pointer_of(&env), [CORNER, (53, 43), (1, 2)]);
    // Something that needs the pointer may just be slow, like a menu.
    assert!(started.elapsed() > Duration::from_secs(1));
    let log = log_of(&run, 0);
    let (moved, clicked) = (log.find("lower right corner"), log.find("clicked at"));
    assert!(moved.is_some() && moved < clicked, "{log}");
}

#[test]
fn a_cancelled_run_looks_no_further() {
    let env = run_env("fnx", 0);
    *env.backend.run_screen.lock().unwrap() = signs(&[]);
    let (tx, rx) = std::sync::mpsc::channel();
    let req = request(&env, &suite("  - {shows: a.png}\n"));
    let run = env.ctl.submit_run(CLI, &req, Some(tx)).unwrap();
    let started = Instant::now();
    while env.backend.machines.lock().unwrap().len() < 2 || pointer_of(&env).is_empty() {
        assert!(started.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(20));
    }
    env.ctl.cancel_run(CLI, &run.id).unwrap();
    while rx.recv_timeout(Duration::from_secs(20)).is_ok() {}
    assert!(started.elapsed() < Duration::from_secs(20));
    let run = env.ctl.show_run(&run.id).unwrap();
    assert_eq!(run.state, RunState::Cancelled, "{run:#?}");
}

#[test]
fn a_vm_that_ends_while_a_step_looks_is_no_failed_test() {
    let env = run_env("fne", 0);
    *env.backend.click_powers_off.lock().unwrap() = true;
    let steps = "  - {input: [{click: [1, 1]}], continue_on_failure: true}\n  - {shows: a.png}\n";
    let started = Instant::now();
    let run = run_steps(&env, Vec::new(), signs(&[]), steps);
    assert_eq!(run.state, RunState::Error, "{run:#?}");
    let step = run.targets[0].steps.last().unwrap();
    let why = step.message.clone().unwrap();
    assert!(why.contains("stopped"), "{why}");
    assert!(started.elapsed() < Duration::from_secs(20));
}

/// What it was to click on belongs to a session that is gone.
#[test]
fn a_live_iso_that_restarts_ends_the_search() {
    let (env, _) = iso_run_env("fnr", Vec::new());
    let picture = folder(&env).join("a.png").display().to_string();
    for step in [
        format!("shows: '{picture}'"),
        format!("input: [{{click: {{picture: '{picture}'}}}}]"),
    ] {
        *env.backend.run_screen.lock().unwrap() = signs(&[]);
        let yaml = format!(
            "schema: 4\nname: live\ntargets: [{{template: simple-os}}]\nsteps:\n  \
             - {{{step}, timeout_secs: 60}}\n"
        );
        let (took, run) = time_after_start(&env, &yaml, reset_the_guest);
        assert!(took < Duration::from_secs(20), "{took:?}");
        assert_eq!(run.state, RunState::Error, "{run:#?}");
        let why = run.targets[0].steps[0].message.clone().unwrap();
        assert!(why.contains("rebooted"), "{why}");
    }
}

/// The step was not to blame: the run had no more time.
#[test]
fn a_step_that_the_run_cut_short_is_no_missing_excerpt() {
    let env = run_env("fnt", 0);
    *env.backend.run_screen.lock().unwrap() = signs(&[]);
    let yaml = suite("  - {shows: a.png, timeout_secs: 300}\n") + "timeout_secs: 3\n";
    let run = finished(&env, &request(&env, &yaml));
    assert_eq!(run.state, RunState::Error, "{run:#?}");
    let why = run.targets[0].steps[0].message.clone().unwrap();
    assert!(!why.contains("closest"), "{why}");
}

#[test]
fn the_check_of_a_suite_reads_its_excerpts() {
    let env = run_env("fnk", 0);
    let dir = folder(&env);
    std::fs::write(dir.join("plain.png"), encode((40, 40), |_, _| WHITE)).unwrap();
    std::fs::write(dir.join("text.png"), "a.png").unwrap();
    std::fs::write(dir.join("big.png"), vec![0; (4 << 20) + 1]).unwrap();
    std::fs::create_dir_all(dir.join("dir.png")).unwrap();
    let absolute = dir.join("a.png").display().to_string();
    let yaml = suite(&format!(
        "  - {{shows: a.png}}\n  - {{shows: ./a.png}}\n  - {{shows: '{absolute}'}}\n\
         \x20 - {{shows: nowhere.png}}\n  - {{shows: plain.png}}\n  - {{shows: text.png}}\n\
         \x20 - {{shows: big.png}}\n  - {{input: [{{wait: 1}}, {{click: {{picture: dir.png}}}}]}}\n"
    ));
    let check = |base: Option<PathBuf>| {
        let req = ValidateSuite {
            yaml: Some(yaml.clone()),
            base_dir: base,
            ..ValidateSuite::default()
        };
        env.ctl.validate_suite(CLI, &req).unwrap().issues
    };
    let issues = check(Some(dir.clone()));
    let found: Vec<_> = issues.iter().map(|i| i.path.as_str()).collect();
    assert_eq!(
        found,
        [
            "steps[3].shows",
            "steps[4].shows",
            "steps[5].shows",
            "steps[6].shows",
            "steps[7].input[1].click.picture",
        ],
        "{issues:#?}"
    );
    for (issue, says) in issues.iter().zip([
        "\"nowhere.png\"",
        "empty area",
        "no PNG file",
        "4 MiB",
        "is no file",
    ]) {
        assert!(issue.message.contains(says), "{issue}");
    }
    // Text that was never saved has no folder.
    let issues = check(None);
    assert_eq!(issues.len(), 7, "{issues:#?}");
    assert!(
        issues[0].message.contains("suite's directory"),
        "{}",
        issues[0]
    );
}

#[test]
fn an_agent_s_excerpts_are_in_its_project() {
    let env = run_env("fna", 0);
    let project = folder(&env);
    let outside = env.user_dir().join("outside.png");
    std::fs::write(&outside, sign()).unwrap();
    let agent = agent_in(&env, &project);
    let check = |file: &str| {
        let req = ValidateSuite {
            yaml: Some(suite(&format!("  - {{shows: '{file}'}}\n"))),
            base_dir: Some(project.clone()),
            ..ValidateSuite::default()
        };
        env.ctl.validate_suite(&agent, &req).unwrap().issues
    };
    assert_eq!(check("a.png"), []);
    for file in ["../outside.png", &outside.display().to_string()] {
        let issues = check(file);
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert_eq!(issues[0].path, "steps[0].shows");
        assert!(issues[0].message.contains("outside the agent's paths"));
    }
}

/// A new excerpt is another test, not a flaky one.
#[test]
fn a_new_excerpt_makes_no_step_flaky() {
    let env = run_env("fnf", 0);
    let steps = "  - {name: s, shows: a.png, timeout_secs: 1}\n";
    let run = run_steps(&env, Vec::new(), signs(&[(50, 40)]), steps);
    assert_eq!(run.state, RunState::Passed, "{run:#?}");
    let environment = |run: &RunView| {
        let report = std::fs::read(run.dir.join("report.json")).unwrap();
        let report: Value = serde_json::from_slice(&report).unwrap();
        report["targets"][0]["environment"]["pictures_sha256"].clone()
    };
    let first = environment(&run);
    assert_eq!(first.as_str().map(str::len), Some(64), "{first}");
    let again = run_steps(&env, Vec::new(), signs(&[]), steps);
    let flaky = |run: &RunView| {
        let history = env.ctl.run_history(&run.id, None).unwrap();
        history.steps[0].flaky.is_some()
    };
    assert_eq!(environment(&again), first);
    assert!(flaky(&again), "the same input, another result");

    let env = run_env("fng", 0);
    run_steps(&env, Vec::new(), signs(&[(50, 40)]), steps);
    let req = request(&env, &suite(steps));
    let other = encode((12, 12), |x, _| if x < 6 { BLACK } else { WHITE });
    std::fs::write(req.base_dir.as_ref().unwrap().join("a.png"), other).unwrap();
    let changed = finished(&env, &req);
    assert_eq!(changed.state, RunState::Failed, "{changed:#?}");
    assert_ne!(environment(&changed), first);
    let history = env.ctl.run_history(&changed.id, None).unwrap();
    assert_eq!(history.steps[0].flaky, None);
    // A suite without excerpts says nothing about them.
    let none = finished(&env, &request(&env, &suite("  - {run: [x]}\n")));
    assert!(environment(&none).is_null());
}

/// What was read when the run was submitted counts.
#[test]
fn a_file_that_changes_during_the_run_does_not_matter() {
    let env = run_env("fnv", 0);
    let first = vec![signs(&[]); 3];
    *env.backend.run_screens.lock().unwrap() = first.into();
    *env.backend.run_screen.lock().unwrap() = signs(&[(50, 40)]);
    let req = request(&env, &suite("  - {shows: a.png}\n"));
    let (tx, rx) = std::sync::mpsc::channel();
    let run = env.ctl.submit_run(CLI, &req, Some(tx)).unwrap();
    std::fs::remove_file(req.base_dir.unwrap().join("a.png")).unwrap();
    while rx.recv_timeout(Duration::from_secs(60)).is_ok() {}
    let run = env.ctl.show_run(&run.id).unwrap();
    assert_eq!(run.state, RunState::Passed, "{run:#?}");
}

/// The running VM `v`, which shows a sign at each place.
pub(super) fn vm_env(tag: &str, places: &[(u32, u32)]) -> (Env, PathBuf) {
    let env = Env::new(tag);
    let vm = CreateVm {
        display: Some(Display::Vga),
        ..create("v", Some(GIB))
    };
    env.ctl.create_vm(CLI, &vm).unwrap();
    env.ctl.start_vm(CLI, "v").unwrap();
    env.backend.last_machine().lock().unwrap().screen = signs(places);
    let dir = folder(&env);
    (env, dir)
}

pub(super) fn input(actions: Value, base: Option<&Path>, find_secs: Option<u32>) -> VmInput {
    VmInput {
        vm: "v".into(),
        actions: actions.as_array().unwrap().clone(),
        screen: false,
        base_dir: base.map(Path::to_path_buf),
        find_secs,
    }
}

/// The time is up when the picture comes, but it shows what was asked for.
#[test]
fn a_picture_that_comes_late_counts() {
    let (env, dir) = vm_env("fnl", &[(50, 40)]);
    env.backend.last_machine().lock().unwrap().slow_screen = Duration::from_millis(1500);
    let click = json!([{"click": {"picture": "a.png"}}]);
    (env.ctl)
        .vm_input(CLI, &input(click, Some(&dir), Some(1)), &mut || true)
        .unwrap();
    assert_eq!(pointer_of(&env), [(53, 43)]);
}

/// Nobody knows then whether the screen shows it.
#[test]
fn a_search_that_is_not_through_in_time_says_so() {
    let (env, dir) = vm_env("fnw", &[]);
    let stripes = |x: u32| if x.is_multiple_of(2) { BLACK } else { WHITE };
    let screen = encode((1280, 800), |x, _| stripes(x));
    env.backend.last_machine().lock().unwrap().screen = screen;
    let odd = [(101, 50), (201, 150), (301, 250), (51, 280)];
    let excerpt = encode((400, 300), |x, y| match odd.contains(&(x, y)) {
        true => BLACK,
        false => stripes(x),
    });
    std::fs::write(dir.join("stripes.png"), excerpt).unwrap();
    let click = json!([{"click": {"picture": "stripes.png"}}]);
    let e = (env.ctl)
        .vm_input(CLI, &input(click, Some(&dir), Some(1)), &mut || true)
        .unwrap_err()
        .to_string();
    assert!(e.contains("could not be searched in time"), "{e}");
    assert!(!e.contains("was not on the screen"), "{e}");
}

#[test]
fn an_input_finds_its_excerpt() {
    let (env, dir) = vm_env("fni", &[(50, 40)]);
    let act = |actions: Value, base: Option<&Path>, secs: Option<u32>| {
        env.ctl
            .vm_input(CLI, &input(actions, base, secs), &mut || true)
    };
    let click = json!([{"click": {"picture": "a.png"}}]);
    act(click.clone(), Some(&dir), None).unwrap();
    assert_eq!(pointer_of(&env), [(53, 43)]);
    assert_eq!(last_audit(&env).2, "1 click");
    let absolute = json!([{"click": {"picture": dir.join("a.png")}}]);
    act(absolute, None, None).unwrap();

    let done = input_of(&env).len();
    let first = json!([{"type": "a"}, {"click": {"picture": "b.png"}}]);
    for (actions, base, secs, says) in [
        // Known before anything is done.
        (first, Some(&*dir), None, "actions[1]"),
        (click.clone(), None, None, "base_dir"),
        (click.clone(), Some(Path::new("suite")), None, "absolute"),
        (click.clone(), Some(&*dir), Some(0), "find_secs"),
        (click.clone(), Some(&*dir), Some(61), "find_secs"),
    ] {
        let e = act(actions, base, secs).unwrap_err();
        assert!(matches!(e, ControllerError::Invalid { .. }), "{e}");
        assert!(e.to_string().contains(says), "{e}");
    }
    assert_eq!(input_of(&env).len(), done);

    // The time is one for all excerpts of the call.
    env.backend.last_machine().lock().unwrap().screen = signs(&[]);
    let started = Instant::now();
    let e = act(click, Some(&dir), Some(1)).unwrap_err();
    assert!(matches!(e, ControllerError::Failed(_)), "{e}");
    let why = e.to_string();
    assert!(why.contains("after 0 of 1 actions"), "{why}");
    assert!(why.contains("not on the screen within"), "{why}");
    assert!(started.elapsed() < Duration::from_secs(10));
    // Positions and names are in no log.
    let (_, ok, detail) = last_audit(&env);
    assert!(
        !ok && detail.contains("did not show an excerpt"),
        "{detail}"
    );
    assert!(
        !detail.contains("a.png") && !detail.contains('('),
        "{detail}"
    );
}

#[test]
fn an_agent_s_input_reads_its_project_only() {
    let (env, dir) = vm_env("fnj", &[(50, 40)]);
    std::fs::write(env.user_dir().join("outside.png"), sign()).unwrap();
    let agent = agent_in(&env, &dir);
    let act = |file: &str, base: &Path| {
        let req = input(json!([{"click": {"picture": file}}]), Some(base), None);
        env.ctl.vm_input(&agent, &req, &mut || true)
    };
    act("a.png", &dir).unwrap();
    not_allowed(act("../outside.png", &dir));
    not_allowed(act("outside.png", &env.user_dir()));
}

#[test]
fn a_caller_that_goes_away_looks_no_further() {
    let (env, dir) = vm_env("fnq", &[]);
    let req = input(
        json!([{"click": {"picture": "a.png"}}]),
        Some(&dir),
        Some(60),
    );
    let started = Instant::now();
    let mut going = || started.elapsed() < Duration::from_millis(600);
    let e = env.ctl.vm_input(CLI, &req, &mut going).unwrap_err();
    assert!(e.to_string().contains("stopped waiting"), "{e}");
    assert!(started.elapsed() < Duration::from_secs(5));
}
