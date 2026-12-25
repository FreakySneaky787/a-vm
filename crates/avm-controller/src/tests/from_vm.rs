// SPDX-License-Identifier: Apache-2.0

//! Templates made from a VM that was set up by hand (ADR-0038).

use super::layers::assert_failed;
use super::*;

fn from_vm(name: &str, vm: &str) -> CreateTemplate {
    CreateTemplate {
        image: None,
        firmware: None,
        from_vm: Some(vm.into()),
        ..template_req(name, Path::new("unused"))
    }
}

/// `deb` and the stopped VM `work` from it, whose disk was written to.
fn work_env(tag: &str) -> (Env, VmDetail) {
    let env = Env::layer_env(tag);
    env.no_disk_floor();
    let mut req = from_template("work", "deb", Some(30 * GIB));
    req.vcpus = Some(3);
    let vm = env.ctl.create_vm_from_template(CLI, &req).unwrap();
    env.images.calls.lock().unwrap().clear();
    env.images.overlays.lock().unwrap().clear();
    (env, vm)
}

fn disk_of(vm: &VmDetail) -> PathBuf {
    vm.config.system_disk.as_ref().unwrap().path.clone()
}

/// The hook of the next slow disk operation: says that it began, then waits
/// to be let go.
fn hold_copy(env: &Env) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
    let (began, wait_began) = std::sync::mpsc::channel();
    let (go, wait_go) = std::sync::mpsc::channel::<()>();
    *env.images.during.lock().unwrap() = Some(Box::new(move || {
        began.send(()).unwrap();
        let _ = wait_go.recv_timeout(Duration::from_secs(20));
    }));
    (wait_began, go)
}

#[test]
fn a_template_is_made_from_a_vm_that_stays_as_it_is() {
    let (env, vm) = work_env("fvm");
    let deb = env.ctl.show_template("deb").unwrap();
    let before = std::fs::read(disk_of(&vm)).unwrap();
    let access = env.ctl.store().guest_access(&vm.id).unwrap().unwrap();
    env.ctl
        .create_snapshot(CLI, &snap("work", "before"))
        .unwrap();
    env.images.calls.lock().unwrap().clear();

    let t = env.build_layer(&from_vm("mine", "work"));
    assert_eq!(t.state, "ready", "{:?}", t.error);
    assert_eq!(t.parent.as_deref(), Some("deb"));
    assert_eq!((t.setup_sha256.as_ref(), t.kind), (None, "disk"));
    assert_eq!(t.size_bytes, Some(30 * GIB));
    assert_eq!(t.guest_agent, deb.guest_agent);
    assert!(t.source.contains("VM \"work\""), "{}", t.source);

    // Only what differs from the first template is copied, no snapshot.
    let calls = env.images.calls.lock().unwrap().clone();
    let copy = format!("copy on {}", deb.disk_path.display());
    assert!(calls.contains(&copy), "{calls:?}");
    assert!(env.images.overlays.lock().unwrap().is_empty());

    // The build's guest is the VM as cloud-init already set it up.
    let request = env.backend.requests.lock().unwrap().last().unwrap().clone();
    assert_eq!(request.vm_id, t.id);
    assert_eq!(request.config.vcpus, 3);
    let guest = request.config.guest.unwrap();
    let seed = vm.config.guest.as_ref().unwrap().seed_dir.clone().unwrap();
    assert_ne!(guest.seed_dir.as_ref(), Some(&seed));
    let target = env.channel.targets.lock().unwrap().last().unwrap().clone();
    assert_ne!(target.key_path, access.key_path);

    // It is sealed, without the key A-VM uses for the VM; no script ran.
    let public = std::fs::read_to_string(access.key_path.with_extension("pub")).unwrap();
    let key: Vec<&str> = public.split_whitespace().take(2).collect();
    let commands = env.commands();
    let seal = commands.iter().find(|c| c.contains("avm-sealed-")).unwrap();
    assert!(seal.contains(&key.join(" ")), "{seal}");

    // Nothing of the VM's access stays with the template, and the VM still
    // has all of its own.
    let dir = env.ctl.layout().template_dir(&t.id).unwrap();
    for left in ["build_key", "build_key.pub", "build-seed", "guest_key"] {
        assert!(!dir.join(left).exists(), "{left}");
    }
    assert_eq!(std::fs::read(disk_of(&vm)).unwrap(), before);
    assert!(access.key_path.is_file() && seed.is_dir());
    let again = env.ctl.show_vm("work").unwrap();
    assert_eq!(again.config, {
        let mut config = env.ctl.show_vm(&vm.id).unwrap().config;
        config.name = "work".into();
        config
    });
    env.ctl.start_vm(CLI, "work").unwrap();

    // VMs of it start with the VM's settings, and hold their parent.
    let next = env
        .ctl
        .create_vm_from_template(CLI, &from_template("next", "mine", None))
        .unwrap();
    assert_eq!(next.config.vcpus, 3);
    assert!(env.ctl.delete_template(CLI, "deb").is_err());
}

#[test]
fn the_vm_is_held_only_while_it_is_copied() {
    let (env, _) = work_env("fvmh");
    let (began, go) = hold_copy(&env);
    env.channel.exec.lock().unwrap().hang = true;
    let t = env
        .ctl
        .create_template(CLI, &from_vm("mine", "work"))
        .unwrap();
    began.recv_timeout(Duration::from_secs(10)).unwrap();
    let e = env.ctl.start_vm(CLI, "work").unwrap_err();
    assert!(e.to_string().contains("being copied"), "{e}");
    go.send(()).unwrap();

    // The build's guest runs now, and the VM may do so as well.
    let started = Instant::now();
    while env.channel.targets.lock().unwrap().is_empty() {
        assert!(started.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(env.ctl.show_template(&t.id).unwrap().state, "building");
    env.ctl.start_vm(CLI, "work").unwrap();
    env.ctl.stop_and_delete_template(CLI, "mine").unwrap();
    assert!(env.ctl.show_template("mine").is_err());
}

#[test]
fn stopping_the_copy_frees_the_vm() {
    let (env, vm) = work_env("fvms");
    let (began, go) = hold_copy(&env);
    let t = env
        .ctl
        .create_template(CLI, &from_vm("mine", "work"))
        .unwrap();
    began.recv_timeout(Duration::from_secs(10)).unwrap();
    std::thread::scope(|s| {
        let stopping = s.spawn(|| env.ctl.stop_and_delete_template(CLI, "mine"));
        std::thread::sleep(Duration::from_millis(100));
        go.send(()).unwrap();
        stopping.join().unwrap().unwrap();
    });
    assert!(!t.disk_path.exists());
    assert!(
        env.backend
            .requests
            .lock()
            .unwrap()
            .iter()
            .all(|r| r.vm_id != t.id)
    );
    assert!(disk_of(&vm).is_file());
    env.ctl.start_vm(CLI, "work").unwrap();
}

#[test]
fn a_vm_whose_copy_does_not_seal_is_no_template() {
    let (env, vm) = work_env("fvmf");
    *env.channel.seals.lock().unwrap() = false;
    let t = env.build_layer(&from_vm("mine", "work"));
    assert_failed(&env, &t, "could not be sealed");
    assert!(disk_of(&vm).is_file());
    env.ctl.start_vm(CLI, "work").unwrap();
}

#[test]
fn a_windows_vm_s_password_is_not_passed_on() {
    let env = Env::layer_env("fvmw");
    env.no_disk_floor();
    let win = env.windows_template("win");
    let vm = env
        .ctl
        .create_vm_from_template(CLI, &from_template("w", "win", None))
        .unwrap();
    let t = env.build_layer(&from_vm("mine", "w"));
    assert_eq!(t.state, "ready", "{:?}", t.error);
    assert_eq!(t.parent_id, Some(win.id.clone()));
    let sent = values_of_each(&env);
    let nth = |text: &str| {
        let has = |v: &BTreeMap<String, String>| v.values().any(|v| v == text);
        sent.iter().position(has).unwrap()
    };
    let forget = avm_guest::windows_forget_password_script();
    let forget = nth(&avm_guest::windows_powershell_script(forget));
    assert!(forget < nth("shutdown.exe"));
    // The key every VM of the first template has.
    let dir = |id: &str| env.ctl.layout().template_dir(id).unwrap();
    assert_eq!(
        std::fs::read(dir(&t.id).join("guest_key")).unwrap(),
        std::fs::read(dir(&win.id).join("guest_key")).unwrap()
    );
    assert!(disk_of(&vm).is_file());
}

#[test]
fn vms_that_cannot_be_a_template_are_refused() {
    let (env, _) = work_env("fvmr");
    env.ctl.create_vm(CLI, &create("plain", Some(GIB))).unwrap();
    let with = |f: fn(&mut CreateTemplate)| {
        let mut req = from_vm("x", "work");
        f(&mut req);
        req
    };
    let script = env.script("true\n");
    let mut with_setup = from_vm("x", "work");
    with_setup.setup = Some(script);
    for (req, part) in [
        (from_vm("x", "nope"), "nope"),
        (from_vm("x", "plain"), "template"),
        (from_vm("deb", "work"), "already exists"),
        (with(|r| r.from = Some("deb".into())), "from"),
        (with(|r| r.image = Some("/x".into())), "image"),
        (with(|r| r.vcpus = Some(2)), "vcpus"),
        (with(|r| r.disk_size_bytes = Some(GIB)), "disk_size_bytes"),
        (
            with(|r| r.build_timeout_secs = Some(600)),
            "build_timeout_secs",
        ),
        (with(|r| r.offline = true), "offline"),
        (with_setup, "setup"),
    ] {
        let e = env.ctl.create_template(CLI, &req).unwrap_err().to_string();
        assert!(e.contains(part), "{part}: {e}");
    }
    env.ctl.start_vm(CLI, "work").unwrap();
    let e = env
        .ctl
        .create_template(CLI, &from_vm("x", "work"))
        .unwrap_err()
        .to_string();
    assert!(e.contains("running"), "{e}");
    assert_eq!(env.ctl.list_templates().unwrap().len(), 1);
}

#[test]
fn a_vm_on_four_layers_makes_no_fifth() {
    let env = Env::layer_env("fvml");
    let script = env.script("true\n");
    let mut parent = "deb".to_owned();
    for n in 1..=4 {
        let name = format!("l{n}");
        let t = env.build_layer(&super::layers::layer_req(&name, &parent, &script));
        assert_eq!(t.state, "ready", "{:?}", t.error);
        parent = name;
    }
    env.ctl
        .create_vm_from_template(CLI, &from_template("top", "l4", None))
        .unwrap();
    let e = env
        .ctl
        .create_template(CLI, &from_vm("l5", "top"))
        .unwrap_err()
        .to_string();
    assert!(e.contains("at most 4"), "{e}");
}

/// A VM can wait for a restart, for example to finish an update. Under WHPX
/// QEMU ends then, and A-VM has to start it again.
#[test]
fn a_copy_that_restarts_before_it_is_ready_is_started_again() {
    let (env, _) = work_env("fvb");
    *env.backend.relaunches.lock().unwrap() = true;
    *env.backend.layer_reboots.lock().unwrap() = 2;
    let no = || Err("no SSH server answers".to_string());
    *env.channel.ssh.lock().unwrap() = vec![no(), no(), Ok(())];
    let before = env.backend.requests.lock().unwrap().len();
    let t = env.build_layer(&from_vm("mine", "work"));
    assert_eq!(t.state, "ready", "{:?}", t.error);
    let requests = env.backend.requests.lock().unwrap()[before..].to_vec();
    assert_eq!(requests.len(), 3);
    // One guest over three starts: the same disk, port and serial log.
    assert_eq!(requests[2].config, requests[0].config);
    assert_eq!(requests[2].ssh_forward_port, requests[0].ssh_forward_port);
    assert!(!requests[0].append_serial && requests[2].append_serial);
}

#[test]
fn a_copy_that_restarts_all_the_time_is_no_template() {
    let (env, _) = work_env("fvo");
    *env.backend.relaunches.lock().unwrap() = true;
    *env.backend.layer_reboots.lock().unwrap() = 1000;
    *env.channel.ssh.lock().unwrap() = vec![Err("no SSH server answers".into())];
    let t = env.build_layer(&from_vm("mine", "work"));
    assert_failed(&env, &t, "restarted 8 times");
}

/// After a crash of `avmd`, what let it into the VM's copy does not stay.
#[test]
fn an_interrupted_build_leaves_only_its_logs() {
    let (env, _) = work_env("fvk");
    let half = {
        let mut store = env.ctl.store();
        let id = store.new_id().unwrap();
        let dir = env.ctl.layout().template_dir(&id).unwrap();
        store
            .insert_template(&avm_storage::NewTemplate {
                id,
                name: "half".into(),
                guest_os: GuestOs::Linux,
                disk_path: dir.join("base.qcow2"),
                config: avm_domain::VmConfig::with_defaults("half", GuestOs::Linux),
                guest_user: "avm".into(),
                source: "test".into(),
                parent_id: None,
                setup_sha256: None,
            })
            .unwrap();
        dir
    };
    std::fs::create_dir_all(half.join("build-seed")).unwrap();
    std::fs::create_dir_all(half.join("build")).unwrap();
    let files = [
        "build_key",
        "build_key.pub",
        "build-seed/user-data",
        "base.qcow2",
        "build/serial.log",
    ];
    for file in files {
        std::fs::write(half.join(file), "x").unwrap();
    }
    // The build ended just before its template became ready.
    let base = half.join("base.qcow2");
    let mut perms = std::fs::metadata(&base).unwrap().permissions();
    perms.set_readonly(true);
    std::fs::set_permissions(&base, perms).unwrap();
    let (next, _) = Controller::open(
        env.ctl.layout().clone(),
        Box::new(Arc::new(FakeImages::default())),
        Arc::new(FakeBackend::default()),
        Box::new(Arc::new(FakeRuntimes::default())),
        env._dir.0.join("run2"),
    )
    .unwrap();
    next.tidy_unfinished();
    assert_eq!(next.show_template("half").unwrap().state, "failed");
    let left: Vec<_> = files.iter().filter(|f| half.join(f).exists()).collect();
    assert_eq!(left, [&"build/serial.log"]);
    assert!(!half.join("build-seed").exists());
    // The other templates keep their disks.
    assert!(next.show_template("deb").unwrap().disk_path.is_file());
}
