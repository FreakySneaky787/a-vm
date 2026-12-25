// SPDX-License-Identifier: Apache-2.0

//! Templates made from a template and a setup script (ADR-0038).

use super::*;

const SCRIPT: &str = "#!/bin/sh\nsudo apt-get install -y gcc\n";

fn sha256_text(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

pub(super) fn layer_req(name: &str, from: &str, setup: &Path) -> CreateTemplate {
    CreateTemplate {
        image: None,
        firmware: None,
        from: Some(from.into()),
        setup: Some(setup.to_path_buf()),
        ..template_req(name, setup)
    }
}

impl Env {
    /// The template `deb` (3 GiB, BIOS), and guests that turn themselves
    /// off when asked and answer the seal.
    pub(super) fn layer_env(tag: &str) -> Env {
        let env = Env::new(tag);
        let deb = env.build_template("deb", true);
        assert_eq!(deb.state, "ready", "{:?}", deb.error);
        *env.backend.build_seals.lock().unwrap() = None;
        *env.backend.obeys_powerdown.lock().unwrap() = true;
        *env.backend.powers_off.lock().unwrap() = true;
        env.channel.exec.lock().unwrap().code = Some(0);
        env
    }

    /// A ready Windows template without its install, which takes a minute
    /// even with fakes.
    pub(super) fn windows_template(&self, name: &str) -> TemplateView {
        let mut store = self.ctl.store();
        let id = store.new_id().unwrap();
        let dir = self.ctl.layout().template_dir(&id).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("guest_key"), "SECRET of the template").unwrap();
        let disk_path = dir.join("base.qcow2");
        std::fs::write(&disk_path, "base").unwrap();
        let mut config = avm_domain::VmConfig::with_defaults(name, GuestOs::Windows11);
        config.firmware = Firmware::Uefi;
        store
            .insert_template(&avm_storage::NewTemplate {
                id: id.clone(),
                name: name.into(),
                guest_os: GuestOs::Windows11,
                disk_path,
                config,
                guest_user: "avm".into(),
                source: "test".into(),
                parent_id: None,
                setup_sha256: None,
            })
            .unwrap();
        store
            .mark_template_ready(
                &id,
                &"a".repeat(128),
                64 * GIB,
                Some(FAKE_WINDOWS_HOST_KEY),
                GuestAgentSource::None,
            )
            .unwrap();
        drop(store);
        self.ctl.show_template(name).unwrap()
    }

    pub(super) fn script(&self, text: &str) -> PathBuf {
        let path = self.user_dir().join("setup.sh");
        std::fs::write(&path, text).unwrap();
        path
    }

    pub(super) fn build_layer(&self, req: &CreateTemplate) -> TemplateView {
        let t = self.ctl.create_template(CLI, req).unwrap();
        assert_eq!(t.state, "building");
        self.ctl.wait_for_template_builds();
        self.ctl.show_template(&req.name).unwrap()
    }

    /// All words of the commands sent to guests, one string per command.
    pub(super) fn commands(&self) -> Vec<String> {
        let spawned = self.channel.spawned.lock().unwrap();
        spawned.iter().map(|c| c.args.join(" ")).collect()
    }
}

#[test]
fn a_template_is_made_from_a_template_and_a_script() {
    let env = Env::layer_env("lay");
    let deb = env.ctl.show_template("deb").unwrap();
    env.channel.exec.lock().unwrap().stdout = b"Setting up gcc\n".to_vec();
    let req = CreateTemplate {
        vcpus: Some(4),
        memory_mib: Some(4096),
        ..layer_req("deb-gcc", "deb", &env.script(SCRIPT))
    };
    let t = env.build_layer(&req);
    assert_eq!(t.state, "ready", "{:?}", t.error);
    assert_eq!(t.parent_id.as_deref(), Some(deb.id.as_str()));
    assert_eq!(t.parent.as_deref(), Some("deb"));
    assert_eq!(t.setup_sha256, Some(sha256_text(SCRIPT.as_bytes())));
    assert_eq!((t.kind, t.firmware), ("disk", Firmware::Bios));
    assert_eq!(t.guest_agent, deb.guest_agent);
    // Room for tools: a cloud image has only 3 GiB.
    assert_eq!(t.size_bytes, Some(20 * GIB));
    assert_eq!(t.disk_sha512.as_ref().map(String::len), Some(128));
    assert!(t.source.contains("template \"deb\""), "{}", t.source);
    assert!(t.source.contains("\"setup.sh\""), "{}", t.source);

    // The new disk lies on the parent's, which is not written.
    let overlays = env.images.overlays.lock().unwrap().clone();
    assert_eq!(overlays, [(deb.disk_path.clone(), t.disk_path.clone())]);
    let read_only = |p: &Path| std::fs::metadata(p).unwrap().permissions().readonly();
    assert!(read_only(&t.disk_path) && read_only(&deb.disk_path));

    let request = env.backend.requests.lock().unwrap().last().unwrap().clone();
    let dir = env.ctl.layout().template_dir(&t.id).unwrap();
    assert_eq!(
        (request.vm_id.as_str(), &request.vm_dir),
        (t.id.as_str(), &dir.join("build"))
    );
    assert_eq!((request.config.vcpus, request.config.memory_mib), (4, 4096));
    assert!(request.ssh_forward_port.is_some() && !request.restrict_network);

    // The script first, then the seal, which names the build's own key.
    let commands = env.commands();
    let script = commands.iter().position(|c| c.contains("apt-get install"));
    let seal = commands.iter().position(|c| c.contains("avm-sealed-"));
    assert!(script.unwrap() < seal.unwrap(), "{commands:#?}");
    let key = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI1";
    assert!(commands[seal.unwrap()].contains(key), "{commands:#?}");
    assert!(!commands[seal.unwrap()].contains(&format!("{key} ")));

    // Nothing of the build's credentials stays; what the script said does.
    for gone in ["build-seed", "build_key", "build_key.pub", "known_hosts"] {
        assert!(!dir.join(gone).exists(), "{gone}");
    }
    let log = std::fs::read_to_string(dir.join("build/setup.log")).unwrap();
    assert_eq!(log, "Setting up gcc\n");
    let audit = format!("{:?}", env.ctl.audit(100).unwrap());
    assert!(!audit.contains("apt-get"), "{audit}");

    // Its VMs lie on it and take its resources.
    let vm = env
        .ctl
        .create_vm_from_template(CLI, &from_template("v", "deb-gcc", None))
        .unwrap();
    assert_eq!((vm.config.vcpus, vm.config.memory_mib), (4, 4096));
    let base = env
        .images
        .overlays
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .0
        .clone();
    assert_eq!(base, t.disk_path);
}

#[test]
fn a_problem_report_names_no_other_template() {
    let env = Env::layer_env("layq");
    let t = env.build_layer(&layer_req("tools", "deb", &env.script(SCRIPT)));
    assert_eq!(t.state, "ready", "{:?}", t.error);
    let report = |template: &str| {
        let req = ReportRequest {
            template: Some(template.into()),
            ..ReportRequest::default()
        };
        let text = env.ctl.problem_report(CLI, &req, ReportHost::default());
        text.unwrap().text
    };
    let text = report("tools");
    assert!(
        text.contains("made from another template with a setup script"),
        "{text}"
    );
    assert!(text.contains("templates from it: 0"), "{text}");
    assert!(!text.contains("setup.sh"), "{text}");
    let text = report("deb");
    assert!(text.contains("templates from it: 1"), "{text}");
    assert!(!text.contains("made from another"), "{text}");
}

#[test]
fn a_parent_stays_as_long_as_its_layers() {
    let env = Env::layer_env("layp");
    let script = env.script(SCRIPT);
    env.build_layer(&layer_req("one", "deb", &script));
    assert_eq!(env.ctl.show_template("deb").unwrap().children, ["one"]);
    let err = env.ctl.delete_template(CLI, "deb").unwrap_err();
    assert!(matches!(err, ControllerError::Conflict(_)), "{err}");
    assert!(err.to_string().contains("\"one\""), "{err}");
    env.ctl.delete_template(CLI, "one").unwrap();
    env.ctl.delete_template(CLI, "deb").unwrap();
}

#[test]
fn at_most_four_layers_lie_on_a_template() {
    let env = Env::layer_env("layd");
    let script = env.script(SCRIPT);
    let mut parent = "deb".to_owned();
    for i in 1..=4 {
        let name = format!("l{i}");
        let t = env.build_layer(&layer_req(&name, &parent, &script));
        assert_eq!(t.state, "ready", "{name}: {:?}", t.error);
        parent = name;
    }
    let err = env
        .ctl
        .create_template(CLI, &layer_req("l5", &parent, &script))
        .unwrap_err()
        .to_string();
    assert!(err.contains("at most 4"), "{err}");
}

/// What a failed build leaves: the reason, no disk and no credentials.
pub(super) fn assert_failed(env: &Env, t: &TemplateView, why: &str) {
    assert_eq!(t.state, "failed");
    let error = t.error.as_deref().unwrap();
    assert!(error.contains(why), "{error}");
    let dir = env.ctl.layout().template_dir(&t.id).unwrap();
    for gone in ["base.qcow2", "build-seed", "build_key", "build_key.pub"] {
        assert!(!dir.join(gone).exists(), "{gone}");
    }
    assert!(
        env.backend.last_machine().lock().unwrap().exited.is_some(),
        "the build's guest still runs"
    );
}

#[test]
fn a_failing_script_fails_the_build_with_the_end_of_its_output() {
    let env = Env::layer_env("layf");
    {
        let mut exec = env.channel.exec.lock().unwrap();
        exec.stdout = b"\x1b[31mReading package lists\x1b[0m\n".to_vec();
        exec.stderr = b"E: Unable to locate package gcx\n".to_vec();
        exec.code = Some(100);
    }
    let t = env.build_layer(&layer_req("bad", "deb", &env.script(SCRIPT)));
    assert_failed(&env, &t, "exit code 100");
    let error = t.error.unwrap();
    assert!(error.contains("Unable to locate package gcx"), "{error}");
    assert!(!error.contains('\u{1b}'), "{error:?}");
    // A problem report leaves out what the guest printed.
    let shown = avm_domain::report::without_guest_output(&error);
    assert!(!shown.contains("gcx"), "{shown}");
    // Nothing was sealed.
    assert!(!env.commands().iter().any(|c| c.contains("avm-sealed-")));
    // The audit log never has what a guest printed.
    let audit = env.ctl.audit(1).unwrap().remove(0);
    assert_eq!((audit.action.as_str(), audit.ok), ("template.build", false));
    let detail = audit.detail.unwrap();
    assert!(detail.contains("exit code 100"), "{detail}");
    assert!(
        !detail.contains("Reading") && !detail.contains("gcx"),
        "{detail}"
    );
}

#[test]
fn a_script_that_restarts_the_guest_is_told_apart() {
    // How `ssh` ends then: 255, on Windows hosts -1.
    for (tag, code) in [("layr1", 255), ("layr2", -1)] {
        let env = Env::layer_env(tag);
        {
            let mut exec = env.channel.exec.lock().unwrap();
            exec.stderr = b"Connection to 127.0.0.1 closed by remote host.\r\n".to_vec();
            exec.code = Some(code);
        }
        let t = env.build_layer(&layer_req("bad", "deb", &env.script(SCRIPT)));
        assert_failed(&env, &t, "must not restart");
    }
    // A script may end with 255 itself.
    let env = Env::layer_env("layr3");
    env.channel.exec.lock().unwrap().code = Some(255);
    let t = env.build_layer(&layer_req("bad", "deb", &env.script(SCRIPT)));
    assert_failed(&env, &t, "exit code 255");
}

#[test]
fn a_guest_that_does_not_seal_is_no_template() {
    let env = Env::layer_env("lays");
    *env.channel.seals.lock().unwrap() = false;
    let t = env.build_layer(&layer_req("bad", "deb", &env.script(SCRIPT)));
    assert_failed(&env, &t, "could not be sealed");
}

#[test]
fn a_guest_that_dies_at_its_shutdown_is_no_template() {
    let env = Env::layer_env("laye");
    *env.backend.dies.lock().unwrap() = true;
    let t = env.build_layer(&layer_req("bad", "deb", &env.script(SCRIPT)));
    assert_failed(&env, &t, "without turning itself off");
}

#[test]
fn much_output_does_not_slow_the_build_down() {
    let env = Env::layer_env("layo");
    {
        let mut exec = env.channel.exec.lock().unwrap();
        exec.stdout = "Compiling\n".repeat(400).into_bytes();
        exec.piece = 1;
    }
    let started = Instant::now();
    let t = env.build_layer(&layer_req("tools", "deb", &env.script(SCRIPT)));
    assert_eq!(t.state, "ready", "{:?}", t.error);
    let took = started.elapsed();
    assert!(took < Duration::from_secs(5), "{took:?}");
}

#[test]
fn a_script_that_takes_too_long_is_ended() {
    let env = Env::layer_env("layt");
    env.channel.exec.lock().unwrap().hang = true;
    let req = CreateTemplate {
        build_timeout_secs: Some(1),
        ..layer_req("slow", "deb", &env.script(SCRIPT))
    };
    let t = env.build_layer(&req);
    assert_failed(&env, &t, "did not end within 1 s");
}

#[test]
fn a_build_from_a_template_can_be_stopped() {
    let env = Env::layer_env("layc");
    env.channel.exec.lock().unwrap().hang = true;
    let req = layer_req("slow", "deb", &env.script(SCRIPT));
    let t = env.ctl.create_template(CLI, &req).unwrap();
    let started = Instant::now();
    while !env.commands().iter().any(|c| c.contains("apt-get install")) {
        assert!(started.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(5));
    }
    env.ctl.stop_and_delete_template(CLI, "slow").unwrap();
    assert!(env.backend.last_machine().lock().unwrap().killed);
    assert!(!env.ctl.layout().template_dir(&t.id).unwrap().exists());
    assert!(env.ctl.show_template("deb").unwrap().children.is_empty());
}

#[test]
fn a_guest_that_never_answers_fails_the_build() {
    let env = Env::layer_env("layn");
    // The guest ended by itself, so nothing will answer any more.
    *env.channel.ssh.lock().unwrap() = vec![Err("no SSH server answers".into())];
    let req = layer_req("dead", "deb", &env.script(SCRIPT));
    env.ctl.create_template(CLI, &req).unwrap();
    let started = Instant::now();
    while env.channel.targets.lock().unwrap().is_empty() {
        assert!(started.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(5));
    }
    env.backend.last_machine().lock().unwrap().exited = Some("exit code: 1".into());
    env.ctl.wait_for_template_builds();
    let t = env.ctl.show_template("dead").unwrap();
    assert_failed(&env, &t, "no SSH server answers");
}

#[test]
fn scripts_from_windows_run_in_a_linux_guest() {
    let env = Env::layer_env("layw");
    let bytes = "\u{feff}#!/bin/sh\r\necho one\r\necho two\r\n";
    let t = env.build_layer(&layer_req("crlf", "deb", &env.script(bytes)));
    assert_eq!(t.state, "ready", "{:?}", t.error);
    // The checksum is the file's, the script has Linux line ends.
    assert_eq!(t.setup_sha256, Some(sha256_text(bytes.as_bytes())));
    let commands = env.commands();
    let run = commands.iter().find(|c| c.contains("echo one")).unwrap();
    assert!(run.contains("#!/bin/sh\necho one\necho two\n"), "{run:?}");
    assert!(!run.contains('\u{feff}') && !run.contains('\r'), "{run:?}");
}

#[test]
fn a_windows_template_passes_its_keys_on() {
    let env = Env::layer_env("laywin");
    let win = env.windows_template("win");
    let script = env.user_dir().join("tools.ps1");
    std::fs::write(&script, "choco install git\r\n").unwrap();
    let t = env.build_layer(&layer_req("win-git", "win", &script));
    assert_eq!(t.state, "ready", "{:?}", t.error);
    assert_eq!(t.guest_os, GuestOs::Windows11);
    assert_eq!(t.size_bytes, win.size_bytes);
    let dir = |id: &str| env.ctl.layout().template_dir(id).unwrap();
    assert_eq!(
        std::fs::read(dir(&t.id).join("guest_key")).unwrap(),
        std::fs::read(dir(&win.id).join("guest_key")).unwrap()
    );
    let vm = env
        .ctl
        .create_vm_from_template(CLI, &from_template("w", "win-git", None))
        .unwrap();
    let access = env.ctl.store().guest_access(&vm.id).unwrap().unwrap();
    assert_eq!(access.host_public_key, FAKE_WINDOWS_HOST_KEY);
    // The build's firmware variables are not the template's.
    let request = env.backend.requests.lock().unwrap().last().unwrap().clone();
    assert!(request.setup_volume.is_none());
}

#[test]
fn requests_for_layers_are_checked() {
    let env = Env::layer_env("layr");
    let script = env.script(SCRIPT);
    let ok = layer_req("x", "deb", &script);
    let long = env.user_dir().join("long.sh");
    std::fs::write(&long, "a".repeat(29 << 10)).unwrap();
    let quotes = env.user_dir().join("quotes.sh");
    std::fs::write(&quotes, "'".repeat(10 << 10)).unwrap();
    let empty = env.user_dir().join("empty.sh");
    std::fs::write(&empty, " \r\n").unwrap();
    let binary = env.user_dir().join("binary.sh");
    std::fs::write(&binary, [0x7f, b'E', b'L', b'F', 0xff]).unwrap();
    let with = |f: fn(&mut CreateTemplate)| {
        let mut req = ok.clone();
        f(&mut req);
        req
    };
    let cases = [
        (with(|r| r.setup = None), "setup"),
        (with(|r| r.from = None), "from"),
        (with(|r| r.image = r.setup.clone()), "image"),
        (with(|r| r.iso = r.setup.clone()), "iso"),
        (with(|r| r.firmware = Some(Firmware::Uefi)), "firmware"),
        (with(|r| r.user = Some("me".into())), "user"),
        (with(|r| r.login_user = Some("me".into())), "login_user"),
        (
            with(|r| r.shell = Some(ExecShell::Powershell)),
            "powershell",
        ),
        (with(|r| r.disk_size_bytes = Some(GIB)), "3 GiB"),
        (with(|r| r.vcpus = Some(0)), "invalid"),
        (with(|r| r.from = Some("nope".into())), "nope"),
        (with(|r| r.name = "deb".into()), "already exists"),
        (layer_req("x", "deb", &long), "28 KiB"),
        (layer_req("x", "deb", &quotes), "28 KiB"),
        (layer_req("x", "deb", &empty), "empty"),
        (layer_req("x", "deb", &binary), "UTF-8"),
        (layer_req("x", "deb", Path::new("setup.sh")), "absolute"),
        (
            layer_req("x", "deb", &env.user_dir().join("no.sh")),
            "no.sh",
        ),
    ];
    for (req, part) in cases {
        let err = env.ctl.create_template(CLI, &req).unwrap_err().to_string();
        assert!(err.contains(part), "{part}: {err}");
    }
    // These belong to a template from a template.
    let image = script.clone();
    for (req, part) in [
        (
            CreateTemplate {
                vcpus: Some(2),
                ..template_req("y", &image)
            },
            "vcpus",
        ),
        (
            CreateTemplate {
                shell: Some(ExecShell::Sh),
                ..template_req("y", &image)
            },
            "shell",
        ),
    ] {
        let err = env.ctl.create_template(CLI, &req).unwrap_err().to_string();
        assert!(err.contains(part) && err.contains("from"), "{err}");
    }
    assert_eq!(env.ctl.list_templates().unwrap().len(), 1);

    // An ISO template has no disk to build on.
    let iso = env.iso_template(None);
    let err = env
        .ctl
        .create_template(CLI, &layer_req("z", &iso.name, &script))
        .unwrap_err()
        .to_string();
    assert!(err.contains("ISO template"), "{err}");
    // Neither has one that failed.
    env.build_template("half", false);
    let err = env
        .ctl
        .create_template(CLI, &layer_req("z", "half", &script))
        .unwrap_err()
        .to_string();
    assert!(err.contains("not ready"), "{err}");
}

#[test]
fn an_agent_s_script_comes_from_its_project() {
    let env = Env::layer_env("laya");
    let project = env.user_dir().join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let agent = agent_in(&env, &project);
    let outside = layer_req("x", "deb", &env.script(SCRIPT));
    let err = env.ctl.create_template(&agent, &outside).unwrap_err();
    assert!(matches!(err, ControllerError::NotAllowed(_)), "{err:?}");
    let inside = project.join("setup.sh");
    std::fs::write(&inside, SCRIPT).unwrap();
    env.ctl
        .create_template(&agent, &layer_req("x", "deb", &inside))
        .unwrap();
    env.ctl.wait_for_template_builds();
    assert_eq!(env.ctl.show_template("x").unwrap().state, "ready");
}
