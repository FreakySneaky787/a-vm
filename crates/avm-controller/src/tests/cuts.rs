// SPDX-License-Identifier: Apache-2.0

//! `picture.cut`: an excerpt from a picture of a run or of a VM's screen
//! (ADR-0044).

use avm_picture::{Excerpt, Shot};
use serde_json::json;

use super::find::{input, run_steps, signs, vm_env};
use super::screen::last_audit;
use super::*;
use crate::cuts::write_excerpt;
use crate::{Cut, CutFrom, PictureCut, ScreenRequest};

fn cut(from: CutFrom, area: [u32; 4], file: Option<&Path>) -> PictureCut {
    PictureCut {
        from,
        area,
        file: file.map(Path::to_path_buf),
        replace: false,
    }
}

fn of_vm(picture: &str) -> CutFrom {
    CutFrom {
        run: None,
        vm: Some("v".into()),
        picture: picture.into(),
    }
}

fn of_run(run: &RunView, picture: &str) -> CutFrom {
    CutFrom {
        run: Some(run.id.clone()),
        vm: None,
        picture: picture.into(),
    }
}

/// Looks at the VM `v`; the picture's id.
fn seen(env: &Env) -> String {
    let look = ScreenRequest {
        vm: "v".into(),
        wait_still_secs: Some(0),
    };
    let seen = env.ctl.vm_screen(CLI, &look, &mut || true).unwrap();
    seen.picture.picture_id.unwrap()
}

/// The sign at (50, 40), with some of what is around it.
const AREA: [u32; 4] = [47, 38, 12, 10];

fn the_file(done: &Cut) -> Vec<u8> {
    avm_guest::encoding::base64_decode(&done.png_base64).unwrap()
}

#[test]
fn what_was_seen_is_cut_and_not_what_is_there_now() {
    let (env, dir) = vm_env("ctv", &[(50, 40)]);
    let id = seen(&env);
    // A menu closes.
    env.backend.last_machine().lock().unwrap().screen = signs(&[]);
    let file = dir.join("pictures").join("ok.png");
    let done = (env.ctl)
        .cut_picture(CLI, &cut(of_vm(&id), AREA, Some(&file)))
        .unwrap();
    assert_eq!((done.width, done.height, done.places), (12, 10, Some(1)));
    assert_eq!(done.file.as_deref(), Some(&*file));
    let bytes = std::fs::read(&file).unwrap();
    assert_eq!(bytes, the_file(&done));
    let places = Excerpt::read(&bytes).unwrap().find_in(
        &Shot::read(&signs(&[(50, 40)])).unwrap(),
        9,
        &mut || true,
    );
    assert_eq!(places.unwrap().len(), 1);
    let (action, ok, detail) = last_audit(&env);
    assert_eq!((&*action, ok), ("picture.cut", true));
    assert!(
        detail.contains("ok.png") && detail.contains(&id),
        "{detail}"
    );
    // A click finds it.
    env.backend.last_machine().lock().unwrap().screen = signs(&[(150, 80)]);
    let click = json!([{"click": {"picture": "pictures/ok.png"}}]);
    (env.ctl)
        .vm_input(CLI, &input(click, Some(&dir), None), &mut || true)
        .unwrap();
}

#[test]
fn a_look_at_an_excerpt_writes_nothing() {
    let (env, dir) = vm_env("ctl", &[(50, 40), (150, 80)]);
    let id = seen(&env);
    let before = env.ctl.audit(100).unwrap().len();
    let done = env
        .ctl
        .cut_picture(CLI, &cut(of_vm(&id), AREA, None))
        .unwrap();
    // A click could not tell which.
    assert_eq!((done.places, done.file.as_ref()), (Some(2), None));
    assert_eq!(env.ctl.audit(100).unwrap().len(), before);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
}

#[test]
fn a_picture_of_a_run_is_cut_by_the_name_the_run_lists() {
    let env = run_env("ctr", 0);
    let run = run_steps(
        &env,
        Vec::new(),
        signs(&[(50, 40)]),
        "  - {screenshot: after}\n",
    );
    assert_eq!(run.state, RunState::Passed, "{run:#?}");
    let [picture] = &*run.targets[0].pictures else {
        panic!("{run:#?}");
    };
    assert!(picture.ends_with("screenshot-after.png"), "{picture}");
    // The list of runs stays short.
    assert!(
        env.ctl.list_runs(None).unwrap()[0].targets[0]
            .pictures
            .is_empty()
    );
    let done = (env.ctl)
        .cut_picture(CLI, &cut(of_run(&run, picture), AREA, None))
        .unwrap();
    assert_eq!(done.places, Some(1));
    // Only what is listed, whatever else is there.
    for other in [
        "screenshot-after.png",
        "../../a.png",
        "report.json",
        "",
        "C:/a.png",
    ] {
        let e = (env.ctl)
            .cut_picture(CLI, &cut(of_run(&run, other), AREA, None))
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("has no picture") && e.contains(&**picture),
            "{e}"
        );
    }
}

#[test]
fn a_picture_of_a_run_comes_whole_or_not_at_all() {
    let env = run_env("ctp", 0);
    let screen = signs(&[(50, 40)]);
    let run = run_steps(
        &env,
        Vec::new(),
        screen.clone(),
        "  - {screenshot: after}\n",
    );
    let picture = &*run.targets[0].pictures[0];
    let seen = env.ctl.run_picture(&run.id, picture).unwrap();
    assert_eq!((seen.width, seen.height), (200, 120));
    let png = avm_guest::encoding::base64_decode(&seen.png_base64).unwrap();
    assert_eq!(png, screen);
    let e = env.ctl.run_picture(&run.id, "../report.json").unwrap_err();
    assert!(e.to_string().contains("has no picture"), "{e}");
    // QEMU was ended while it wrote it.
    std::fs::write(run.dir.join(picture), &screen[..screen.len() - 4]).unwrap();
    let e = env.ctl.run_picture(&run.id, picture).unwrap_err();
    assert!(e.to_string().contains("not a whole picture"), "{e}");
}

#[test]
fn a_run_that_is_not_over_has_no_picture_to_cut() {
    let env = run_env("ctu", 0);
    let run = (env.ctl.store())
        .insert_run(&avm_storage::NewRun {
            suite_name: "s".into(),
            spec_hash: format!("sha256:{}", "ab".repeat(32)),
            spec_json: "{}".into(),
            suite_file: None,
            project_dir: None,
            mode: avm_domain::RunMode::Ephemeral,
            preserve: false,
            client: ClientKind::Cli,
            targets: vec![avm_storage::NewRunTarget {
                name: "deb".into(),
                template_ref: "debian".into(),
                template_id: None,
                template_sha512: None,
                vm_id: None,
                vm_name: None,
                helpers: Vec::new(),
            }],
        })
        .unwrap();
    let from = CutFrom {
        run: Some(run.id),
        vm: None,
        picture: "artifacts/0-deb/screenshot-a.png".into(),
    };
    let e = env
        .ctl
        .cut_picture(CLI, &cut(from, AREA, None))
        .unwrap_err();
    assert!(e.to_string().contains("is not over"), "{e}");
}

#[test]
fn a_cut_that_makes_no_sense_is_refused() {
    let (env, dir) = vm_env("ctx", &[(50, 40)]);
    let id = seen(&env);
    let refused = |req: &PictureCut| {
        let e = env.ctl.cut_picture(CLI, req).unwrap_err().to_string();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "{e}");
        e
    };
    let new = dir.join("new.png");
    for (area, says) in [
        ([189, 0, 12, 10], "200x120"),
        ([u32::MAX, 0, 12, 10], "200x120"),
        ([0, 0, 0, 10], "is empty"),
        ([47, 38, 7, 10], "at least 8x8"),
        ([100, 60, 40, 40], "empty area"),
    ] {
        let e = refused(&cut(of_vm(&id), area, Some(&new)));
        assert!(e.contains(says), "{e}");
    }
    let e = refused(&cut(of_vm("01234567"), AREA, Some(&new)));
    assert!(e.contains("look at the screen again"), "{e}");
    let both = CutFrom {
        run: Some("x".into()),
        ..of_vm(&id)
    };
    let none = CutFrom {
        vm: None,
        ..of_vm(&id)
    };
    for from in [both, none] {
        let e = refused(&cut(from, AREA, None));
        assert!(e.contains("either"), "{e}");
    }
    let e = refused(&cut(of_vm(&id), AREA, Some(&dir.join("new.jpg"))));
    assert!(e.contains(".png"), "{e}");
    let e = refused(&cut(of_vm(&id), AREA, Some(Path::new("new.png"))));
    assert!(e.contains("absolute"), "{e}");
    let own = env.ctl.layout().root().join("new.png");
    let e = refused(&cut(of_vm(&id), AREA, Some(&own)));
    assert!(e.contains("A-VM's own data"), "{e}");
    let (action, ok, _) = last_audit(&env);
    assert_eq!((&*action, ok), ("picture.cut", false));
    // Gone with the VM.
    env.ctl.force_stop_vm(CLI, "v").unwrap();
    let e = refused(&cut(of_vm(&id), AREA, None));
    assert!(e.contains("look at the screen again"), "{e}");
}

#[test]
fn a_file_is_only_replaced_on_demand_and_only_a_picture() {
    let (env, dir) = vm_env("cto", &[(50, 40)]);
    let id = seen(&env);
    let old = std::fs::read(dir.join("a.png")).unwrap();
    let mut req = cut(of_vm(&id), AREA, Some(&dir.join("a.png")));
    let e = env.ctl.cut_picture(CLI, &req).unwrap_err().to_string();
    assert!(e.contains("already exists"), "{e}");
    assert_eq!(std::fs::read(dir.join("a.png")).unwrap(), old);
    req.replace = true;
    let done = env.ctl.cut_picture(CLI, &req).unwrap();
    assert_eq!(std::fs::read(dir.join("a.png")).unwrap(), the_file(&done));
    // Something else that is called so, and a folder.
    std::fs::write(dir.join("b.png"), "my notes").unwrap();
    std::fs::create_dir(dir.join("c.png")).unwrap();
    for name in ["b.png", "c.png"] {
        req.file = Some(dir.join(name));
        let e = env.ctl.cut_picture(CLI, &req).unwrap_err().to_string();
        assert!(e.contains("is no PNG file"), "{e}");
    }
    assert_eq!(std::fs::read(dir.join("b.png")).unwrap(), b"my notes");
    // Nothing else is left in the folder.
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);
}

/// Counting can take seconds, and a folder may be swapped for a link in
/// them: nothing lies between the look at the file and its writing.
#[test]
fn the_file_is_written_before_the_places_are_counted() {
    let (env, dir) = vm_env("ctq", &[(50, 40)]);
    let req = cut(of_vm(&seen(&env)), AREA, Some(&dir.join("new.png")));
    let mut asked = 0;
    let mut stop = || {
        asked += 1;
        assert!(dir.join("new.png").is_file(), "not there yet");
        false
    };
    let done = env.ctl.cut(CLI, &req, &mut None, &mut stop).unwrap();
    assert_eq!((done.places, asked), (None, 1));
    assert_eq!(std::fs::read(dir.join("new.png")).unwrap(), the_file(&done));
}

#[test]
fn a_new_file_is_there_as_a_whole_or_not_at_all() {
    let env = Env::new("cth");
    let dir = env.user_dir();
    let bytes = vec![7; 32 << 20];
    for n in 0..5 {
        let file = dir.join(format!("{n}.png"));
        std::thread::scope(|s| {
            let reader = s.spawn(|| {
                let until = Instant::now() + Duration::from_secs(20);
                while Instant::now() < until {
                    if let Ok(meta) = std::fs::metadata(&file) {
                        return meta.len();
                    }
                }
                0
            });
            write_excerpt(&file, &bytes, false).unwrap();
            assert_eq!(reader.join().unwrap(), bytes.len() as u64);
        });
        std::fs::remove_file(&file).unwrap();
    }
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
}

#[test]
fn of_two_cuts_to_one_new_file_the_second_is_refused() {
    let env = Env::new("ctz");
    let dir = env.user_dir();
    let file = dir.join("new.png");
    let results = std::thread::scope(|s| {
        let write = |byte: u8| write_excerpt(&file, &vec![byte; 1 << 20], false);
        let both = [1, 2].map(|byte| s.spawn(move || write(byte)));
        both.map(|t| t.join().unwrap())
    });
    let kept = std::fs::read(&file).unwrap();
    assert!(kept.iter().all(|b| *b == kept[0]) && kept.len() == 1 << 20);
    let winner = usize::from(kept[0]) - 1;
    assert!(results[winner].is_ok(), "{results:?}");
    let e = results[1 - winner].as_ref().unwrap_err();
    assert!(matches!(e, ControllerError::Conflict(_)), "{e}");
    assert!(e.to_string().contains("already exists"), "{e}");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
}

/// `link` leads to the folder `to`.
fn link_dir(to: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(to, link).unwrap();
    // A symbolic link needs rights on Windows that a junction does not.
    #[cfg(windows)]
    {
        let mut mklink = std::process::Command::new("cmd");
        let made = mklink.args(["/c", "mklink", "/J"]).arg(link).arg(to);
        assert!(made.output().unwrap().status.success());
    }
}

#[test]
fn a_link_does_not_lead_an_agent_out_of_its_project() {
    let (env, dir) = vm_env("ctk", &[(50, 40)]);
    let id = seen(&env);
    let outside = env.user_dir().join("outside");
    std::fs::create_dir(&outside).unwrap();
    link_dir(&outside, &dir.join("pictures"));
    let agent = Caller {
        project_dir: Some(std::fs::canonicalize(&dir).unwrap()),
        ..Caller::of(ClientKind::Mcp)
    };
    let file = dir.join("pictures").join("ok.png");
    let e = (env.ctl)
        .cut_picture(&agent, &cut(of_vm(&id), AREA, Some(&file)))
        .unwrap_err();
    assert!(matches!(e, ControllerError::NotAllowed(_)), "{e}");
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
    // The user may have links.
    (env.ctl)
        .cut_picture(CLI, &cut(of_vm(&id), AREA, Some(&file)))
        .unwrap();
    assert!(outside.join("ok.png").is_file());
}

#[cfg(unix)]
#[test]
fn what_a_link_leads_to_is_replaced_and_the_link_stays() {
    let (env, dir) = vm_env("cts", &[(50, 40)]);
    let id = seen(&env);
    let link = dir.join("link.png");
    std::os::unix::fs::symlink(dir.join("a.png"), &link).unwrap();
    let mut req = cut(of_vm(&id), AREA, Some(&link));
    req.replace = true;
    let done = env.ctl.cut_picture(CLI, &req).unwrap();
    assert!(link.symlink_metadata().unwrap().is_symlink());
    assert_eq!(std::fs::read(dir.join("a.png")).unwrap(), the_file(&done));
}

/// `main.ps1:x.png` is a hidden part of the file `main.ps1`.
#[cfg(windows)]
#[test]
fn a_hidden_part_of_another_file_is_no_place_for_an_excerpt() {
    let (env, dir) = vm_env("ctn", &[(50, 40)]);
    let id = seen(&env);
    std::fs::write(dir.join("main.ps1"), "exit 0").unwrap();
    for name in ["main.ps1:x.png", "new.ps1:x.png"] {
        let req = cut(of_vm(&id), AREA, Some(&dir.join(name)));
        let e = env.ctl.cut_picture(CLI, &req).unwrap_err().to_string();
        assert!(e.contains("\":\""), "{e}");
    }
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
}

#[test]
fn an_agent_writes_into_its_project_only() {
    let (env, dir) = vm_env("cta", &[(50, 40)]);
    let id = seen(&env);
    let agent = Caller {
        agent: Some("claude-code 9".into()),
        project_dir: Some(std::fs::canonicalize(&dir).unwrap()),
        ..Caller::of(ClientKind::Mcp)
    };
    let outside = env.user_dir().join("other.png");
    let e = (env.ctl)
        .cut_picture(&agent, &cut(of_vm(&id), AREA, Some(&outside)))
        .unwrap_err();
    assert!(matches!(e, ControllerError::NotAllowed(_)), "{e}");
    assert!(!outside.exists());
    let inside = dir.join("pictures").join("new").join("ok.png");
    (env.ctl)
        .cut_picture(&agent, &cut(of_vm(&id), AREA, Some(&inside)))
        .unwrap();
    assert!(inside.is_file());
    let entry = env.ctl.audit(1).unwrap().remove(0);
    assert_eq!(entry.client_detail.as_deref(), Some("claude-code 9"));
}
