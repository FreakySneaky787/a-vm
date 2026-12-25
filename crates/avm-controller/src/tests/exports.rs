// SPDX-License-Identifier: Apache-2.0

//! `vm.export`: a VM's disk as one file for other programs (ADR-0039).

use super::layers::layer_req;
use super::*;

fn export(vm: &str, path: &Path, format: Option<&str>) -> ExportVm {
    ExportVm {
        vm: vm.into(),
        path: path.to_path_buf(),
        format: format.map(str::to_owned),
    }
}

/// The VM `work` without a template, and a directory for exports.
fn work_env(tag: &str) -> (Env, PathBuf) {
    let env = Env::new(tag);
    env.no_disk_floor();
    env.ctl.create_vm(CLI, &create("work", Some(GIB))).unwrap();
    env.images.calls.lock().unwrap().clear();
    let out = env.user_dir().join("out");
    std::fs::create_dir_all(&out).unwrap();
    (env, out)
}

fn files_in(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect()
}

#[test]
fn a_vm_is_exported_into_one_new_file() {
    let (env, out) = work_env("exp");
    let disk = env.ctl.show_vm("work").unwrap().config.system_disk.unwrap();
    let before = std::fs::read(&disk.path).unwrap();
    for (name, format) in [
        ("a.qcow2", None),
        ("b.VMDK", None),
        ("c.vhdx", Some("vhdx")),
        ("no-ending", Some("vmdk")),
    ] {
        let path = out.join(name);
        let mut percents = Vec::new();
        let done = env
            .ctl
            .export_vm(CLI, &export("work", &path, format), &mut |p| {
                // Held, and under a name of its own, until it is complete.
                assert!(env.ctl.start_vm(CLI, "work").is_err());
                assert!(!path.exists());
                percents.push(p);
                true
            })
            .unwrap();
        assert_eq!((done.vm.as_str(), &done.path), ("work", &path));
        let expected = format.unwrap_or(if name.ends_with("qcow2") {
            "qcow2"
        } else {
            "vmdk"
        });
        assert_eq!(done.format, expected);
        assert_eq!(done.size_bytes, GIB);
        assert_eq!(done.file_bytes, before.len() as u64);
        assert_eq!((done.guest_os, done.vcpus), (GuestOs::Linux, 2));
        assert_eq!(percents, [0.0, 50.0, 100.0]);
        let calls = env.images.calls.lock().unwrap().clone();
        assert_eq!(calls.last().unwrap(), &format!("export {expected}"));
    }
    let mut files = files_in(&out);
    files.sort();
    assert_eq!(files, ["a.qcow2", "b.VMDK", "c.vhdx", "no-ending"]);

    // The VM is as it was, and may be used again.
    assert_eq!(std::fs::read(&disk.path).unwrap(), before);
    env.ctl.start_vm(CLI, "work").unwrap();
    let events = env.ctl.audit(100).unwrap();
    let event = events.iter().find(|e| e.action == "vm.export").unwrap();
    assert!(event.ok && event.target.as_ref().unwrap().starts_with("vm:"));
    assert!(event.detail.as_ref().unwrap().contains("no-ending"));
}

#[test]
fn exports_that_cannot_be_made_are_refused() {
    let (env, out) = work_env("expr");
    env.ctl.create_vm(CLI, &create("bare", None)).unwrap();
    let there = out.join("there.qcow2");
    std::fs::write(&there, "mine").unwrap();
    let own = env.ctl.layout().disks_dir().join("x.qcow2");
    for (vm, path, format, why) in [
        ("work", out.join("a.img"), None, "qcow2, vmdk or vhdx"),
        (
            "work",
            out.join("a.raw"),
            Some("raw"),
            "qcow2, vmdk or vhdx",
        ),
        ("work", out.join("a.vmdk"), Some("vhdx"), "ends in"),
        ("work", PathBuf::from("a.qcow2"), None, "absolute"),
        ("work", there.clone(), None, "already exists"),
        ("work", out.join("no/a.qcow2"), None, "does not exist"),
        ("work", own, None, "A-VM's own data"),
        ("bare", out.join("a.qcow2"), None, "no system disk"),
        ("none", out.join("a.qcow2"), None, "none"),
    ] {
        let e = env
            .ctl
            .export_vm(CLI, &export(vm, &path, format), &mut |_| true)
            .unwrap_err();
        assert!(e.to_string().contains(why), "{e}");
    }
    env.ctl.start_vm(CLI, "work").unwrap();
    let e = env
        .ctl
        .export_vm(
            CLI,
            &export("work", &out.join("a.qcow2"), None),
            &mut |_| true,
        )
        .unwrap_err();
    assert!(matches!(e, ControllerError::InvalidState(_)), "{e}");
    assert_eq!(files_in(&out), ["there.qcow2"]);
    assert_eq!(std::fs::read(&there).unwrap(), b"mine");
}

#[test]
fn a_cancelled_or_failed_export_leaves_no_file() {
    let (env, out) = work_env("expc");
    let req = export("work", &out.join("a.vhdx"), None);
    for stop_at in [0.0, 100.0] {
        let e = env
            .ctl
            .export_vm(CLI, &req, &mut |p| p < stop_at)
            .unwrap_err();
        assert!(e.to_string().contains("export was cancelled"), "{e}");
        assert_eq!(files_in(&out).len(), 0);
    }
    *env.images.fail_call.lock().unwrap() = Some("export");
    let e = env.ctl.export_vm(CLI, &req, &mut |_| true).unwrap_err();
    assert!(e.to_string().contains("no luck"), "{e}");
    assert_eq!(files_in(&out).len(), 0);
    assert_eq!(
        env.audit().last().unwrap(),
        &("vm.export".to_owned(), false)
    );
    // Somebody else's file with the same name appears meanwhile.
    let path = req.path.clone();
    let e = env
        .ctl
        .export_vm(CLI, &req, &mut |p| {
            if p > 60.0 {
                std::fs::write(&path, "mine").unwrap();
            }
            true
        })
        .unwrap_err();
    assert!(e.to_string().contains("already exists"), "{e}");
    assert_eq!(files_in(&out), ["a.vhdx"]);
    assert_eq!(std::fs::read(&req.path).unwrap(), b"mine");
}

#[test]
fn an_agent_exports_into_its_project_only() {
    let (env, out) = work_env("expa");
    let agent = agent_in(&env, &out);
    let outside = env.user_dir().join("a.qcow2");
    let e = env
        .ctl
        .export_vm(&agent, &export("work", &outside, None), &mut |_| true)
        .unwrap_err();
    assert!(matches!(e, ControllerError::NotAllowed(_)), "{e}");
    let inside = out.join("a.qcow2");
    env.ctl
        .export_vm(&agent, &export("work", &inside, None), &mut |_| true)
        .unwrap();
    assert!(inside.is_file() && !outside.exists());
}

/// The room an export needs is that of the VM's disk and of everything
/// under it.
#[test]
fn the_templates_under_a_vm_count_for_the_room() {
    let env = Env::layer_env("expt");
    env.no_disk_floor();
    let t = env.build_layer(&layer_req("two", "deb", &env.script("true\n")));
    assert_eq!(t.state, "ready", "{:?}", t.error);
    let vm = env
        .ctl
        .create_vm_from_template(CLI, &from_template("work", "two", None))
        .unwrap();
    // What they take on the disk: on Linux more than their length.
    let len = |p: &Path| crate::storage::file_bytes(&std::fs::metadata(p).unwrap());
    let deb = env.ctl.show_template("deb").unwrap();
    let all = len(&vm.config.system_disk.unwrap().path) + len(&t.disk_path) + len(&deb.disk_path);
    assert_eq!(env.ctl.export_bytes("work").unwrap(), all);
}
