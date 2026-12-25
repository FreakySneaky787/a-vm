// SPDX-License-Identifier: Apache-2.0

//! Runs with several VMs per target (ADR-0041).

use super::*;

const PAIR: &str = "schema: 4
name: pair
targets: [{template: debian, name: deb}]
helpers: [{name: server, template: debian}]
steps:
  - {name: start, on: server, run: [serve]}
  - {name: ask, run: [ask]}
";

/// Which VM each guest command of the newest run went to, in order.
fn commands_by_vm(env: &Env) -> Vec<String> {
    let mut out: Vec<String> = env
        .ctl
        .audit(200)
        .unwrap()
        .into_iter()
        .filter(|e| e.action == "guest.exec")
        .map(|e| e.target.unwrap())
        .collect();
    out.reverse();
    out
}

#[test]
fn a_target_runs_next_to_its_helper() {
    let env = run_env("hlok", 0);
    let (run, _) = run_suite(&env, PAIR, false);
    assert_eq!(run.state, RunState::Passed, "{run:#?}");
    let t = &run.targets[0];
    let helper = &t.helpers[0];
    assert_eq!((helper.name.as_str(), &helper.vm_id), ("server", &None));
    let own = t.vm_name.clone().unwrap();
    assert_eq!(helper.vm_name, Some(format!("{own}-server")));

    // Both VMs are on the network, each at its own port.
    let requests = env.backend.requests.lock().unwrap();
    let ports: Vec<_> = requests
        .iter()
        .filter(|r| r.config.name.starts_with("run-"))
        .map(|r| (r.config.name.clone(), r.test_port))
        .collect();
    assert_eq!(
        ports,
        [(own.clone(), Some(0)), (format!("{own}-server"), Some(1))]
    );
    let vm_of = |name: &str| {
        let r = requests.iter().find(|r| r.config.name == name).unwrap();
        format!("vm:{}", r.vm_id)
    };
    // The steps ran where the suite says.
    assert_eq!(
        commands_by_vm(&env),
        [vm_of(&format!("{own}-server")), vm_of(&own)]
    );
    drop(requests);
    assert_eq!(t.steps[0].on.as_deref(), Some("server"));
    assert_eq!(t.steps[1].on, None);
    assert!(env.ctl.list_vms(true).unwrap().is_empty());
    assert!(env.ctl.list_disks().unwrap().is_empty());
    assert_eq!(env.ctl.active_vms(), 0);

    // The report names the VM of a step, and what the helper was made of.
    let report: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(run.report.unwrap()).unwrap()).unwrap();
    let target = &report["targets"][0];
    assert_eq!(target["steps"][0]["on"], "server");
    assert!(target["steps"][1]["on"].is_null());
    let made_of = &target["environment"]["helpers"]["server"];
    let template = env.ctl.show_template("debian").unwrap();
    assert_eq!(
        made_of["template_sha512"].as_str(),
        template.disk_sha512.as_deref()
    );
    assert_eq!(made_of["guest_os"], "linux");
    let junit = std::fs::read_to_string(run.junit.unwrap()).unwrap();
    assert!(junit.contains("start (on server)"), "{junit}");
}

#[test]
fn a_failed_target_is_kept_with_its_helpers() {
    let env = run_env("hlkeep", 2);
    let (run, _) = run_suite(&env, PAIR, true);
    assert_eq!(run.state, RunState::Failed);
    let t = &run.targets[0];
    assert!(t.vm_preserved);
    let vms = [
        t.vm_id.clone().unwrap(),
        t.helpers[0].vm_id.clone().unwrap(),
    ];
    for (vm, address) in vms.iter().zip(["10.213.77.10", "10.213.77.11"]) {
        assert_eq!(env.ctl.show_vm(vm).unwrap().state, VmState::Stopped);
        let seed = env.ctl.layout().vm_dir(vm).unwrap().join("seed");
        let network = std::fs::read_to_string(seed.join("network-config")).unwrap();
        assert!(
            network.contains(&format!("addresses: [{address}/24]")),
            "{network}"
        );
    }
    // The user's now, one like the other.
    for vm in &vms {
        env.ctl.delete_vm(CLI, vm, false).unwrap();
    }
    env.ctl.delete_run(CLI, &run.id).unwrap();
}

#[test]
fn a_helper_that_does_not_start_ends_the_target_and_leaves_nothing() {
    let env = run_env("hlfail", 0);
    // Only the target's own overlay can be made.
    *env.images.overlays_left.lock().unwrap() = Some(1);
    let (run, _) = run_suite(&env, PAIR, true);
    assert_eq!(run.state, RunState::Error);
    let why = run.targets[0].error.clone().unwrap();
    assert!(why.contains("helper \"server\""), "{why}");
    assert!(env.ctl.list_vms(true).unwrap().is_empty());
    assert!(env.ctl.list_disks().unwrap().is_empty());
}

#[test]
fn a_target_needs_the_memory_of_all_its_vms() {
    let env = run_env("hlram", 0);
    let template = env.ctl.show_template("debian").unwrap().id;
    let config = env.ctl.store().template(&template).unwrap().unwrap().config;
    let one = u64::from(config.memory_mib) << 20;
    env.ctl
        .set_setting(CLI, "max_guest_ram", &(one * 2 - 1).into())
        .unwrap();
    run_suite(&env, RUN_SUITE, false);
    let err = env
        .ctl
        .submit_run(CLI, &suite_req(PAIR, false), None)
        .unwrap_err();
    assert!(err.to_string().contains("can never run"), "{err}");
}

#[test]
fn a_crash_leaves_no_helper_behind() {
    let env = run_env("hlrec", 0);
    let (run, helper) = {
        let mut store = env.ctl.store();
        let suite = avm_test_spec::parse(PAIR).unwrap();
        let template = store.list_templates().unwrap()[0].id.clone();
        let run = store
            .insert_run(&avm_storage::NewRun {
                suite_name: suite.name.clone(),
                spec_hash: avm_test_spec::spec_hash(&suite),
                spec_json: avm_test_spec::canonical_json(&suite),
                suite_file: None,
                project_dir: None,
                mode: avm_domain::RunMode::Ephemeral,
                preserve: false,
                client: CLI.kind,
                targets: vec![avm_storage::NewRunTarget {
                    name: "deb".into(),
                    template_ref: "debian".into(),
                    template_id: Some(template.clone()),
                    template_sha512: None,
                    vm_id: None,
                    vm_name: None,
                    helpers: vec![avm_storage::RunHelper {
                        name: "server".into(),
                        template_ref: "debian".into(),
                        template_id: Some(template),
                        template_sha512: None,
                        vm_id: None,
                        vm_name: None,
                    }],
                }],
            })
            .unwrap();
        store
            .set_run_state(&run.id, RunState::Running, None)
            .unwrap();
        drop(store);
        env.ctl.create_run_vm(CLI, &run.id, 0, None).unwrap();
        let helper = env.ctl.create_run_vm(CLI, &run.id, 0, Some(0)).unwrap();
        // One more whose row was there, and not yet in the target's: the
        // controller ended in the middle of it.
        let req = CreateVmFromTemplate {
            name: "run-half-made".into(),
            template: "debian".into(),
            vcpus: None,
            memory_mib: None,
            disk_size_bytes: None,
            display: None,
        };
        let for_run = crate::runs::ForRun {
            id: &run.id,
            network: None,
        };
        env.ctl
            .insert_from_template(&mut env.ctl.store(), &req, Some(&for_run))
            .unwrap();
        (run, helper)
    };
    assert_eq!(env.ctl.list_vms(true).unwrap().len(), 3);
    // Nobody else may touch it meanwhile.
    let err = env.ctl.delete_vm(CLI, &helper.id, false).unwrap_err();
    assert!(err.to_string().contains("belongs to test run"), "{err}");
    assert_eq!(
        env.ctl.recover_runs().unwrap(),
        std::slice::from_ref(&run.id)
    );
    assert!(env.ctl.list_vms(true).unwrap().is_empty());
}

#[test]
fn a_windows_helper_is_told_its_address() {
    let env = run_env("hlwin", 0);
    env.windows_template("win");
    let yaml = PAIR.replace("server, template: debian", "server, template: win");
    let (run, _) = run_suite(&env, &yaml, false);
    assert_eq!(run.state, RunState::Passed, "{run:#?}");
    // Once, before the steps, on the helper only.
    let own = commands_by_vm(&env);
    assert_eq!(own.len(), 3, "{own:?}");
    assert_eq!(own[0], own[1], "the helper's set-up, then its step");
    assert_ne!(own[1], own[2]);
    let script = values_of_each(&env)
        .into_iter()
        .filter_map(|mut values| values.remove("script"))
        .find(|s| s.contains("New-NetIPAddress"))
        .expect("the set-up script");
    assert!(script.contains("10.213.77.11"), "{script}");
    assert!(script.contains("10.213.77.10 target"), "{script}");
}

#[test]
fn helpers_are_refused_where_they_cannot_work() {
    let env = run_env("hlno", 0);
    let issues = |yaml: &str| -> Vec<(String, String)> {
        let req = ValidateSuite {
            yaml: Some(yaml.into()),
            ..ValidateSuite::default()
        };
        let check = env.ctl.validate_suite(CLI, &req).unwrap();
        check
            .issues
            .into_iter()
            .map(|i| (i.path, i.message))
            .collect()
    };
    assert_eq!(issues(PAIR), []);
    let gone = issues(&PAIR.replace("server, template: debian", "server, template: gone"));
    assert_eq!(gone[0].0, "helpers[0].template", "{gone:?}");
    // In one of the user's VMs there is no room for more.
    running_user_vm(&env, "mine");
    let req = RunSuite {
        vm: Some("mine".into()),
        ..suite_req(PAIR, false)
    };
    let err = format!("{:?}", env.ctl.submit_run(CLI, &req, None).unwrap_err());
    assert!(
        err.contains("helpers") && err.contains("existing VM"),
        "{err}"
    );
    // What the suite resolved to is there to see.
    let req = ValidateSuite {
        yaml: Some(PAIR.into()),
        ..ValidateSuite::default()
    };
    let check = env.ctl.validate_suite(CLI, &req).unwrap();
    assert_eq!(check.helpers[0].name, "server");
    assert_eq!(check.helpers[0].family, Some(avm_test_spec::Family::Linux));
}

#[test]
fn another_template_takes_a_helper_s_place_too() {
    let env = run_env("hluse", 0);
    env.build_template("other", true);
    let yaml = PAIR.replace("server, template: debian", "server, template: later");
    let req = RunSuite {
        templates: [("later".to_owned(), "other".to_owned())].into(),
        ..suite_req(&yaml, false)
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let run = env.ctl.submit_run(CLI, &req, Some(tx)).unwrap();
    while rx.recv_timeout(Duration::from_secs(60)).is_ok() {}
    let run = env.ctl.show_run(&run.id).unwrap();
    assert_eq!(run.state, RunState::Passed, "{run:#?}");
    assert_eq!(run.targets[0].helpers[0].template, "other");
}

#[test]
fn a_helper_loses_its_power_and_gets_it_back() {
    let env = run_env("hlpow", 0);
    let yaml = "schema: 4
name: power
targets: [{template: debian, name: deb}]
helpers: [{name: server, template: debian}]
steps:
  - {name: cut, on: server, power: cut}
  - {name: alone, run: [ask]}
  - {name: back, on: server, power: restore}
  - {name: again, on: server, run: [serve]}
";
    let (run, _) = run_suite(&env, yaml, false);
    assert_eq!(run.state, RunState::Passed, "{run:#?}");
    let t = &run.targets[0];
    let server = t.helpers[0].vm_name.clone().unwrap();
    let requests = env.backend.requests.lock().unwrap();
    // The same VM at the same place of the network, twice.
    let ports: Vec<_> = requests
        .iter()
        .filter(|r| r.config.name == server)
        .map(|r| r.test_port)
        .collect();
    assert_eq!(ports, [Some(1), Some(1)]);
    let place = requests.iter().position(|r| r.config.name == server);
    let machines = env.backend.machines.lock().unwrap();
    assert!(machines[place.unwrap()].lock().unwrap().power_cut);
    assert_eq!(
        machines
            .iter()
            .filter(|m| m.lock().unwrap().power_cut)
            .count(),
        1
    );
    let audit = env.ctl.audit(200).unwrap();
    assert!(
        audit
            .iter()
            .any(|e| e.action == "vm.force_stop"
                && e.detail.as_deref() == Some("power cut by a test"))
    );
    drop((requests, machines));
    assert!(env.ctl.list_vms(true).unwrap().is_empty());
}

#[test]
fn a_vm_that_does_not_come_back_fails_the_test() {
    let env = run_env("hlgone", 0);
    let yaml = "schema: 4
name: gone
targets: [{template: debian, name: deb}]
steps:
  - {name: cut, power: cut}
  - {name: back, power: restore, timeout_secs: 2}
";
    // The guest answers until its power is cut.
    *env.channel.ssh.lock().unwrap() = vec![Ok(()), Err("no route".into())];
    let (run, _) = run_suite(&env, yaml, false);
    assert_eq!(run.state, RunState::Failed, "{run:#?}");
    let back = &run.targets[0].steps[1];
    assert_eq!(back.result, avm_domain::StepResult::Fail);
    let why = back.message.clone().unwrap();
    assert!(why.contains("not ready again within 2 s"), "{why}");
    assert!(env.ctl.list_vms(true).unwrap().is_empty());
}

#[test]
fn faults_are_refused_where_they_cannot_work() {
    let env = run_env("hlfno", 0);
    running_user_vm(&env, "mine");
    let yaml = "schema: 4
name: no
targets: [{template: debian, name: deb}]
steps: [{power: cut}, {power: restore}]
";
    let req = RunSuite {
        vm: Some("mine".into()),
        ..suite_req(yaml, false)
    };
    let err = format!("{:?}", env.ctl.submit_run(CLI, &req, None).unwrap_err());
    assert!(
        err.contains("steps[0].power") && err.contains("VM of yours"),
        "{err}"
    );
}

#[test]
fn a_windows_helper_joins_again_after_a_power_failure() {
    let env = run_env("hlwpw", 0);
    env.windows_template("win");
    let yaml = "schema: 4
name: power
targets: [{template: debian, name: deb}]
helpers: [{name: server, template: win}]
steps: [{on: server, power: cut}, {on: server, power: restore}]
";
    let (run, _) = run_suite(&env, yaml, false);
    assert_eq!(run.state, RunState::Passed, "{run:#?}");
    // It joins, both write their disks, and it joins once more.
    let vms = commands_by_vm(&env);
    assert_eq!(vms.len(), 4, "{vms:?}");
    let (server, own) = (&vms[0], vms.iter().find(|v| **v != vms[0]).unwrap());
    assert_eq!(vms.iter().filter(|v| *v == server).count(), 3);
    assert_eq!(vms.iter().filter(|v| *v == own).count(), 1);
    assert_eq!(&vms[3], server);
}

#[test]
fn a_vm_that_ends_while_it_starts_again_says_so() {
    let env = run_env("hldie", 0);
    let yaml = "schema: 4
name: dies
targets: [{template: debian, name: deb}]
steps: [{name: cut, power: cut}, {name: back, power: restore}]
";
    *env.channel.ssh.lock().unwrap() = vec![Ok(()), Err("no route".into())];
    let started = Instant::now();
    let (run, _) = std::thread::scope(|s| {
        s.spawn(|| {
            // The template's build, the first start, and the one after.
            let deadline = Instant::now() + Duration::from_secs(30);
            while env.backend.machines.lock().unwrap().len() < 3 {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(20));
            }
            let machine = Arc::clone(&env.backend.machines.lock().unwrap()[2]);
            machine.lock().unwrap().exited = Some("exit code: 1".into());
        });
        run_suite(&env, yaml, false)
    });
    // Not after the ten minutes a step has.
    assert!(started.elapsed() < Duration::from_secs(60));
    assert_eq!(run.state, RunState::Failed, "{run:#?}");
    let why = run.targets[0].steps[1].message.clone().unwrap();
    assert!(why.contains("the VM did not start again"), "{why}");
    assert!(!why.contains("600"), "{why}");
}

#[test]
fn a_vm_that_is_off_has_no_serial_text_left() {
    let env = run_env("hlser", 0);
    // The console says it at every start, so also before the power went.
    *env.backend.disk_serial.lock().unwrap() = Some("login: ".into());
    let yaml = "schema: 4
name: serial
targets: [{template: debian, name: deb}]
steps:
  - {name: on, serial: 'login:'}
  - {name: cut, when: linux, power: cut}
  - {name: off, serial: 'login:'}
";
    let (run, _) = run_suite(&env, yaml, false);
    assert_eq!(run.state, RunState::Error, "{run:#?}");
    let steps = &run.targets[0].steps;
    assert_eq!(steps[0].result, avm_domain::StepResult::Pass);
    let why = steps[2].message.clone().unwrap();
    assert!(
        why.contains("stopped") && why.contains("power: restore"),
        "{why}"
    );
}

#[test]
fn every_vm_has_a_screenshot_of_its_own() {
    let env = run_env("hlshot", 0);
    let yaml = "schema: 4
name: shots
targets: [{template: debian, name: deb}]
helpers: [{name: server, template: debian}]
steps: [{screenshot: desktop}, {on: server, screenshot: desktop}]
";
    let (run, _) = run_suite(&env, yaml, false);
    assert_eq!(run.state, RunState::Passed, "{run:#?}");
    let dir = first_artifacts(&run);
    assert!(dir.join("screenshot-desktop.png").is_file());
    assert!(dir.join("screenshot-server-desktop.png").is_file());
}

#[test]
fn all_uploads_together_keep_to_the_time_of_the_run() {
    let env = run_env("hlupl", 0);
    let project = env._dir.0.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("a"), "a").unwrap();
    // Each is quick enough, both together are not.
    env.channel.exec.lock().unwrap().delay = Duration::from_secs(5);
    let yaml = format!(
        "schema: 4
name: slow
timeout_secs: 10
project: {{path: {:?}}}
targets: [{{template: debian, name: deb}}]
helpers: [{{name: server, template: debian}}]
steps: [{{run: [x]}}]
",
        project.display().to_string()
    );
    let (run, _) = run_suite(&env, &yaml, false);
    assert_eq!(run.state, RunState::Error, "{run:#?}");
    let audit = env.ctl.audit(200).unwrap();
    let done = audit.iter().filter(|e| e.action == "guest.upload" && e.ok);
    assert!(done.count() < 2, "{audit:#?}");
}

#[test]
fn small_vms_fit_where_the_template_s_size_does_not() {
    let env = run_env("hlsize", 0);
    let template = env.ctl.show_template("debian").unwrap().id;
    let config = env.ctl.store().template(&template).unwrap().unwrap().config;
    let one = u64::from(config.memory_mib) << 20;
    // Room for the target's own VM and a small one.
    env.ctl
        .set_setting(CLI, "max_guest_ram", &(one + (512 << 20)).into())
        .unwrap();
    let small = PAIR.replace(
        "server, template: debian",
        "server, template: debian, vcpus: 1, memory_mib: 512",
    );
    let (run, _) = run_suite(&env, &small, false);
    assert_eq!(run.state, RunState::Passed, "{run:#?}");
    let requests = env.backend.requests.lock().unwrap();
    let sizes: Vec<_> = requests
        .iter()
        .filter(|r| r.config.name.starts_with("run-"))
        .map(|r| (r.config.vcpus, r.config.memory_mib))
        .collect();
    assert_eq!(sizes, [(config.vcpus, config.memory_mib), (1, 512)]);
}
