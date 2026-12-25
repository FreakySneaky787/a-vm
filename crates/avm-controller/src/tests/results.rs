// SPDX-License-Identifier: Apache-2.0

//! The history of a suite's runs, flaky steps and the HTML report
//! (ADR-0040).

use avm_test_engine::Flaky;

use super::*;

/// A suite with a project directory of its own.
fn project_env(tag: &str) -> (Env, PathBuf, String) {
    let env = run_env(tag, 0);
    *env.channel.uploads_pass.lock().unwrap() = true;
    let project = env.user_dir().join("proj");
    std::fs::create_dir_all(project.join(".git")).unwrap();
    std::fs::write(project.join("main.c"), "int main;").unwrap();
    let yaml = format!("{RUN_SUITE}project: {{path: '{}'}}\n", project.display());
    (env, project, yaml)
}

fn exits(env: &Env, code: i32) {
    env.channel.exec.lock().unwrap().code = Some(code);
}

/// The first step of the suite, over the runs up to the newest.
fn first_step(env: &Env, run: &str) -> avm_test_engine::HistoryStep {
    env.ctl.run_history(run, None).unwrap().steps.remove(0)
}

#[test]
fn a_step_that_fails_on_the_same_files_is_flaky() {
    let (env, project, yaml) = project_env("rflk");
    run_suite(&env, &yaml, false);
    exits(&env, 3);
    // Another checkout of the same commit: other times, another `.git`.
    std::fs::write(project.join(".git/FETCH_HEAD"), "new").unwrap();
    std::fs::write(project.join("main.c"), "int main;").unwrap();
    let (run, _) = run_suite(&env, &yaml, false);
    assert_eq!(run.state, RunState::Failed);
    let step = first_step(&env, &run.id);
    assert_eq!(
        step.flaky,
        Some(Flaky {
            passed: 1,
            not_passed: 1
        }),
        "{step:?}"
    );
    assert_eq!(
        step.results,
        [Some(StepResult::Fail), Some(StepResult::Pass)]
    );

    // Every report of the run says so.
    let read = |name: &str| std::fs::read_to_string(run.dir.join(name)).unwrap();
    let json: serde_json::Value = serde_json::from_str(&read("report.json")).unwrap();
    let target = &json["targets"][0];
    assert_eq!(target["steps"][0]["flaky"]["not_passed"], 1);
    assert!(target["steps"][1]["flaky"].is_null());
    let digest = target["environment"]["project_sha256"].as_str().unwrap();
    assert_eq!(digest.len(), 64, "{digest}");
    let html = read("report.html");
    assert_eq!(
        run.html.as_deref(),
        Some(run.dir.join("report.html").as_path())
    );
    assert!(html.contains("flaky: passed 1 of 2 runs"), "{html}");
    assert!(
        html.contains("<pre>warn</pre>"),
        "the end of the step's log"
    );
    let markdown = env.ctl.run_markdown(&run.id, None).unwrap().text;
    assert!(markdown.contains("flaky: passed 1 of 2 runs"), "{markdown}");
}

#[test]
fn a_step_that_a_change_broke_is_not_flaky() {
    let (env, project, yaml) = project_env("rbrk");
    run_suite(&env, &yaml, false);
    exits(&env, 3);
    std::fs::write(project.join("main.c"), "int mian;").unwrap();
    let (broken, _) = run_suite(&env, &yaml, false);
    let step = first_step(&env, &broken.id);
    assert_eq!(
        step.results,
        [Some(StepResult::Fail), Some(StepResult::Pass)]
    );
    assert_eq!(step.flaky, None);
    // Nor is one of another suite, or in a VM that is not new.
    exits(&env, 0);
    let other = yaml.replace("['true']", "['false']");
    let (run, _) = run_suite(&env, &other, false);
    let step = first_step(&env, &run.id);
    assert_eq!((step.results.len(), step.flaky), (3, None));
}

#[test]
fn runs_in_the_user_s_vm_are_in_the_history_but_never_flaky() {
    let env = run_env("rper", 0);
    env.ctl
        .create_vm_from_template(CLI, &from_template("mine", "debian", None))
        .unwrap();
    env.ctl.start_vm(CLI, "mine").unwrap();
    let mut last = String::new();
    for code in [0, 3] {
        exits(&env, code);
        let (tx, rx) = std::sync::mpsc::channel();
        let req = RunSuite {
            vm: Some("mine".into()),
            ..suite_req(RUN_SUITE, false)
        };
        last = env.ctl.submit_run(CLI, &req, Some(tx)).unwrap().id;
        while rx.recv_timeout(Duration::from_secs(60)).is_ok() {}
    }
    let step = first_step(&env, &last);
    assert_eq!(
        step.results,
        [Some(StepResult::Fail), Some(StepResult::Pass)]
    );
    assert_eq!(step.flaky, None);
}

#[test]
fn the_history_is_that_of_one_suite_and_has_a_limit() {
    let env = run_env("rhis", 0);
    let suite = |dir: &str, name: &str| {
        let dir = env.user_dir().join(dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("suite.yaml");
        std::fs::write(&file, RUN_SUITE.replace("smoke", name)).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let req = RunSuite {
            file: Some(file),
            ..RunSuite::default()
        };
        let run = env.ctl.submit_run(CLI, &req, Some(tx)).unwrap();
        while rx.recv_timeout(Duration::from_secs(60)).is_ok() {}
        run.id
    };
    let ids: Vec<String> = [("a", "s"), ("b", "s"), ("a", "s"), ("a", "t"), ("a", "s")]
        .into_iter()
        .map(|(dir, name)| suite(dir, name))
        .collect();
    let listed = |run: &str, limit| -> Vec<String> {
        let h = env.ctl.run_history(run, limit).unwrap();
        h.runs.into_iter().map(|r| r.id).collect()
    };
    let same = [&ids[4], &ids[2], &ids[0]].map(String::clone);
    // Whichever of them was asked for, by its id or the start of it.
    assert_eq!(listed(&ids[0], None), same);
    assert_eq!(listed(&ids[4][..12], Some(2)), same[..2]);
    // A report ends with its own run.
    let html = |i: usize| {
        let dir = env.ctl.show_run(&ids[i]).unwrap().dir;
        std::fs::read_to_string(dir.join("report.html")).unwrap()
    };
    assert!(html(0).contains("first run"));
    let again = env.ctl.run_html(&ids[2], None).unwrap();
    assert_eq!(again.format, "html");
    assert!(again.text.contains(&ids[0][..8]) && !again.text.contains(&ids[4][..8]));

    for limit in [0, 101] {
        let e = env.ctl.run_history(&ids[0], Some(limit)).unwrap_err();
        assert!(e.to_string().contains("1 to 100"), "{e}");
    }
    assert!(env.ctl.run_history("nope", None).is_err());
}
