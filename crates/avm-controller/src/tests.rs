// SPDX-License-Identifier: Apache-2.0

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use avm_domain::units::GIB;
use avm_domain::{
    BootDevice, ClientKind, DiskBus, GuestAgentSource, GuestOs, RunState, StepResult, TargetState,
    VmState,
};
use avm_storage::Store;

use super::*;

mod cuts;
mod exports;
mod find;
mod from_vm;
mod helpers;
mod layers;
mod login;
mod results;
mod screen;
mod suite_screen;

/// Records calls and writes a small file instead of running `qemu-img`.
#[derive(Default)]
struct FakeImages {
    calls: Mutex<Vec<String>>,
    fail: Mutex<Option<String>>,
    /// The call (by its first word) that fails, once.
    fail_call: Mutex<Option<&'static str>>,
    /// The snapshots inside each image: tag and content.
    tags: Mutex<Vec<(PathBuf, String, String)>>,
    /// The overlays made: base and overlay.
    overlays: Mutex<Vec<(PathBuf, PathBuf)>>,
    /// So many more overlays can be made.
    overlays_left: Mutex<Option<u32>>,
    /// Runs once in the middle of the next slow call.
    during: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl FakeImages {
    /// Records a snapshot or copy call; fails or runs `during` if asked to.
    fn slow(&self, call: &str) -> std::result::Result<(), String> {
        self.calls.lock().unwrap().push(call.to_owned());
        let hook = self.during.lock().unwrap().take();
        if let Some(hook) = hook {
            hook();
        }
        let mut fail = self.fail_call.lock().unwrap();
        if fail.is_some_and(|f| call.split(' ').next() == Some(f)) {
            *fail = None;
            return Err(format!("{call}: no luck"));
        }
        Ok(())
    }
}

impl DiskImages for Arc<FakeImages> {
    fn create(&self, path: &Path, size_bytes: u64) -> std::result::Result<(), String> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("create {size_bytes}"));
        if let Some(e) = self.fail.lock().unwrap().clone() {
            return Err(e);
        }
        assert!(!path.exists(), "create must not overwrite");
        // What `inspect` reports for it.
        std::fs::write(
            path,
            format!(r#"{{"format": "qcow2", "virtual-size": {size_bytes}}}"#),
        )
        .map_err(|e| e.to_string())
    }

    fn resize(&self, path: &Path, size_bytes: u64) -> std::result::Result<(), String> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("resize {size_bytes}"));
        if let Some(e) = self.fail.lock().unwrap().clone() {
            return Err(e);
        }
        assert!(path.exists());
        Ok(())
    }

    /// The fake "image" files hold the `qemu-img info` JSON to report.
    fn inspect(&self, path: &Path) -> std::result::Result<ImageInfo, String> {
        self.calls.lock().unwrap().push("inspect".into());
        let json = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        avm_qemu::parse_image_info(&json)
    }

    fn convert(
        &self,
        source: &Path,
        format: &str,
        target: &Path,
    ) -> std::result::Result<(), String> {
        self.calls.lock().unwrap().push(format!("convert {format}"));
        if let Some(hook) = self.during.lock().unwrap().take() {
            hook();
        }
        if let Some(e) = self.fail.lock().unwrap().clone() {
            return Err(e);
        }
        assert!(!target.exists(), "convert must not overwrite");
        std::fs::copy(source, target)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    fn create_overlay(
        &self,
        base: &Path,
        target: &Path,
        size_bytes: u64,
    ) -> std::result::Result<(), String> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("overlay {size_bytes}"));
        if let Some(e) = self.fail.lock().unwrap().clone() {
            return Err(e);
        }
        if let Some(left) = self.overlays_left.lock().unwrap().as_mut() {
            *left = left.checked_sub(1).ok_or("no space left")?;
        }
        assert!(base.is_file() && !target.exists());
        self.overlays
            .lock()
            .unwrap()
            .push((base.to_path_buf(), target.to_path_buf()));
        // What `inspect` reports for it.
        let info = serde_json::json!({
            "format": "qcow2",
            "virtual-size": size_bytes,
            "backing-filename": base,
        });
        std::fs::write(target, info.to_string()).map_err(|e| e.to_string())
    }

    fn snapshot_tags(&self, path: &Path) -> std::result::Result<Vec<String>, String> {
        std::fs::metadata(path).map_err(|e| e.to_string())?;
        self.slow("tags")?;
        let tags = self.tags.lock().unwrap();
        Ok(tags
            .iter()
            .filter(|(p, _, _)| p == path)
            .map(|(_, tag, _)| tag.clone())
            .collect())
    }

    fn snapshot_create(&self, path: &Path, tag: &str) -> std::result::Result<(), String> {
        self.slow("snap-create")?;
        let content = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        self.tags
            .lock()
            .unwrap()
            .push((path.into(), tag.into(), content));
        Ok(())
    }

    fn snapshot_apply(&self, path: &Path, tag: &str) -> std::result::Result<(), String> {
        self.slow("snap-apply")?;
        let tags = self.tags.lock().unwrap();
        let (_, _, content) = tags
            .iter()
            .find(|(p, t, _)| p == path && t == tag)
            .ok_or("no such snapshot")?;
        std::fs::write(path, content).map_err(|e| e.to_string())
    }

    fn snapshot_delete(&self, path: &Path, tag: &str) -> std::result::Result<(), String> {
        self.slow("snap-delete")?;
        let mut tags = self.tags.lock().unwrap();
        let before = tags.len();
        tags.retain(|(p, t, _)| !(p == path && t == tag));
        if tags.len() == before {
            return Err("no such snapshot".into());
        }
        Ok(())
    }

    fn copy(
        &self,
        source: &Path,
        base: Option<&Path>,
        target: &Path,
        progress: &mut dyn FnMut(f64) -> bool,
    ) -> std::result::Result<(), String> {
        let on = base.map_or("nothing".to_owned(), |b| b.display().to_string());
        assert!(!target.exists(), "copy must not overwrite");
        std::fs::copy(source, target).map_err(|e| e.to_string())?;
        let result = self.slow(&format!("copy on {on}")).and_then(|()| {
            if [0.0, 50.0, 100.0].into_iter().all(progress) {
                Ok(())
            } else {
                Err(avm_qemu::image::COPY_CANCELLED.into())
            }
        });
        if result.is_err() {
            std::fs::remove_file(target).map_err(|e| e.to_string())?;
        }
        result
    }

    fn export(
        &self,
        source: &Path,
        format: &str,
        target: &Path,
        progress: &mut dyn FnMut(f64) -> bool,
    ) -> std::result::Result<(), String> {
        self.slow(&format!("export {format}"))?;
        assert!(!target.exists(), "an export must not overwrite");
        std::fs::copy(source, target).map_err(|e| e.to_string())?;
        if [0.0, 50.0, 100.0].into_iter().all(progress) {
            return Ok(());
        }
        std::fs::remove_file(target).map_err(|e| e.to_string())?;
        Err(avm_qemu::image::COPY_CANCELLED.into())
    }
}

/// A guest channel whose answers the test scripts: `ssh` results are used
/// in order, the last one repeats.
#[derive(Default)]
struct FakeChannel {
    /// What `spawn` runs.
    exec: Mutex<FakeExec>,
    spawned: Mutex<Vec<avm_guest::GuestCommand>>,
    agent: Mutex<Option<String>>,
    ssh: Mutex<Vec<std::result::Result<(), String>>>,
    targets: Mutex<Vec<GuestTarget>>,
    agent_calls: Mutex<Vec<PathBuf>>,
    /// What a transfer wrote to the session's input.
    input: SharedBuf,
    /// Sessions running now, and the most that ran at once.
    running: Arc<(AtomicU32, AtomicU32)>,
    /// Whether the guest of a layer's build reports its seal (ADR-0038).
    seals: Seals,
    /// Uploads succeed, whatever `exec` says.
    uploads_pass: Mutex<bool>,
}

/// `true` unless a test says otherwise.
struct Seals(Mutex<bool>);

impl Default for Seals {
    fn default() -> Seals {
        Seals(Mutex::new(true))
    }
}

impl std::ops::Deref for Seals {
    type Target = Mutex<bool>;
    fn deref(&self) -> &Mutex<bool> {
        &self.0
    }
}

/// A byte buffer that a fake session's input writes into.
#[derive(Clone, Default)]
struct SharedBuf(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for SharedBuf {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[derive(Clone, Default)]
struct FakeExec {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    code: Option<i32>,
    /// Never ends by itself; output stays open until killed.
    hang: bool,
    /// Ends only after this long.
    delay: Duration,
    /// The output comes in pieces of this many bytes; 0: at once.
    piece: usize,
    /// Ends once this says so, with its exit code.
    ends: Option<Arc<dyn Fn() -> Option<i32> + Send + Sync>>,
}

/// Set once the fake session is killed.
type Killed = Arc<(Mutex<bool>, std::sync::Condvar)>;

/// Yields `data`, then (if `hang`) blocks until killed.
struct FakePipe {
    data: std::io::Cursor<Vec<u8>>,
    piece: usize,
    hang: bool,
    killed: Killed,
}

impl std::io::Read for FakePipe {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let most = match self.piece {
            0 => buf.len(),
            piece => piece.min(buf.len()),
        };
        let n = self.data.read(&mut buf[..most])?;
        if n > 0 || !self.hang {
            return Ok(n);
        }
        let (lock, cvar) = &*self.killed;
        let mut killed = lock.lock().unwrap();
        while !*killed {
            killed = cvar.wait(killed).unwrap();
        }
        Ok(0)
    }
}

struct FakeProcess {
    exec: FakeExec,
    killed: Killed,
    input: SharedBuf,
    started: std::time::Instant,
    running: Arc<(AtomicU32, AtomicU32)>,
    ended: bool,
}

impl FakeProcess {
    fn end(&mut self) {
        if !std::mem::replace(&mut self.ended, true) {
            self.running.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

impl Drop for FakeProcess {
    fn drop(&mut self) {
        self.end();
    }
}

impl GuestProcess for FakeProcess {
    fn take_output(&mut self) -> (Box<dyn std::io::Read + Send>, Box<dyn std::io::Read + Send>) {
        let pipe = |data: &Vec<u8>| -> Box<dyn std::io::Read + Send> {
            Box::new(FakePipe {
                data: std::io::Cursor::new(data.clone()),
                piece: self.exec.piece,
                hang: self.exec.hang,
                killed: Arc::clone(&self.killed),
            })
        };
        (pipe(&self.exec.stdout), pipe(&self.exec.stderr))
    }

    fn take_input(&mut self) -> Option<Box<dyn std::io::Write + Send>> {
        Some(Box::new(self.input.clone()))
    }

    fn try_wait(&mut self) -> std::result::Result<Option<Option<i32>>, String> {
        if *self.killed.0.lock().unwrap() {
            self.end();
            return Ok(Some(None));
        }
        if self.exec.hang || self.started.elapsed() < self.exec.delay {
            return Ok(None);
        }
        if let Some(ends) = &self.exec.ends {
            let code = ends();
            if code.is_some() {
                self.end();
            }
            return Ok(code.map(Some));
        }
        self.end();
        Ok(Some(self.exec.code))
    }

    fn kill(&mut self) {
        *self.killed.0.lock().unwrap() = true;
        self.killed.1.notify_all();
    }
}

impl GuestChannel for Arc<FakeChannel> {
    fn spawn(
        &self,
        _target: &GuestTarget,
        command: &avm_guest::GuestCommand,
    ) -> std::result::Result<Box<dyn GuestProcess>, String> {
        self.spawned.lock().unwrap().push(command.clone());
        let now = self.running.0.fetch_add(1, Ordering::SeqCst) + 1;
        self.running.1.fetch_max(now, Ordering::SeqCst);
        // A layer's build asks for two things besides its script.
        let marker = command.args.iter().find(|a| a.starts_with("avm-sealed-"));
        let exec = if let Some(marker) = marker {
            let sealed = *self.seals.lock().unwrap();
            FakeExec {
                stdout: if sealed {
                    format!("{marker}\n")
                } else {
                    String::new()
                }
                .into_bytes(),
                code: Some(if sealed { 0 } else { 1 }),
                ..FakeExec::default()
            }
        } else if command.args.iter().any(|a| a.contains("cloud-init status")) {
            FakeExec {
                code: Some(2),
                ..FakeExec::default()
            }
        } else if *self.uploads_pass.lock().unwrap()
            && command.args.iter().any(|a| a.contains("tar -x"))
        {
            FakeExec {
                code: Some(0),
                ..FakeExec::default()
            }
        } else {
            self.exec.lock().unwrap().clone()
        };
        Ok(Box::new(FakeProcess {
            exec,
            killed: Arc::default(),
            input: self.input.clone(),
            started: std::time::Instant::now(),
            running: Arc::clone(&self.running),
            ended: false,
        }))
    }

    fn host_tools(&self) -> std::result::Result<String, String> {
        Ok("fake OpenSSH".into())
    }

    fn agent_sync(&self, socket: &Path, _timeout: Duration) -> std::result::Result<(), String> {
        self.agent_calls.lock().unwrap().push(socket.to_path_buf());
        match self.agent.lock().unwrap().clone() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn ssh_check(
        &self,
        target: &GuestTarget,
        _timeout: Duration,
    ) -> std::result::Result<(), String> {
        self.targets.lock().unwrap().push(target.clone());
        let mut results = self.ssh.lock().unwrap();
        match results.len() {
            0 => Ok(()),
            1 => results[0].clone(),
            _ => results.remove(0),
        }
    }
}

/// Writes fake keys; the "private key" is recognizable so tests can check
/// where it goes.
#[derive(Default)]
struct FakeKeyGen {
    count: Mutex<u32>,
    fail: Mutex<bool>,
}

impl KeyGen for Arc<FakeKeyGen> {
    fn generate(&self, path: &Path, comment: &str) -> std::result::Result<KeyPair, String> {
        if *self.fail.lock().unwrap() {
            return Err("ssh-keygen was not found".into());
        }
        assert!(!path.exists(), "keys are never overwritten");
        let mut n = self.count.lock().unwrap();
        *n += 1;
        let private_key = format!(
            "-----BEGIN OPENSSH PRIVATE KEY-----\nSECRET{n}\n-----END OPENSSH PRIVATE KEY-----\n"
        );
        let public_key = format!("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI{n} {comment}");
        std::fs::write(path, &private_key).map_err(|e| e.to_string())?;
        let mut public = path.as_os_str().to_owned();
        public.push(".pub");
        std::fs::write(PathBuf::from(public), &public_key).map_err(|e| e.to_string())?;
        Ok(KeyPair {
            private_key,
            public_key,
        })
    }
}

/// Runtimes without QEMU: `good` maps the directories that pass their
/// check to their version; any other directory fails it.
#[derive(Default)]
struct FakeRuntimes {
    candidates: Mutex<Vec<avm_qemu::RuntimeCandidate>>,
    good: Mutex<Vec<(PathBuf, String)>>,
    /// The managed runtime root (`runtime.install`).
    root: Mutex<Option<PathBuf>>,
    /// What the automatic search finds when nothing is selected.
    auto: Mutex<Option<PathBuf>>,
    selected: Mutex<Option<PathBuf>>,
    verified: Mutex<Vec<PathBuf>>,
}

impl Runtimes for Arc<FakeRuntimes> {
    fn discover(&self) -> Vec<avm_qemu::RuntimeCandidate> {
        self.candidates.lock().unwrap().clone()
    }

    fn override_dir(&self) -> Option<PathBuf> {
        None
    }

    fn active_dir(&self) -> std::result::Result<PathBuf, String> {
        let selected = self.selected.lock().unwrap().clone();
        selected
            .or_else(|| self.auto.lock().unwrap().clone())
            .ok_or_else(|| "no QEMU runtime found".into())
    }

    fn verify(&self, dir: &Path) -> std::result::Result<RuntimeFacts, String> {
        self.verified.lock().unwrap().push(dir.to_path_buf());
        let good = self.good.lock().unwrap();
        let (_, version) = good
            .iter()
            .find(|(d, _)| d == dir)
            .ok_or("code set: SHA-512 mismatch")?;
        let name = dir.file_name().unwrap().to_string_lossy().into_owned();
        let managed = name.starts_with("qemu-");
        Ok(RuntimeFacts {
            dir: dir.to_path_buf(),
            version: version.clone(),
            managed,
            manifest_id: managed.then(|| format!("m-{name}")),
            verify_seconds: managed.then_some(0.25),
            source: "selected".into(),
            notes: Vec::new(),
        })
    }

    fn select(&self, dir: Option<PathBuf>) {
        *self.selected.lock().unwrap() = dir;
    }

    fn current(&self) -> std::result::Result<RuntimeFacts, String> {
        self.verify(&self.active_dir()?)
    }

    fn firmware(&self, secure_boot: bool) -> std::result::Result<String, String> {
        Ok(format!("fake OVMF (secure boot: {secure_boot})"))
    }

    fn managed_root(&self) -> Option<PathBuf> {
        self.root.lock().unwrap().clone()
    }
}

/// Removed on drop.
struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Makes a runtime installer from the fake runtimes (`Env::build`).
type MakeInstaller<'a> = dyn Fn(&Arc<FakeRuntimes>) -> Box<dyn RuntimeInstaller> + 'a;

/// Fields drop in order: the controller (and its open database) before the
/// directory, which Windows cannot delete while files in it are open.
struct Env {
    ctl: Arc<Controller>,
    images: Arc<FakeImages>,
    keys: Arc<FakeKeyGen>,
    channel: Arc<FakeChannel>,
    backend: Arc<FakeBackend>,
    runtimes: Arc<FakeRuntimes>,
    _dir: TempDir,
}

impl Env {
    fn new(tag: &str) -> Env {
        Env::build(tag, None)
    }

    /// `installer` makes the runtime installer from the fake runtimes.
    fn build(tag: &str, installer: Option<&MakeInstaller>) -> Env {
        let dir = std::env::temp_dir().join(format!("avm-ctl-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let images = Arc::new(FakeImages::default());
        let layout = DataLayout::new(dir.join("data")).unwrap();
        let backend = Arc::new(FakeBackend::default());
        let runtimes = Arc::new(FakeRuntimes::default());
        let (ctl, crashed) = Controller::open(
            layout,
            Box::new(Arc::clone(&images)),
            Arc::clone(&backend) as Arc<dyn avm_vm::Backend>,
            Box::new(Arc::clone(&runtimes)),
            dir.join("run"),
        )
        .unwrap();
        assert!(crashed.is_empty());
        let keys = Arc::new(FakeKeyGen::default());
        let channel = Arc::new(FakeChannel::default());
        let mut ctl = ctl
            .with_keygen(Box::new(Arc::clone(&keys)))
            .with_channel(Box::new(Arc::clone(&channel)));
        if let Some(make) = installer {
            ctl = ctl.with_installer(make(&runtimes));
        }
        Env {
            ctl: Arc::new(ctl),
            images,
            keys,
            channel,
            backend,
            runtimes,
            _dir: TempDir(dir),
        }
    }

    fn fail_images(&self, why: &str) {
        *self.images.fail.lock().unwrap() = Some(why.into());
    }

    fn audit(&self) -> Vec<(String, bool)> {
        let mut events: Vec<(String, bool)> = self
            .ctl
            .audit(100)
            .unwrap()
            .into_iter()
            .map(|e| (e.action, e.ok))
            .collect();
        events.reverse();
        events
    }

    fn set_state(&self, vm: &str, state: VmState) {
        let id = self.ctl.show_vm(vm).unwrap().id;
        self.ctl.store().set_vm_state(&id, state).unwrap();
    }
}

fn create(name: &str, disk: Option<u64>) -> CreateVm {
    CreateVm {
        name: name.into(),
        guest_os: GuestOs::Linux,
        vcpus: None,
        memory_mib: None,
        firmware: None,
        disk_size_bytes: disk,
        disk_bus: None,
        cdrom: None,
        display: None,
    }
}

const CLI: &Caller = &Caller::CLI;

#[test]
fn create_show_list_and_delete_round_trip() {
    let env = Env::new("round");
    let vm = env
        .ctl
        .create_vm(CLI, &create("t", Some(20 * GIB)))
        .unwrap();
    assert_eq!(vm.state, VmState::Stopped);
    assert_eq!(vm.disks.len(), 1);
    let disk = &vm.disks[0];
    assert_eq!(disk.size_bytes, 20 * GIB);
    assert_eq!(disk.vm_id.as_deref(), Some(vm.id.as_str()));
    assert_eq!(
        disk.path,
        env.ctl.layout().disk_path(&disk.id).unwrap(),
        "disks live under <data>/disks"
    );
    assert!(disk.path.is_file());
    assert_eq!(
        vm.config.system_disk.as_ref().map(|d| (&d.path, d.bus)),
        Some((&disk.path, DiskBus::Virtio))
    );
    assert!(vm.not_ready.is_empty(), "{:?}", vm.not_ready);

    // By name and by id.
    assert_eq!(env.ctl.show_vm("t").unwrap(), vm);
    assert_eq!(env.ctl.show_vm(&vm.id).unwrap(), vm);
    let list = env.ctl.list_vms(false).unwrap();
    assert_eq!(list.len(), 1);
    assert!(list[0].has_system_disk);

    let deleted = env.ctl.delete_vm(CLI, "t", false).unwrap();
    assert_eq!(deleted.deleted_disks, vec![disk.id.clone()]);
    assert!(deleted.leftover_files.is_empty());
    assert!(!disk.path.exists(), "disk file removed");
    assert!(env.ctl.list_vms(false).unwrap().is_empty());
    assert!(env.ctl.list_disks().unwrap().is_empty());
    assert!(matches!(
        env.ctl.show_vm("t"),
        Err(ControllerError::NotFound(_))
    ));
    assert_eq!(
        env.audit(),
        [("vm.create".into(), true), ("vm.delete".into(), true)]
    );
    let events = env.ctl.audit(10).unwrap();
    assert_eq!(
        events[0].target.as_deref(),
        Some(format!("vm:{}", vm.id).as_str())
    );
    assert_eq!(events[0].client, CLI.kind);
}

#[test]
fn a_vm_without_a_disk_is_stored_but_not_ready() {
    let env = Env::new("nodisk");
    let vm = env.ctl.create_vm(CLI, &create("bare", None)).unwrap();
    assert!(vm.disks.is_empty());
    assert_eq!(vm.not_ready.len(), 1);
    assert_eq!(vm.not_ready[0].field, "boot");
    assert!(env.images.calls.lock().unwrap().is_empty());
}

#[test]
fn create_refuses_invalid_requests_and_audits_them() {
    let env = Env::new("invalid");
    let mut bad = create("no spaces", None);
    assert!(matches!(
        env.ctl.create_vm(CLI, &bad),
        Err(ControllerError::Invalid { ref issues, .. }) if issues[0].field == "name"
    ));
    bad = create("ok", Some(100));
    assert!(matches!(
        env.ctl.create_vm(CLI, &bad),
        Err(ControllerError::Invalid { .. })
    ));
    bad = create("ok", None);
    bad.disk_bus = Some(DiskBus::Sata);
    assert!(env.ctl.create_vm(CLI, &bad).is_err());
    env.ctl.create_vm(CLI, &create("dup", None)).unwrap();
    assert!(matches!(
        env.ctl.create_vm(CLI, &create("dup", None)),
        Err(ControllerError::Conflict(_))
    ));
    assert_eq!(env.ctl.list_vms(false).unwrap().len(), 1);
    assert!(
        env.images.calls.lock().unwrap().is_empty(),
        "no file before validation"
    );
    let audit = env.audit();
    assert_eq!(audit.iter().filter(|(_, ok)| !ok).count(), 4);
}

#[test]
fn a_failed_disk_create_leaves_nothing_behind() {
    let env = Env::new("diskfail");
    env.fail_images("qemu-img create failed: no space");
    let err = env.ctl.create_vm(CLI, &create("t", Some(GIB))).unwrap_err();
    assert!(matches!(err, ControllerError::Failed(ref m) if m.contains("no space")));
    assert!(
        env.ctl.list_vms(false).unwrap().is_empty(),
        "VM row rolled back"
    );
    assert!(env.ctl.list_disks().unwrap().is_empty());
    let leftover: Vec<_> = std::fs::read_dir(env.ctl.layout().disks_dir())
        .unwrap()
        .collect();
    assert!(leftover.is_empty());
    assert_eq!(env.audit(), [("vm.create".into(), false)]);
}

#[test]
fn edit_changes_fields_and_validates() {
    let env = Env::new("edit");
    env.ctl.create_vm(CLI, &create("e", None)).unwrap();
    let changes = VmChanges {
        name: Some("e2".into()),
        vcpus: Some(4),
        memory_mib: Some(4096),
        ..VmChanges::default()
    };
    let vm = env.ctl.edit_vm(CLI, "e", &changes).unwrap();
    assert_eq!(
        (
            vm.config.name.as_str(),
            vm.config.vcpus,
            vm.config.memory_mib
        ),
        ("e2", 4, 4096)
    );
    // Same values again: nothing to change.
    assert!(matches!(
        env.ctl.edit_vm(CLI, "e2", &changes),
        Err(ControllerError::Invalid { .. })
    ));
    // Invalid values are refused and nothing is stored.
    let bad = VmChanges {
        vcpus: Some(0),
        ..VmChanges::default()
    };
    assert!(env.ctl.edit_vm(CLI, "e2", &bad).is_err());
    assert_eq!(env.ctl.show_vm("e2").unwrap().config.vcpus, 4);
    // Not while running.
    env.set_state("e2", VmState::Running);
    let more = VmChanges {
        vcpus: Some(2),
        ..VmChanges::default()
    };
    assert!(matches!(
        env.ctl.edit_vm(CLI, "e2", &more),
        Err(ControllerError::InvalidState(_))
    ));
    let events = env.ctl.audit(1).unwrap();
    assert!(!events[0].ok && events[0].target.is_some());
}

#[test]
fn delete_refuses_active_vms_and_can_keep_disks() {
    let env = Env::new("delete");
    let vm = env.ctl.create_vm(CLI, &create("d", Some(GIB))).unwrap();
    env.set_state("d", VmState::Paused);
    assert!(matches!(
        env.ctl.delete_vm(CLI, "d", false),
        Err(ControllerError::InvalidState(_))
    ));
    env.set_state("d", VmState::Crashed);
    let deleted = env.ctl.delete_vm(CLI, "d", true).unwrap();
    assert_eq!(deleted.detached_disks, vec![vm.disks[0].id.clone()]);
    let disks = env.ctl.list_disks().unwrap();
    assert_eq!(disks.len(), 1);
    assert_eq!(disks[0].vm_id, None);
    assert!(disks[0].path.is_file(), "kept disk file stays");
    assert!(matches!(
        env.ctl.delete_vm(CLI, "d", false),
        Err(ControllerError::NotFound(_))
    ));
}

#[test]
fn disk_create_attach_detach_resize_delete() {
    let env = Env::new("disks");
    env.ctl.create_vm(CLI, &create("w", None)).unwrap();
    let disk = env
        .ctl
        .create_disk(
            CLI,
            &CreateDisk {
                size_bytes: 2 * GIB,
                vm: None,
                bus: None,
            },
        )
        .unwrap();
    assert_eq!(disk.vm_id, None);
    let short = &disk.id[..6];
    assert_eq!(env.ctl.show_disk(short).unwrap(), disk);
    assert!(
        env.ctl.show_disk(&disk.id[..3]).is_err(),
        "prefix too short"
    );

    let vm = env
        .ctl
        .attach_disk(CLI, short, "w", Some(DiskBus::Sata))
        .unwrap();
    assert_eq!(
        vm.config.system_disk.as_ref().map(|d| (&d.path, d.bus)),
        Some((&disk.path, DiskBus::Sata))
    );
    assert!(vm.not_ready.is_empty());
    // A second disk does not fit config v1, and an attached disk stays.
    assert!(matches!(
        env.ctl.create_disk(
            CLI,
            &CreateDisk {
                size_bytes: GIB,
                vm: Some("w".into()),
                bus: None
            }
        ),
        Err(ControllerError::Conflict(_))
    ));
    assert!(matches!(
        env.ctl.delete_disk(CLI, short),
        Err(ControllerError::Conflict(_))
    ));

    // Grow only.
    assert!(env.ctl.resize_disk(CLI, short, GIB).is_err());
    assert!(env.ctl.resize_disk(CLI, short, 2 * GIB).is_err());
    let grown = env.ctl.resize_disk(CLI, short, 3 * GIB).unwrap();
    assert_eq!(grown.size_bytes, 3 * GIB);
    env.set_state("w", VmState::Running);
    assert!(matches!(
        env.ctl.resize_disk(CLI, short, 4 * GIB),
        Err(ControllerError::InvalidState(_))
    ));
    assert!(matches!(
        env.ctl.detach_disk(CLI, short),
        Err(ControllerError::InvalidState(_))
    ));
    env.set_state("w", VmState::Stopped);

    let vm = env.ctl.detach_disk(CLI, short).unwrap();
    assert_eq!(vm.config.system_disk, None);
    assert_eq!(vm.not_ready.len(), 1);
    let deleted = env.ctl.delete_disk(CLI, short).unwrap();
    assert_eq!(deleted.id, disk.id);
    assert!(!disk.path.exists());
    assert_eq!(
        *env.images.calls.lock().unwrap(),
        [format!("create {}", 2 * GIB), format!("resize {}", 3 * GIB)]
    );
    let actions: Vec<String> = env.audit().into_iter().map(|(a, _)| a).collect();
    for action in [
        "disk.create",
        "disk.attach",
        "disk.resize",
        "disk.detach",
        "disk.delete",
    ] {
        assert!(
            actions.iter().any(|a| a == action),
            "{action} in {actions:?}"
        );
    }
}

#[test]
fn create_disk_attached_to_a_vm() {
    let env = Env::new("disk-attached");
    let mut req = create("win", None);
    req.guest_os = GuestOs::Windows11;
    env.ctl.create_vm(CLI, &req).unwrap();
    let disk = env
        .ctl
        .create_disk(
            CLI,
            &CreateDisk {
                size_bytes: 64 * GIB,
                vm: Some("win".into()),
                bus: None,
            },
        )
        .unwrap();
    let vm = env.ctl.show_vm("win").unwrap();
    assert_eq!(disk.vm_id.as_deref(), Some(vm.id.as_str()));
    assert_eq!(
        vm.config.system_disk.map(|d| d.bus),
        Some(DiskBus::Sata),
        "Windows default bus"
    );
}

#[test]
fn disk_sizes_are_checked() {
    for ok in [MIN_DISK_BYTES, 20 * GIB, MAX_DISK_BYTES] {
        assert!(check_disk_size(ok).is_ok(), "{ok}");
    }
    for bad in [0, 512, MIN_DISK_BYTES - 512, MAX_DISK_BYTES + 512, GIB + 1] {
        assert!(check_disk_size(bad).is_err(), "{bad}");
    }
}

#[test]
fn reopening_marks_active_vms_crashed() {
    let env = Env::new("reopen");
    env.ctl.create_vm(CLI, &create("r", None)).unwrap();
    env.set_state("r", VmState::Running);
    let layout = env.ctl.layout().clone();
    // A second controller on the same data directory, as after a restart.
    let (ctl, crashed) = Controller::open(
        layout,
        Box::new(Arc::new(FakeImages::default())),
        Arc::new(FakeBackend::default()),
        Box::new(Arc::new(FakeRuntimes::default())),
        env._dir.0.join("run2"),
    )
    .unwrap();
    assert_eq!(crashed.len(), 1);
    let vm = ctl.show_vm("r").unwrap();
    assert_eq!(vm.state, VmState::Crashed);
    assert!(vm.last_error.unwrap().message.contains("avmd"));
    let event = &ctl.audit(1).unwrap()[0];
    assert_eq!(
        (event.action.as_str(), event.client),
        ("vm.mark_crashed", ClientKind::Avmd)
    );
}

#[test]
fn store_is_reachable_for_tests() {
    // Guards the helper above: the controller's store is the one on disk.
    let env = Env::new("store");
    env.ctl.create_vm(CLI, &create("s", None)).unwrap();
    let store = Store::open(env.ctl.layout().clone()).unwrap();
    assert_eq!(store.list_vms().unwrap().len(), 1);
}

// ---- Lifecycle (slice 5) ---------------------------------------------------

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

use avm_domain::{Firmware, HostOs, HostSupport};
use avm_vm::{LaunchRequest, Machine, MachineEvent};

#[derive(Default)]
struct FakeMachineState {
    events: VecDeque<MachineEvent>,
    exited: Option<String>,
    status: String,
    killed: bool,
    /// ... without being told to quit.
    power_cut: bool,
    /// The guest powers off when the power button is pressed.
    obeys_powerdown: bool,
    /// ... and QEMU then exits without the test's help.
    powers_off: bool,
    /// QEMU dies instead when the power button is pressed.
    dies: bool,
    /// What a screenshot shows.
    screen: Vec<u8>,
    /// What the next screenshots show, before `screen`.
    next_screens: VecDeque<Vec<u8>>,
    /// QEMU makes no picture.
    broken_screen: bool,
    /// The keys pressed.
    keys: Vec<String>,
    /// What the mouse and the keyboard did.
    input: Vec<avm_vm::InputEvent>,
    /// What the screen shows once the pointer is in the lower right corner.
    uncovered: Option<Vec<u8>>,
    /// How long QEMU takes for a picture.
    slow_screen: Duration,
    /// The guest powers off at the first click.
    click_powers_off: bool,
    /// Takes only a few keys, so that a build does not press one for a
    /// minute at a boot prompt that is not there.
    few_keys: bool,
    /// Windows' login screen, which the keyboard changes.
    login: Option<login::LoginScreen>,
}

type MachineHandle = Arc<Mutex<FakeMachineState>>;

struct FakeMachine(MachineHandle);

impl Machine for FakeMachine {
    fn pid(&self) -> Option<u32> {
        Some(777)
    }
    fn next_event(&mut self, timeout: Duration) -> Option<MachineEvent> {
        let event = self.0.lock().unwrap().events.pop_front();
        if event.is_none() {
            // QEMU's control socket has a read timeout of its own: even a
            // look without waiting takes a while.
            std::thread::sleep(timeout.clamp(Duration::from_millis(2), Duration::from_millis(5)));
        }
        event
    }
    fn status(&mut self) -> std::result::Result<String, String> {
        Ok(self.0.lock().unwrap().status.clone())
    }
    fn pause(&mut self) -> std::result::Result<(), String> {
        self.0.lock().unwrap().status = "paused".into();
        Ok(())
    }
    fn resume(&mut self) -> std::result::Result<(), String> {
        self.0.lock().unwrap().status = "running".into();
        Ok(())
    }
    fn powerdown(&mut self) -> std::result::Result<(), String> {
        let mut m = self.0.lock().unwrap();
        if m.dies {
            m.exited = Some("exit code: 1".into());
        } else if m.obeys_powerdown {
            m.events.push_back(MachineEvent::Shutdown {
                guest: true,
                reboot: false,
                reason: "guest-shutdown".into(),
            });
            if m.powers_off {
                m.status = "shutdown".into();
            }
        }
        Ok(())
    }
    fn send_key(&mut self, qcode: &str) -> std::result::Result<(), String> {
        let mut m = self.0.lock().unwrap();
        // Like a boot menu: `e` (GRUB) or Tab (isolinux) opens the editor,
        // F10 or Enter boots from it.
        match qcode {
            "e" | "tab" if m.screen == b"live screen" => m.screen = b"boot editor".to_vec(),
            "f10" | "ret" if m.screen == b"boot editor" => m.screen = b"live screen".to_vec(),
            _ => {}
        }
        m.keys.push(qcode.to_owned());
        if m.few_keys && m.keys.len() > 2 {
            return Err("no more keys".into());
        }
        Ok(())
    }
    fn input(&mut self, events: &[avm_vm::InputEvent]) -> std::result::Result<(), String> {
        let mut m = self.0.lock().unwrap();
        m.input.extend_from_slice(events);
        let corner = |e: &avm_vm::InputEvent| match e {
            avm_vm::InputEvent::Pointer { x, y } => *x > 32_000 && *y > 32_000,
            _ => false,
        };
        if events.iter().any(corner)
            && let Some(screen) = m.uncovered.take()
        {
            m.screen = screen;
        }
        if let Some(login) = &mut m.login {
            login.input(events);
            m.screen = login.picture();
        }
        let released = avm_vm::InputEvent::Button {
            button: "left",
            down: false,
        };
        if m.click_powers_off && events.contains(&released) {
            m.events.push_back(MachineEvent::Shutdown {
                guest: true,
                reboot: false,
                reason: "guest-shutdown".into(),
            });
            m.status = "shutdown".into();
            m.exited = Some("exit code: 0".into());
        }
        Ok(())
    }
    fn screendump(&mut self, path: &std::path::Path) -> std::result::Result<(), String> {
        let mut m = self.0.lock().unwrap();
        if m.broken_screen {
            return Err("no surface".into());
        }
        let screen = m.next_screens.pop_front().unwrap_or(m.screen.clone());
        let slow = m.slow_screen;
        drop(m);
        std::thread::sleep(slow);
        std::fs::write(path, screen).map_err(|e| e.to_string())
    }
    fn exited(&mut self) -> Option<String> {
        let mut m = self.0.lock().unwrap();
        // Exit only after the power-off event was consumed.
        if m.exited.is_none() && m.obeys_powerdown && m.status == "shutdown" {
            m.exited = Some("exit code: 0".into());
        }
        m.exited.clone()
    }
    fn kill(&mut self) -> std::result::Result<String, String> {
        let mut m = self.0.lock().unwrap();
        m.killed = true;
        m.exited = Some("killed".into());
        Ok("killed".into())
    }
    fn cut_power(&mut self) -> std::result::Result<String, String> {
        self.0.lock().unwrap().power_cut = true;
        self.kill()
    }
    fn log_tail(&self) -> String {
        "qemu-system-x86_64: fake failure".into()
    }
}

#[derive(Default)]
struct FakeBackend {
    machines: Mutex<Vec<MachineHandle>>,
    requests: Mutex<Vec<LaunchRequest>>,
    fail: Mutex<Option<String>>,
    obeys_powerdown: Mutex<bool>,
    powers_off: Mutex<bool>,
    dies: Mutex<bool>,
    /// How a template build boot ends: `Some(true)` prints the sealed
    /// marker and powers off, `Some(false)` powers off without it, `None`
    /// never ends.
    build_seals: Mutex<Option<bool>>,
    /// How a Windows template build goes, if one runs.
    windows_setup: Mutex<Option<FakeWindowsSetup>>,
    /// A guest reboot ends the machine (WHPX).
    relaunches: Mutex<bool>,
    /// That many starts of a build from a template or a VM end with a guest
    /// reboot.
    layer_reboots: Mutex<u32>,
    /// The answer files the Windows builds were started with.
    answer_files: Mutex<Vec<String>>,
    /// What a live ISO's VM prints on its serial port at once.
    live_serial: Mutex<Option<String>>,
    /// What a VM started from its disk prints on its serial port at once.
    disk_serial: Mutex<Option<String>>,
    /// A live ISO's VM ends at once.
    live_exits: Mutex<bool>,
    /// What a live ISO's VM appends to its serial port later: after each
    /// pause, the bytes.
    live_serial_later: Mutex<Vec<(Duration, Vec<u8>)>>,
    /// A live ISO with a serial console login: the fake guest on the
    /// second serial line.
    live_login: Mutex<Option<FakeLogin>>,
    /// What the VMs of test runs show, and what before it.
    run_screen: Mutex<Vec<u8>>,
    run_screens: Mutex<VecDeque<Vec<u8>>>,
    run_broken_screen: Mutex<bool>,
    /// The login screen of the next VM of a test run.
    run_login: Mutex<Option<login::LoginScreen>>,
    /// ... which shows this once the pointer is in the lower right corner.
    run_uncovered: Mutex<Option<Vec<u8>>>,
    /// ... which powers off at the first click.
    click_powers_off: Mutex<bool>,
}

/// A live system with a getty on `ttyS1` once its kernel line was edited.
#[derive(Clone)]
struct FakeLogin {
    password: String,
    /// The prompt shows only after a carriage return (it was printed
    /// before A-VM connected).
    prompt_on_cr: bool,
    /// The shell stops reading once an upload's data comes.
    deaf_to_uploads: bool,
}

/// The shell behind the fake login: a local `sh` that runs the lines A-VM
/// types (without one, it only answers the ready marker). Ctrl+C ends the
/// running command with exit code 130, as an interactive shell does.
#[derive(Default)]
struct FakeShell {
    sh: Option<(std::process::Child, std::process::ChildStdin)>,
    /// The id of the command running now.
    current: Option<String>,
}

/// Whether a local `sh` runs (Git Bash on Windows): the serial command
/// tests need one and skip themselves without.
fn have_sh() -> bool {
    std::process::Command::new("sh")
        .args(["-c", "exit 0"])
        .status()
        .is_ok_and(|s| s.success())
}

impl FakeShell {
    fn line(&mut self, line: &str, guest: &avm_vm::serialline::memory::GuestEnd) {
        use std::io::{Read, Write};
        if let Some(rest) = line.split("printf 'AVM-%s-%s\\n' START ").nth(1) {
            self.current = rest.split(';').next().map(str::to_owned);
        }
        if self.sh.is_none() {
            let child = std::process::Command::new("sh")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn();
            if let Ok(mut child) = child {
                let stdin = child.stdin.take().unwrap();
                let mut stdout = child.stdout.take().unwrap();
                let g = guest.clone();
                std::thread::spawn(move || {
                    let mut buf = [0u8; 4096];
                    while let Ok(n) = stdout.read(&mut buf) {
                        if n == 0 {
                            break;
                        }
                        g.write(&buf[..n]);
                    }
                });
                self.sh = Some((child, stdin));
            }
        }
        match self.sh.as_mut() {
            Some((_, stdin)) => {
                let _ = stdin.write_all(format!("{line}\n").as_bytes());
            }
            None => {
                // The marker ends the one setup line.
                if let Some((_, id)) = line.split_once("printf 'AVM-%s-%s\\n' READY ") {
                    guest.write(format!("AVM-READY-{id}\r\n").as_bytes());
                }
            }
        }
    }

    fn interrupt(&mut self, guest: &avm_vm::serialline::memory::GuestEnd) {
        let Some(id) = self.current.take() else {
            return;
        };
        self.end();
        guest.write(
            format!("\r\nAVM-END-{id} 130\r\nAVM-ERR-{id}\r\n\r\nAVM-EOE-{id}\r\n").as_bytes(),
        );
    }

    fn end(&mut self) {
        if let Some((mut child, _)) = self.sh.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// The fake guest behind a second serial line: login, then a shell that
/// answers A-VM's ready marker. Ends when the machine ends.
fn fake_login_guest(
    login: FakeLogin,
    guest: avm_vm::serialline::memory::GuestEnd,
    machine: MachineHandle,
) {
    #[derive(PartialEq)]
    enum At {
        Edit,
        Cr,
        User,
        Password,
        Shell,
        Deaf,
    }
    let prompt = "\r\nDebian GNU/Linux 13 debian ttyS1\r\n\r\ndebian login: ";
    let mut at = At::Edit;
    let mut input = Vec::new();
    let mut shell = FakeShell::default();
    loop {
        {
            let m = machine.lock().unwrap();
            if m.killed || m.exited.is_some() {
                shell.end();
                guest.hang_up();
                return;
            }
            if at == At::Edit && m.keys.iter().any(|k| k == "ret") && guest.connected() {
                at = if login.prompt_on_cr { At::Cr } else { At::User };
                if at == At::User {
                    guest.write(prompt.as_bytes());
                }
            }
        }
        input.extend(guest.take_sent());
        if input.contains(&3) {
            input.retain(|b| *b != 3);
            if at == At::Shell {
                shell.interrupt(&guest);
            }
        }
        if at == At::Cr && input.contains(&b'\r') {
            input.clear();
            guest.write(prompt.as_bytes());
            at = At::User;
        }
        while let Some(end) = input.iter().position(|b| *b == b'\n' || *b == b'\r') {
            let line = String::from_utf8_lossy(&input[..end]).into_owned();
            input.drain(..=end);
            match at {
                At::User if !line.is_empty() => {
                    guest.write(b"Password: ");
                    at = At::Password;
                }
                At::User => guest.write(b"\r\ndebian login: "),
                At::Password if line == login.password => {
                    guest.write(b"\r\nLinux debian 6.12\r\nuser@debian:~$ ");
                    at = At::Shell;
                }
                At::Password => {
                    guest.write(b"\r\nLogin incorrect\r\ndebian login: ");
                    at = At::User;
                }
                At::Shell if line == "exit" => {
                    shell.end();
                    guest.write(prompt.as_bytes());
                    at = At::User;
                }
                At::Shell if login.deaf_to_uploads && line.contains(".up") => at = At::Deaf,
                At::Shell => shell.line(&line, &guest),
                At::Edit | At::Cr | At::Deaf => {}
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A scripted Windows Setup: it reboots `reboots` times (the machine ends,
/// as under WHPX), then fails or reports its host key and the marker.
#[derive(Clone, Default)]
struct FakeWindowsSetup {
    reboots: u32,
    fails: bool,
}

const FAKE_WINDOWS_HOST_KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIWindowsHostKey";

impl FakeBackend {
    fn last_machine(&self) -> MachineHandle {
        Arc::clone(self.machines.lock().unwrap().last().unwrap())
    }
}

impl avm_vm::Backend for FakeBackend {
    fn host(&self) -> std::result::Result<HostSupport, String> {
        Ok(HostSupport::from_platform(
            HostOs::Windows,
            avm_domain::Accelerator::Whpx,
            false,
        ))
    }
    fn launch(&self, request: &LaunchRequest) -> std::result::Result<Box<dyn Machine>, String> {
        self.requests.lock().unwrap().push(request.clone());
        if let Some(e) = self.fail.lock().unwrap().clone() {
            return Err(e);
        }
        std::fs::create_dir_all(&request.run_dir).unwrap();
        let mut state = FakeMachineState {
            status: "running".into(),
            obeys_powerdown: *self.obeys_powerdown.lock().unwrap(),
            powers_off: *self.powers_off.lock().unwrap(),
            dies: *self.dies.lock().unwrap(),
            ..FakeMachineState::default()
        };
        if request.vm_dir.ends_with("build") && self.build_seals.lock().unwrap().is_none() {
            let mut reboots = self.layer_reboots.lock().unwrap();
            if *reboots > 0 {
                *reboots -= 1;
                state.events.push_back(MachineEvent::Shutdown {
                    guest: true,
                    reboot: true,
                    reason: "guest-reset".into(),
                });
                state.exited = Some("exit code: 0".into());
            }
        }
        if let Some(volume) = &request.setup_volume
            && let Some(setup) = self.windows_setup.lock().unwrap().as_mut()
        {
            state.few_keys = true;
            std::fs::create_dir_all(&request.vm_dir).unwrap();
            self.answer_files
                .lock()
                .unwrap()
                .push(std::fs::read_to_string(volume.dir.join("autounattend.xml")).unwrap());
            let serial = if setup.reboots > 0 {
                setup.reboots -= 1;
                state.events.push_back(MachineEvent::Shutdown {
                    guest: true,
                    reboot: true,
                    reason: "guest-reset".into(),
                });
                state.status = "shutdown".into();
                state.exited = Some("exit code: 0".into());
                "avm-setup: installing\n".to_owned()
            } else if setup.fails {
                "avm-setup-failed: OpenSSH Server could not be installed\n".to_owned()
            } else {
                state.status = "shutdown".into();
                state.exited = Some("exit code: 0".into());
                format!(
                    "avm-setup: done\navm-hostkey {FAKE_WINDOWS_HOST_KEY} root@AVM-WIN11\n\
                     avm-ready-{}\n",
                    &request.vm_id[..12]
                )
            };
            std::fs::write(request.vm_dir.join("serial.log"), serial).unwrap();
        } else if request.vm_dir.ends_with("build")
            && let Some(seals) = *self.build_seals.lock().unwrap()
        {
            std::fs::create_dir_all(&request.vm_dir).unwrap();
            let mut serial = String::from("Cloud-init finished\n");
            if seals {
                // As the guest's agent script decides (ADR-0020): the pinned
                // package from the seed, else the package manager if the
                // network lets it.
                let seed = request
                    .config
                    .guest
                    .as_ref()
                    .and_then(|g| g.seed_dir.clone())
                    .unwrap();
                let how = if seed
                    .join(avm_guest::cloudinit::PINNED_AGENT_ON_SEED)
                    .exists()
                {
                    "pinned"
                } else if request.restrict_network {
                    "none"
                } else {
                    "package_manager"
                };
                let marker = format!("avm-build-{}", &request.vm_id[..12]);
                serial.push_str(&format!("{marker}-agent-{how}\n{marker}-sealed\n"));
            }
            std::fs::write(request.vm_dir.join("serial.log"), serial).unwrap();
            state.status = "shutdown".into();
            state.exited = Some("exit code: 0".into());
        }
        if request.config.live_iso.is_none()
            && let Some(text) = self.disk_serial.lock().unwrap().clone()
        {
            std::fs::create_dir_all(&request.vm_dir).unwrap();
            std::fs::write(request.vm_dir.join("serial.log"), text).unwrap();
            state.screen = b"installed screen".to_vec();
        }
        if request.config.live_iso.is_some() || request.vm_dir.ends_with("probe") {
            std::fs::create_dir_all(&request.vm_dir).unwrap();
            if let Some(text) = self.live_serial.lock().unwrap().clone() {
                std::fs::write(request.vm_dir.join("serial.log"), text).unwrap();
            }
            state.screen = b"live screen".to_vec();
            if self.live_login.lock().unwrap().is_some() {
                // The firmware's screen first, then the boot menu.
                state.screen = b"firmware".to_vec();
            }
            let later = self.live_serial_later.lock().unwrap().clone();
            if !later.is_empty() && request.config.live_iso.is_some() {
                let path = request.vm_dir.join("serial.log");
                std::thread::spawn(move || {
                    for (pause, bytes) in later {
                        std::thread::sleep(pause);
                        let mut f = std::fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(&path)
                            .unwrap();
                        std::io::Write::write_all(&mut f, &bytes).unwrap();
                    }
                });
            }
            if *self.live_exits.lock().unwrap() {
                state.status = "shutdown".into();
                state.exited = Some("exit code: 1".into());
            }
        }
        if request.config.name.starts_with("run-") {
            if let screen @ [_, ..] = &**self.run_screen.lock().unwrap() {
                state.screen = screen.to_vec();
            }
            state.next_screens = std::mem::take(&mut *self.run_screens.lock().unwrap());
            state.broken_screen = *self.run_broken_screen.lock().unwrap();
            state.click_powers_off = *self.click_powers_off.lock().unwrap();
            state.uncovered = self.run_uncovered.lock().unwrap().take();
            if let Some(login) = self.run_login.lock().unwrap().take() {
                state.screen = login.picture();
                state.login = Some(login);
            }
        }
        let handle = Arc::new(Mutex::new(state));
        if handle.lock().unwrap().screen == b"firmware" {
            let h = Arc::clone(&handle);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(500));
                h.lock().unwrap().screen = b"live screen".to_vec();
            });
        }
        self.machines.lock().unwrap().push(Arc::clone(&handle));
        Ok(Box::new(FakeMachine(handle)))
    }
    fn serial_connector(&self, request: &LaunchRequest) -> Option<avm_vm::serialline::Connector> {
        if !request.shell_serial {
            return None;
        }
        let (connect, guest) = avm_vm::serialline::memory::port();
        if let Some(login) = self.live_login.lock().unwrap().clone() {
            let machine = self.last_machine();
            std::thread::spawn(move || fake_login_guest(login, guest, machine));
        }
        Some(connect)
    }
    fn reboot_relaunches(&self) -> bool {
        *self.relaunches.lock().unwrap()
    }
    fn log_files(&self, vm_dir: &std::path::Path) -> Vec<avm_vm::LogFile> {
        vec![
            avm_vm::LogFile {
                name: "qemu",
                description: "fake QEMU output",
                path: vm_dir.join("qemu.log"),
            },
            avm_vm::LogFile {
                name: "serial",
                description: "fake serial port",
                path: vm_dir.join("serial.log"),
            },
        ]
    }
}

fn wait_state(env: &Env, vm: &str, state: VmState) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let now = env.ctl.show_vm(vm).unwrap().state;
        if now == state {
            return;
        }
        assert!(Instant::now() < deadline, "{vm} is {now}, expected {state}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn shutdown_req(vm: &str, timeout_secs: u32, force: bool) -> ShutdownVm {
    ShutdownVm {
        vm: vm.into(),
        timeout_secs,
        force_after_timeout: force,
    }
}

#[test]
fn start_pause_resume_shutdown_with_events_and_audit() {
    let env = Env::new("life");
    *env.backend.obeys_powerdown.lock().unwrap() = true;
    env.ctl.create_vm(CLI, &create("l", Some(GIB))).unwrap();
    let events = env.ctl.subscribe();

    let vm = env.ctl.start_vm(CLI, "l").unwrap();
    assert_eq!(vm.state, VmState::Running);
    assert_eq!(vm.pid, Some(777));
    assert_eq!(env.ctl.active_vms(), 1);
    let request = env.backend.requests.lock().unwrap()[0].clone();
    assert_eq!(request.vm_id, vm.id);
    assert_eq!(request.vm_dir, env.ctl.layout().vm_dir(&vm.id).unwrap());
    assert!(
        request
            .run_dir
            .ends_with(std::path::Path::new("vms").join(&vm.id))
    );

    // While it runs, the definition and its disks are frozen.
    let err = env.ctl.start_vm(CLI, "l").unwrap_err();
    assert!(matches!(err, ControllerError::InvalidState(_)), "{err}");
    let edit = VmChanges {
        vcpus: Some(4),
        ..VmChanges::default()
    };
    assert!(matches!(
        env.ctl.edit_vm(CLI, "l", &edit),
        Err(ControllerError::InvalidState(_))
    ));
    assert!(matches!(
        env.ctl.delete_vm(CLI, "l", false),
        Err(ControllerError::InvalidState(_))
    ));

    assert_eq!(env.ctl.pause_vm(CLI, "l").unwrap().state, VmState::Paused);
    let err = env.ctl.shutdown_vm(CLI, &shutdown_req("l", 60, false));
    assert!(matches!(err, Err(ControllerError::InvalidState(_))));
    assert_eq!(env.ctl.resume_vm(CLI, "l").unwrap().state, VmState::Running);

    let vm = env
        .ctl
        .shutdown_vm(CLI, &shutdown_req("l", 60, false))
        .unwrap();
    assert_eq!(vm.state, VmState::ShuttingDown);
    // The fake guest powers off; QEMU then exits.
    env.backend.last_machine().lock().unwrap().status = "shutdown".into();
    wait_state(&env, "l", VmState::Stopped);
    let deadline = Instant::now() + Duration::from_secs(5);
    while env.ctl.active_vms() > 0 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(env.ctl.show_vm("l").unwrap().pid, None);

    // The supervisor may publish the last event just after the store shows
    // `stopped`: wait for it instead of polling once.
    let mut states: Vec<(VmState, VmState)> = Vec::new();
    while states.last().map(|s| s.1) != Some(VmState::Stopped) {
        match events.recv_timeout(Duration::from_secs(5)) {
            Ok(e) => states.push((e.previous, e.state)),
            Err(_) => break,
        }
    }
    assert_eq!(
        states,
        [
            (VmState::Stopped, VmState::Starting),
            (VmState::Starting, VmState::Running),
            (VmState::Running, VmState::Paused),
            (VmState::Paused, VmState::Running),
            (VmState::Running, VmState::ShuttingDown),
            (VmState::ShuttingDown, VmState::Stopped),
        ]
    );
    let audit = env.audit();
    for action in ["vm.start", "vm.pause", "vm.resume", "vm.shutdown"] {
        assert!(
            audit.contains(&(action.into(), true)),
            "{action}: {audit:?}"
        );
    }
    assert!(
        audit.contains(&("vm.start".into(), false)),
        "the refused start"
    );
    assert!(audit.contains(&("vm.shutdown".into(), false)), "paused");

    // Stopped again: the definition can change.
    env.ctl.edit_vm(CLI, "l", &edit).unwrap();
}

#[test]
fn a_dead_qemu_becomes_crashed_and_can_start_again() {
    let env = Env::new("crash");
    env.ctl.create_vm(CLI, &create("c", Some(GIB))).unwrap();
    env.ctl.start_vm(CLI, "c").unwrap();
    env.backend.last_machine().lock().unwrap().exited = Some("exit code: 1".into());
    wait_state(&env, "c", VmState::Crashed);
    let crash = env
        .ctl
        .audit(10)
        .unwrap()
        .into_iter()
        .find(|e| e.action == "vm.crashed")
        .expect("crash audited");
    assert_eq!(crash.client, ClientKind::Avmd);
    assert!(crash.detail.unwrap().contains("fake failure"));
    let last = env
        .ctl
        .show_vm("c")
        .unwrap()
        .last_error
        .expect("crash recorded");
    assert!(
        last.message.contains("QEMU ended unexpectedly"),
        "{}",
        last.message
    );
    assert!(last.message.contains("fake failure"));

    let deadline = Instant::now() + Duration::from_secs(5);
    while env.ctl.active_vms() > 0 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(env.ctl.start_vm(CLI, "c").unwrap().state, VmState::Running);
    assert_eq!(
        env.ctl.force_stop_vm(CLI, "c").unwrap().state,
        VmState::Stopped
    );
    assert!(env.backend.last_machine().lock().unwrap().killed);
    assert_eq!(env.ctl.active_vms(), 0);
    assert!(env.audit().contains(&("vm.force_stop".into(), true)));
}

#[test]
fn failed_or_refused_starts_leave_the_vm_stopped() {
    let env = Env::new("nostart");
    // Not bootable: no disk.
    env.ctl.create_vm(CLI, &create("n", None)).unwrap();
    match env.ctl.start_vm(CLI, "n") {
        Err(ControllerError::Invalid { issues, .. }) => assert!(!issues.is_empty()),
        other => panic!("{other:?}"),
    }
    // Refused by the host: Secure Boot + TPM on a Windows host.
    let mut req = create("tpm", Some(GIB));
    req.guest_os = GuestOs::Windows11;
    req.firmware = Some(Firmware::UefiSecureBootTpm);
    env.ctl.create_vm(CLI, &req).unwrap();
    assert!(matches!(
        env.ctl.start_vm(CLI, "tpm"),
        Err(ControllerError::Invalid { .. })
    ));
    // The backend fails.
    env.ctl.create_vm(CLI, &create("f", Some(GIB))).unwrap();
    *env.backend.fail.lock().unwrap() = Some("QEMU exited at startup".into());
    match env.ctl.start_vm(CLI, "f") {
        Err(ControllerError::Failed(why)) => assert!(why.contains("QEMU exited")),
        other => panic!("{other:?}"),
    }
    for vm in ["n", "tpm", "f"] {
        assert_eq!(env.ctl.show_vm(vm).unwrap().state, VmState::Stopped);
    }
    // Only the backend failure is a run error; refusals are answered only.
    assert_eq!(env.ctl.show_vm("n").unwrap().last_error, None);
    assert_eq!(env.ctl.show_vm("tpm").unwrap().last_error, None);
    let last = env.ctl.show_vm("f").unwrap().last_error.unwrap();
    assert_eq!(last.message, "start failed: QEMU exited at startup");
    assert_eq!(env.ctl.active_vms(), 0);
    // Commands for a stopped VM are refused by the state machine.
    match env.ctl.pause_vm(CLI, "f") {
        Err(ControllerError::InvalidState(why)) => assert!(why.contains("stopped"), "{why}"),
        other => panic!("{other:?}"),
    }
    assert!(
        env.ctl
            .shutdown_vm(CLI, &shutdown_req("f", 0, false))
            .is_err()
    );
    let starts: Vec<bool> = env
        .audit()
        .into_iter()
        .filter(|(a, _)| a == "vm.start")
        .map(|(_, ok)| ok)
        .collect();
    assert_eq!(starts, [false, false, false]);
}

#[test]
fn dropping_the_controller_stops_its_vms() {
    let env = Env::new("dropctl");
    env.ctl.create_vm(CLI, &create("d", Some(GIB))).unwrap();
    env.ctl.start_vm(CLI, "d").unwrap();
    let machine = env.backend.last_machine();
    let layout = env.ctl.layout().clone();
    let Env { ctl, _dir, .. } = env;
    drop(ctl);
    assert!(machine.lock().unwrap().killed);
    let store = Store::open(layout).unwrap();
    assert_eq!(store.list_vms().unwrap()[0].state, VmState::Stopped);
    drop(store);
}

// ---- Media and import (slice 6) ------------------------------------------

/// Writes a minimal ISO 9660 image (a primary volume descriptor) with
/// `fill` in its data area, so that different fills hash differently.
fn write_iso(dir: &Path, name: &str, fill: u8) -> PathBuf {
    let mut bytes = vec![fill; 18 * 2048];
    bytes[16 * 2048] = 1;
    bytes[16 * 2048 + 1..16 * 2048 + 6].copy_from_slice(b"CD001");
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

fn add(path: &Path, name: Option<&str>, copy: bool) -> AddMedia {
    AddMedia {
        path: path.to_path_buf(),
        name: name.map(str::to_owned),
        copy,
    }
}

fn attach(vm: &str, media: &str, boot: bool) -> AttachMedia {
    AttachMedia {
        vm: vm.into(),
        media: media.into(),
        boot,
    }
}

impl Env {
    /// A directory for the user's own files, outside the data directory.
    fn user_dir(&self) -> PathBuf {
        let dir = self._dir.0.join("user");
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}

#[test]
fn media_catalog_references_copies_and_verifies() {
    let env = Env::new("media");
    let user = env.user_dir();
    let iso = write_iso(&user, "debian-netinst.iso", 0);

    let referenced = env.ctl.add_media(CLI, &add(&iso, None, false)).unwrap();
    assert_eq!(referenced.name, "debian-netinst.iso");
    assert_eq!(referenced.path, iso);
    assert!(!referenced.managed && referenced.present);
    assert_eq!(referenced.size_bytes, 18 * 2048);
    assert_eq!(referenced.sha256, hash_file(&iso, None).unwrap().0);

    // The same file or the same content again is refused.
    assert!(matches!(
        env.ctl.add_media(CLI, &add(&iso, Some("again"), false)),
        Err(ControllerError::Conflict(_))
    ));
    assert!(matches!(
        env.ctl.add_media(CLI, &add(&iso, Some("copy"), true)),
        Err(ControllerError::Conflict(_))
    ));
    // Nothing is left behind by the refused copy.
    assert_eq!(
        std::fs::read_dir(env.ctl.layout().media_dir())
            .unwrap()
            .count(),
        0
    );

    // A copy lives in the data directory and survives its source.
    let other = write_iso(&user, "tools.iso", 7);
    let copied = env
        .ctl
        .add_media(CLI, &add(&other, Some("tools"), true))
        .unwrap();
    assert!(copied.managed);
    assert!(copied.path.starts_with(env.ctl.layout().media_dir()));
    std::fs::remove_file(&other).unwrap();
    assert!(env.ctl.verify_media("tools").unwrap().ok);

    // Lookups by name or id prefix.
    assert_eq!(env.ctl.show_media(&copied.id[..6]).unwrap().name, "tools");
    assert!(matches!(
        env.ctl.show_media("nope"),
        Err(ControllerError::NotFound(_))
    ));
    assert_eq!(env.ctl.list_media().unwrap().len(), 2);

    // Refused inputs.
    let not_iso = user.join("disk.qcow2");
    std::fs::write(&not_iso, vec![0u8; 40 * 1024]).unwrap();
    for bad in [
        add(&not_iso, None, false),
        add(Path::new("relative.iso"), None, false),
        add(&user.join("missing.iso"), None, false),
        add(&write_iso(&user, "x.iso", 9), Some("tools"), false),
        add(&write_iso(&user, "y.iso", 10), Some(" padded"), false),
    ] {
        assert!(env.ctl.add_media(CLI, &bad).is_err(), "{bad:?}");
    }

    // A referenced file that changes or disappears is reported.
    std::fs::write(&iso, b"changed").unwrap();
    let check = env.ctl.verify_media(&referenced.id).unwrap();
    assert!(!check.ok && check.actual_sha256.is_some());
    std::fs::remove_file(&iso).unwrap();
    let check = env.ctl.verify_media(&referenced.id).unwrap();
    assert_eq!(check.problem.as_deref(), Some("the file is missing"));
    assert!(!env.ctl.show_media(&referenced.id).unwrap().present);

    // Removing: the copy is deleted, a referenced file never.
    let kept = write_iso(&user, "kept.iso", 3);
    let r = env.ctl.add_media(CLI, &add(&kept, None, false)).unwrap();
    let gone = env.ctl.remove_media(CLI, &r.id).unwrap();
    assert!(!gone.file_deleted && kept.exists());
    let gone = env.ctl.remove_media(CLI, "tools").unwrap();
    assert!(gone.file_deleted && !copied.path.exists());

    let audit = env.audit();
    let adds: Vec<bool> = audit
        .iter()
        .filter(|(a, _)| a == "media.add")
        .map(|(_, ok)| *ok)
        .collect();
    assert_eq!(adds.iter().filter(|ok| **ok).count(), 3);
    assert_eq!(adds.iter().filter(|ok| !**ok).count(), 7);
    assert_eq!(
        audit
            .iter()
            .filter(|(a, ok)| a == "media.remove" && *ok)
            .count(),
        2
    );
}

#[test]
fn media_attach_detach_and_boot_order() {
    let env = Env::new("media-vm");
    let user = env.user_dir();
    let install = env
        .ctl
        .add_media(
            CLI,
            &add(&write_iso(&user, "install.iso", 1), Some("install"), false),
        )
        .unwrap();
    env.ctl
        .add_media(
            CLI,
            &add(&write_iso(&user, "drivers.iso", 2), Some("drivers"), true),
        )
        .unwrap();
    env.ctl.create_vm(CLI, &create("v", Some(GIB))).unwrap();

    let vm = env
        .ctl
        .attach_media(CLI, &attach("v", "install", true))
        .unwrap();
    assert_eq!(vm.config.boot, BootDevice::Cdrom);
    assert_eq!(vm.config.cdroms, vec![install.path.clone()]);
    assert_eq!(vm.media[0].name.as_deref(), Some("install"));
    let vm = env
        .ctl
        .attach_media(CLI, &attach("v", "drivers", false))
        .unwrap();
    assert_eq!(vm.media.len(), 2);
    assert!(vm.not_ready.is_empty());
    assert_eq!(env.ctl.show_media("install").unwrap().used_by, ["v"]);

    // Attached twice, removed while attached, changed while running: refused.
    assert!(matches!(
        env.ctl.attach_media(CLI, &attach("v", "install", false)),
        Err(ControllerError::Conflict(_))
    ));
    assert!(matches!(
        env.ctl.remove_media(CLI, "install"),
        Err(ControllerError::Conflict(_))
    ));
    env.set_state("v", VmState::Running);
    assert!(matches!(
        env.ctl.detach_media(CLI, "v", "install"),
        Err(ControllerError::InvalidState(_))
    ));
    env.set_state("v", VmState::Stopped);

    // A start with a missing ISO is refused before QEMU runs.
    std::fs::rename(&install.path, user.join("moved.iso")).unwrap();
    match env.ctl.start_vm(CLI, "v") {
        Err(ControllerError::Invalid { issues, .. }) => {
            assert_eq!(issues[0].field, "cdroms");
        }
        other => panic!("{other:?}"),
    }
    assert!(env.backend.requests.lock().unwrap().is_empty());
    std::fs::rename(user.join("moved.iso"), &install.path).unwrap();

    // Detaching the last CD-ROM of a CD-booting VM boots it from disk.
    let vm = env.ctl.detach_media(CLI, "v", "install").unwrap();
    assert_eq!(vm.config.boot, BootDevice::Cdrom);
    let vm = env.ctl.detach_media(CLI, "v", "drivers").unwrap();
    assert_eq!(vm.config.boot, BootDevice::Disk);
    assert!(vm.config.cdroms.is_empty() && vm.media.is_empty());
    assert!(matches!(
        env.ctl.detach_media(CLI, "v", "drivers"),
        Err(ControllerError::Conflict(_))
    ));
    env.ctl.remove_media(CLI, "install").unwrap();
}

/// A fake image whose "content" is the `qemu-img info` output to report.
fn write_image(dir: &Path, name: &str, info: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, info).unwrap();
    path
}

fn import(name: &str, image: &Path, size: Option<u64>) -> ImportVm {
    ImportVm {
        name: name.into(),
        guest_os: GuestOs::Linux,
        image: image.to_path_buf(),
        vcpus: Some(1),
        memory_mib: None,
        firmware: Some(Firmware::Uefi),
        disk_bus: None,
        disk_size_bytes: size,
        display: None,
    }
}

fn disk_files(env: &Env) -> usize {
    std::fs::read_dir(env.ctl.layout().disks_dir())
        .unwrap()
        .count()
}

#[test]
fn import_copies_an_image_into_a_new_vm() {
    let env = Env::new("import");
    let user = env.user_dir();
    let cloud = write_image(
        &user,
        "debian.qcow2",
        r#"{"format": "qcow2", "virtual-size": 3221225472}"#,
    );

    let vm = env
        .ctl
        .import_vm(CLI, &import("deb", &cloud, None))
        .unwrap();
    assert_eq!(vm.config.vcpus, 1);
    assert_eq!(vm.config.firmware, Firmware::Uefi);
    assert_eq!(vm.disks.len(), 1);
    assert_eq!(vm.disks[0].size_bytes, 3 * GIB);
    let disk = &vm.config.system_disk.as_ref().unwrap().path;
    assert!(disk.starts_with(env.ctl.layout().disks_dir()));
    assert_eq!(std::fs::read(disk).unwrap(), std::fs::read(&cloud).unwrap());
    assert!(vm.not_ready.is_empty());

    // Grown on request.
    let vm = env
        .ctl
        .import_vm(CLI, &import("big", &cloud, Some(20 * GIB)))
        .unwrap();
    assert_eq!(vm.disks[0].size_bytes, 20 * GIB);
    assert!(
        env.images
            .calls
            .lock()
            .unwrap()
            .contains(&format!("resize {}", 20 * GIB))
    );
    assert_eq!(disk_files(&env), 2);
    assert!(cloud.exists(), "the source is kept");

    let calls_before = env.images.calls.lock().unwrap().len();
    // Refused before anything is converted.
    let refused = [
        import("deb", &cloud, None),                    // name taken
        import("rel", Path::new("rel.qcow2"), None),    // relative
        import("gone", &user.join("gone.qcow2"), None), // missing
        import("tiny", &cloud, Some(1000)),             // invalid size
    ];
    for req in &refused {
        assert!(env.ctl.import_vm(CLI, req).is_err(), "{req:?}");
    }
    assert_eq!(env.images.calls.lock().unwrap().len(), calls_before);

    // Refused after inspection: overlays, external data, other formats,
    // shrinking.
    let images = [
        (
            "overlay.qcow2",
            r#"{"format": "qcow2", "virtual-size": 1048576, "backing-filename": "/etc/x"}"#,
        ),
        (
            "data.qcow2",
            r#"{"format": "qcow2", "virtual-size": 1048576,
                "format-specific": {"type": "qcow2", "data": {"data-file": "/x.raw"}}}"#,
        ),
        ("disk.dmg", r#"{"format": "dmg", "virtual-size": 1048576}"#),
    ];
    for (file, info) in images {
        let image = write_image(&user, file, info);
        match env.ctl.import_vm(CLI, &import("x", &image, None)) {
            Err(ControllerError::Invalid { message, .. }) => assert!(!message.is_empty()),
            other => panic!("{file}: {other:?}"),
        }
    }
    assert!(matches!(
        env.ctl.import_vm(CLI, &import("x", &cloud, Some(GIB))),
        Err(ControllerError::Invalid { .. })
    ));
    // A failed conversion leaves no VM and no file.
    env.fail_images("qemu-img convert failed: no space left");
    assert!(matches!(
        env.ctl.import_vm(CLI, &import("x", &cloud, None)),
        Err(ControllerError::Failed(_))
    ));
    assert!(env.ctl.show_vm("x").is_err());
    assert_eq!(disk_files(&env), 2);
    assert_eq!(env.ctl.list_vms(false).unwrap().len(), 2);

    let imports: Vec<bool> = env
        .audit()
        .into_iter()
        .filter(|(a, _)| a == "vm.import")
        .map(|(_, ok)| ok)
        .collect();
    assert_eq!(imports.iter().filter(|ok| **ok).count(), 2);
    assert_eq!(imports.iter().filter(|ok| !**ok).count(), 9);
}

// ---- Runtime manager and doctor (slice 7) ----------------------------------

/// Three visible runtimes under the test directory: a managed one that
/// passes, a managed one whose files do not match the manifest, and a
/// system QEMU found on `PATH`.
fn runtime_dirs(env: &Env) -> (PathBuf, PathBuf, PathBuf) {
    let root = env._dir.0.join("rt");
    let good = root.join("qemu-11.1.0");
    let bad = root.join("qemu-tampered");
    let system = env._dir.0.join("usr").join("bin");
    for d in [&good, &bad, &system] {
        std::fs::create_dir_all(d).unwrap();
    }
    let cand = |dir: &Path, source, problem: Option<&str>| avm_qemu::RuntimeCandidate {
        dir: dir.to_path_buf(),
        source,
        manifest_id: (source == avm_qemu::RuntimeSource::ManagedRoot)
            .then(|| format!("m-{}", dir.file_name().unwrap().to_string_lossy())),
        manifest_version: (source == avm_qemu::RuntimeSource::ManagedRoot)
            .then(|| "11.1.0".to_owned()),
        problem: problem.map(Into::into),
    };
    *env.runtimes.candidates.lock().unwrap() = vec![
        cand(&good, avm_qemu::RuntimeSource::ManagedRoot, None),
        cand(&bad, avm_qemu::RuntimeSource::ManagedRoot, None),
        cand(&system, avm_qemu::RuntimeSource::SearchPath, None),
    ];
    *env.runtimes.good.lock().unwrap() = vec![
        (good.clone(), "11.1.0".into()),
        (system.clone(), "11.1.3".into()),
    ];
    *env.runtimes.auto.lock().unwrap() = Some(system.clone());
    (good, bad, system)
}

fn flags(list: &RuntimeList, dir: &Path) -> (bool, bool, bool) {
    let v = list
        .runtimes
        .iter()
        .find(|v| v.dir == dir)
        .unwrap_or_else(|| panic!("{} not listed", dir.display()));
    (v.selected, v.previous, v.active)
}

#[test]
fn runtime_select_refuse_and_rollback() {
    let env = Env::new("runtimes");
    let (good, bad, system) = runtime_dirs(&env);

    let list = env.ctl.list_runtimes().unwrap();
    assert_eq!(list.runtimes.len(), 3);
    assert_eq!(flags(&list, &system), (false, false, true), "automatic");
    assert!(
        env.runtimes.verified.lock().unwrap().is_empty(),
        "list runs nothing"
    );

    // A runtime found by the search has no version until it is checked;
    // then the list shows what the check found, without recording it.
    let version_of = |list: &RuntimeList| {
        list.runtimes
            .iter()
            .find(|v| v.dir == system)
            .unwrap()
            .version
            .clone()
    };
    assert_eq!(version_of(&list), None);
    assert!(env.ctl.verify_runtime(None).unwrap().ok);
    let list = env.ctl.list_runtimes().unwrap();
    assert_eq!(version_of(&list).as_deref(), Some("11.1.3"));
    assert!(env.ctl.store().list_runtimes().unwrap().is_empty());
    env.runtimes.verified.lock().unwrap().clear();

    // Select by directory name: verified first, then used.
    let list = env.ctl.select_runtime(CLI, "qemu-11.1.0").unwrap();
    assert_eq!(flags(&list, &good), (true, false, true));
    assert_eq!(*env.runtimes.selected.lock().unwrap(), Some(good.clone()));
    let view = list.runtimes.iter().find(|v| v.dir == good).unwrap();
    assert!(view.managed && view.id.is_some() && view.verified_ms.is_some());
    assert_eq!(view.found_by, ["managed-root", "recorded"]);

    // A runtime that fails its check is refused; the selection stays.
    let err = env.ctl.select_runtime(CLI, "qemu-tampered").unwrap_err();
    assert!(matches!(err, ControllerError::Failed(_)), "{err}");
    assert!(err.to_string().contains("SHA-512 mismatch"), "{err}");
    assert_eq!(*env.runtimes.selected.lock().unwrap(), Some(good.clone()));
    assert_eq!(
        env.ctl.store().list_runtimes().unwrap().len(),
        1,
        "not recorded"
    );

    // Select by absolute path; the previous one becomes the rollback target.
    let list = env
        .ctl
        .select_runtime(CLI, system.to_str().unwrap())
        .unwrap();
    assert_eq!(flags(&list, &system), (true, false, true));
    assert_eq!(flags(&list, &good), (false, true, false));

    // Rollback checks again and swaps.
    let list = env.ctl.rollback_runtime(CLI).unwrap();
    assert_eq!(flags(&list, &good), (true, false, true));
    assert_eq!(flags(&list, &system), (false, true, false));
    assert_eq!(
        env.runtimes.verified.lock().unwrap().last(),
        Some(&good),
        "rollback verifies the target"
    );

    // Rollback to a runtime that no longer passes is refused as well.
    env.runtimes
        .good
        .lock()
        .unwrap()
        .retain(|(d, _)| *d != system);
    assert!(matches!(
        env.ctl.rollback_runtime(CLI),
        Err(ControllerError::Failed(_))
    ));
    assert_eq!(*env.runtimes.selected.lock().unwrap(), Some(good.clone()));

    // References.
    assert!(matches!(
        env.ctl.select_runtime(CLI, "nope"),
        Err(ControllerError::NotFound(_))
    ));
    assert!(matches!(
        env.ctl.select_runtime(CLI, "rel/qemu"),
        Err(ControllerError::Invalid { .. })
    ));
    let id = env.ctl.store().selected_runtime().unwrap().unwrap().id;
    env.ctl.select_runtime(CLI, &id[..6]).unwrap();

    // Not while a VM is active.
    env.ctl.create_vm(CLI, &create("busy", None)).unwrap();
    env.set_state("busy", VmState::Running);
    let err = env.ctl.select_runtime(CLI, "qemu-11.1.0").unwrap_err();
    assert!(matches!(err, ControllerError::InvalidState(_)), "{err}");
    assert!(matches!(
        env.ctl.rollback_runtime(CLI),
        Err(ControllerError::InvalidState(_))
    ));
    env.set_state("busy", VmState::Stopped);

    // Verify: the active one by default; a failure is a result, not an error.
    let v = env.ctl.verify_runtime(None).unwrap();
    assert!(v.ok && v.dir == good, "{v:?}");
    let v = env.ctl.verify_runtime(Some("qemu-tampered")).unwrap();
    assert!(!v.ok && v.problem.unwrap().contains("mismatch"));
    let _ = bad;

    let audit: Vec<(String, bool)> = env
        .audit()
        .into_iter()
        .filter(|(a, _)| a.starts_with("runtime."))
        .collect();
    let expect = [
        ("runtime.select", true),
        ("runtime.select", false),
        ("runtime.select", true),
        ("runtime.rollback", true),
        ("runtime.rollback", false),
        ("runtime.select", false),
        ("runtime.select", false),
        ("runtime.select", true),
        ("runtime.select", false),
        ("runtime.rollback", false),
    ];
    assert_eq!(audit, expect.map(|(a, ok)| (a.to_owned(), ok)).to_vec());

    // A new controller applies the stored selection.
    let runtimes = Arc::new(FakeRuntimes::default());
    let (ctl, _) = Controller::open(
        env.ctl.layout().clone(),
        Box::new(Arc::new(FakeImages::default())),
        Arc::new(FakeBackend::default()),
        Box::new(Arc::clone(&runtimes)),
        env._dir.0.join("run2"),
    )
    .unwrap();
    assert_eq!(*runtimes.selected.lock().unwrap(), Some(good));
    drop(ctl);
}

#[test]
fn rollback_needs_a_previous_runtime() {
    let env = Env::new("rt-rollback");
    runtime_dirs(&env);
    assert!(matches!(
        env.ctl.rollback_runtime(CLI),
        Err(ControllerError::InvalidState(_))
    ));
    env.ctl.select_runtime(CLI, "qemu-11.1.0").unwrap();
    assert!(matches!(
        env.ctl.rollback_runtime(CLI),
        Err(ControllerError::InvalidState(_))
    ));
}

#[test]
fn recorded_runtime_that_vanished_is_listed_with_a_problem() {
    let env = Env::new("rt-gone");
    let (good, _, _) = runtime_dirs(&env);
    env.ctl.select_runtime(CLI, "qemu-11.1.0").unwrap();
    env.runtimes.candidates.lock().unwrap().clear();
    std::fs::remove_dir_all(&good).unwrap();
    let list = env.ctl.list_runtimes().unwrap();
    let v = &list.runtimes[0];
    assert_eq!(
        (v.dir.as_path(), v.selected, v.present),
        (good.as_path(), true, false)
    );
    assert_eq!(v.found_by, ["recorded"]);
    assert!(v.problem.is_some());
}

#[test]
fn doctor_reports_each_area() {
    let env = Env::new("doctor");
    runtime_dirs(&env);
    env.ctl.select_runtime(CLI, "qemu-11.1.0").unwrap();
    let report = env.ctl.doctor().unwrap();
    let status = |name: &str| {
        report
            .checks
            .iter()
            .find(|c| c.name == name)
            .unwrap_or_else(|| panic!("no check {name}: {report:?}"))
            .status
    };
    assert!(report.ok, "{report:?}");
    assert_eq!(status("host"), CheckStatus::Ok);
    assert_eq!(status("runtime"), CheckStatus::Ok);
    // The fake backend reports WHPX: no SMM and no TPM (ADR-0010).
    assert_eq!(status("accelerator"), CheckStatus::Ok);
    assert_eq!(status("uefi"), CheckStatus::Ok);
    assert_eq!(status("secure-boot"), CheckStatus::Warn);
    assert_eq!(status("tpm"), CheckStatus::Warn);
    assert_eq!(status("data"), CheckStatus::Ok);
    assert_eq!(status("openssh"), CheckStatus::Ok);
    // No guest tools directory: Windows builds use Windows Update, Linux
    // builds the package manager.
    assert_eq!(status("guest-openssh"), CheckStatus::Warn);
    assert_eq!(status("guest-agent"), CheckStatus::Warn);

    // Without a usable runtime the report is not ok, and the checks that
    // need one are skipped.
    env.runtimes.good.lock().unwrap().clear();
    let report = env.ctl.doctor().unwrap();
    assert!(!report.ok);
    let names: Vec<_> = report.checks.iter().map(|c| (c.name, c.status)).collect();
    assert!(
        names.contains(&("runtime", CheckStatus::Error)),
        "{names:?}"
    );
    assert!(
        names.contains(&("accelerator", CheckStatus::Skipped)),
        "{names:?}"
    );
    let runtime = report.checks.iter().find(|c| c.name == "runtime").unwrap();
    assert!(runtime.hint.is_some());
}

#[test]
fn only_the_pinned_openssh_msi_is_used() {
    use avm_guest::windows::OPENSSH_MSI_FILE;
    let env = Env::new("osmsi");
    let dir = env._dir.0.join("guest-tools");
    std::fs::create_dir_all(&dir).unwrap();
    // No directory and an empty one: Windows Update.
    assert_eq!(crate::templates::openssh_msi(None).unwrap(), None);
    assert_eq!(crate::templates::openssh_msi(Some(&dir)).unwrap(), None);
    // Anything but the pinned file is refused, not silently skipped.
    std::fs::write(dir.join(OPENSSH_MSI_FILE), b"not the release").unwrap();
    let err = crate::templates::openssh_msi(Some(&dir)).unwrap_err();
    assert!(err.to_string().contains("not the pinned"), "{err}");
    assert!(
        err.to_string().contains("fetch-openssh-windows.sh"),
        "{err}"
    );
}

// ---- Console (slice 8) ------------------------------------------------------

#[test]
fn console_needs_a_display_and_a_running_vm() {
    let env = Env::new("console");
    env.ctl.create_vm(CLI, &create("con", Some(GIB))).unwrap();
    let ok = |p: &Path| Ok::<PathBuf, String>(p.to_path_buf());

    let err = env.ctl.open_console(CLI, "con", ok).unwrap_err();
    assert!(err.to_string().contains("no display"), "{err}");
    let vga = VmChanges {
        display: Some(avm_domain::Display::Vga),
        ..VmChanges::default()
    };
    env.ctl.edit_vm(CLI, "con", &vga).unwrap();
    let err = env.ctl.open_console(CLI, "con", ok).unwrap_err();
    assert!(
        matches!(err, ControllerError::InvalidState(_)) && err.to_string().contains("stopped"),
        "{err}"
    );
    assert!(matches!(
        env.ctl.open_console(CLI, "nope", ok),
        Err(ControllerError::NotFound(_))
    ));

    env.ctl.start_vm(CLI, "con").unwrap();
    let id = env.ctl.show_vm("con").unwrap().id;
    let socket = env.ctl.open_console(CLI, "con", ok).unwrap();
    assert_eq!(
        socket,
        avm_vm::vnc_socket(&env._dir.0.join("run").join("vms").join(&id))
    );
    let err = env
        .ctl
        .open_console(CLI, "con", |_| Err::<(), _>("port in use".to_owned()))
        .unwrap_err();
    assert!(
        matches!(err, ControllerError::Failed(_)) && err.to_string().contains("port in use"),
        "{err}"
    );
    env.ctl.force_stop_vm(CLI, "con").unwrap();

    let consoles: Vec<bool> = env
        .audit()
        .into_iter()
        .filter(|(a, _)| a == "console.open")
        .map(|(_, ok)| ok)
        .collect();
    assert_eq!(consoles, [false, false, false, true, false]);
}

// ---- Diagnostics (slice 9) -------------------------------------------------

fn logs_req(vm: &str, log: Option<&str>, lines: u32) -> VmLogsRequest {
    VmLogsRequest {
        vm: vm.into(),
        log: log.map(Into::into),
        lines,
    }
}

#[test]
fn logs_show_the_end_of_each_backend_log() {
    let env = Env::new("logs");
    let vm = env.ctl.create_vm(CLI, &create("g", None)).unwrap();

    // Never started: the files do not exist yet.
    let logs = env.ctl.vm_logs(&logs_req("g", None, 50)).unwrap();
    assert_eq!(
        (logs.id.as_str(), logs.name.as_str()),
        (vm.id.as_str(), "g")
    );
    let names: Vec<&str> = logs.logs.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(names, ["qemu", "serial"]);
    assert!(logs.logs.iter().all(|l| !l.exists && l.lines.is_empty()));

    let dir = env.ctl.layout().vm_dir(&vm.id).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("qemu.log"),
        "qemu-system-x86_64: -drive x: Could not open 'disk': No such file\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("serial.log"),
        "a\r\nb\r\n\u{1b}[1mlogin:\u{1b}[0m \r\n",
    )
    .unwrap();

    let logs = env.ctl.vm_logs(&logs_req("g", Some("serial"), 2)).unwrap();
    assert_eq!(logs.logs.len(), 1);
    let serial = &logs.logs[0];
    assert!(serial.exists && serial.truncated);
    assert_eq!(serial.lines, ["b", "login: "]);
    let qemu = &env
        .ctl
        .vm_logs(&logs_req("g", Some("qemu"), 50))
        .unwrap()
        .logs[0];
    assert!(qemu.lines[0].contains("Could not open"));
    assert!(!qemu.truncated);

    match env.ctl.vm_logs(&logs_req("g", Some("nope"), 5)) {
        Err(ControllerError::Invalid { message, .. }) => {
            assert!(message.contains("qemu, serial"), "{message}")
        }
        other => panic!("{other:?}"),
    }
    for lines in [0, MAX_LOG_LINES + 1] {
        assert!(matches!(
            env.ctl.vm_logs(&logs_req("g", None, lines)),
            Err(ControllerError::Invalid { .. })
        ));
    }
    assert!(matches!(
        env.ctl.vm_logs(&logs_req("missing", None, 5)),
        Err(ControllerError::NotFound(_))
    ));
    // Reading logs is not audited.
    assert!(!env.audit().iter().any(|(a, _)| a.contains("log")));
}

// ---- Templates (Phase 2 slice 2) ------------------------------------------

fn template_req(name: &str, image: &Path) -> CreateTemplate {
    CreateTemplate {
        name: name.into(),
        guest_os: GuestOs::Linux,
        image: Some(image.to_path_buf()),
        iso: None,
        edition: None,
        firmware: Some(Firmware::Bios),
        user: None,
        build_timeout_secs: None,
        offline: false,
        boot_menu_enter: None,
        ready_text: None,
        login_user: None,
        login_password: None,
        from: None,
        from_vm: None,
        setup: None,
        shell: None,
        vcpus: None,
        memory_mib: None,
        disk_size_bytes: None,
    }
}

fn from_template(name: &str, template: &str, disk: Option<u64>) -> CreateVmFromTemplate {
    CreateVmFromTemplate {
        name: name.into(),
        template: template.into(),
        vcpus: None,
        memory_mib: None,
        disk_size_bytes: disk,
        display: None,
    }
}

impl Env {
    /// Builds template `name` from a fake 3 GiB cloud image and waits for it.
    fn build_template(&self, name: &str, seals: bool) -> TemplateView {
        *self.backend.build_seals.lock().unwrap() = Some(seals);
        let image = write_image(
            &self.user_dir(),
            &format!("{name}.qcow2"),
            r#"{"format": "qcow2", "virtual-size": 3221225472}"#,
        );
        let t = self
            .ctl
            .create_template(CLI, &template_req(name, &image))
            .unwrap();
        assert_eq!(t.state, "building");
        self.ctl.wait_for_template_builds();
        self.ctl.show_template(name).unwrap()
    }
}

#[test]
fn template_build_seals_and_records_the_base() {
    let env = Env::new("tpl");
    let t = env.build_template("debian", true);
    assert_eq!(t.state, "ready", "{:?}", t.error);
    assert_eq!(t.size_bytes, Some(3 * GIB));
    assert_eq!(t.disk_sha512.as_ref().map(String::len), Some(128));
    assert_eq!(t.guest_user, DEFAULT_GUEST_USER);
    assert_eq!(t.firmware, Firmware::Bios);
    assert_eq!(
        t.disk_path,
        env.ctl
            .layout()
            .template_dir(&t.id)
            .unwrap()
            .join("base.qcow2")
    );
    assert!(t.vms.is_empty());
    // The base is read-only and the build seed is gone.
    assert!(
        std::fs::metadata(&t.disk_path)
            .unwrap()
            .permissions()
            .readonly()
    );
    let dir = env.ctl.layout().template_dir(&t.id).unwrap();
    assert!(!dir.join("build-seed").exists());

    // The build booted the base disk with a seal-and-poweroff seed.
    let request = env.backend.requests.lock().unwrap()[0].clone();
    assert_eq!(request.vm_id, t.id);
    assert_eq!(request.vm_dir, dir.join("build"));
    assert_eq!(
        request.config.system_disk.as_ref().unwrap().path,
        t.disk_path
    );
    let guest = request.config.guest.as_ref().unwrap();
    assert_eq!(
        guest.seed_dir.as_deref(),
        Some(dir.join("build-seed").as_path())
    );
    // Without the pinned package and with network: the package manager.
    assert!(!request.restrict_network);
    assert_eq!(t.guest_agent, Some(GuestAgentSource::PackageManager));

    assert_eq!(
        env.audit(),
        [
            ("template.create".into(), true),
            ("template.build".into(), true)
        ]
    );
    assert_eq!(env.ctl.list_templates().unwrap().len(), 1);
    // By id prefix too.
    assert_eq!(env.ctl.show_template(&t.id[..6]).unwrap().id, t.id);
}

#[test]
fn offline_template_build_has_no_agent_and_its_vms_use_ssh() {
    let env = Env::new("tplo");
    let image = write_image(
        &env.user_dir(),
        "o.qcow2",
        r#"{"format": "qcow2", "virtual-size": 3221225472}"#,
    );
    *env.backend.build_seals.lock().unwrap() = Some(true);
    let mut req = template_req("deb-off", &image);
    req.offline = true;
    env.ctl.create_template(CLI, &req).unwrap();
    env.ctl.wait_for_template_builds();
    let t = env.ctl.show_template("deb-off").unwrap();
    assert_eq!(t.state, "ready", "{:?}", t.error);
    assert_eq!(t.guest_agent, Some(GuestAgentSource::None));
    assert!(
        t.source.ends_with("built without network access"),
        "{}",
        t.source
    );
    let build = env.backend.requests.lock().unwrap()[0].clone();
    assert!(build.restrict_network, "the build guest is cut off");
    let build_event = env.ctl.audit(1).unwrap().remove(0);
    assert_eq!(build_event.action, "template.build");
    let detail = build_event.detail.unwrap();
    assert!(detail.contains("no guest agent"), "{detail}");

    // Its VMs have no agent channel and are checked over SSH alone.
    env.ctl
        .create_vm_from_template(CLI, &from_template("g", "deb-off", None))
        .unwrap();
    let stored = env.ctl.show_vm("g").unwrap();
    assert!(stored.config.guest.as_ref().unwrap().agentless);
    env.ctl.start_vm(CLI, "g").unwrap();
    let request = env.backend.requests.lock().unwrap().last().unwrap().clone();
    assert_eq!(request.qga_socket, None);
    assert!(!request.restrict_network, "only builds are cut off");
    let ready = env.ctl.wait_ready("g", Some(30)).unwrap();
    assert_eq!(ready.agent_seconds, None);
    assert!(env.channel.agent_calls.lock().unwrap().is_empty());
    let g = env.ctl.show_vm("g").unwrap().guest.unwrap();
    assert_eq!(g.readiness_check, "SSH");
}

#[test]
fn only_the_pinned_agent_package_is_used() {
    use avm_guest::cloudinit::PINNED_AGENT_FILE;
    let env = Env::new("tplp");
    let dir = env._dir.0.join("guest-tools");
    std::fs::create_dir_all(&dir).unwrap();
    assert_eq!(crate::templates::pinned_agent(None).unwrap(), None);
    assert_eq!(crate::templates::pinned_agent(Some(&dir)).unwrap(), None);
    std::fs::write(dir.join(PINNED_AGENT_FILE), b"not the package").unwrap();
    let err = crate::templates::pinned_agent(Some(&dir)).unwrap_err();
    assert!(err.to_string().contains("not the pinned"), "{err}");
    assert!(
        err.to_string().contains("fetch-qemu-guest-agent-debian.sh"),
        "{err}"
    );
}

#[test]
fn template_build_without_the_seal_fails() {
    let env = Env::new("tplf");
    let t = env.build_template("broken", false);
    assert_eq!(t.state, "failed");
    let error = t.error.unwrap();
    assert!(error.contains("without sealing"), "{error}");
    assert!(
        error.contains("Cloud-init finished"),
        "serial tail: {error}"
    );
    assert_eq!(
        env.audit().last().unwrap(),
        &("template.build".into(), false)
    );
    // A failed template cannot be used, and can be deleted with its files.
    let err = env
        .ctl
        .create_vm_from_template(CLI, &from_template("v", "broken", None))
        .unwrap_err();
    assert!(matches!(err, ControllerError::InvalidState(_)), "{err}");
    let dir = env.ctl.layout().template_dir(&t.id).unwrap();
    assert!(dir.exists());
    env.ctl.delete_template(CLI, "broken").unwrap();
    assert!(!dir.exists());
    assert!(env.ctl.list_templates().unwrap().is_empty());
}

#[test]
fn template_requests_are_checked() {
    let env = Env::new("tplr");
    let image = write_image(
        &env.user_dir(),
        "i.qcow2",
        r#"{"format": "qcow2", "virtual-size": 1048576, "backing-filename": "/etc/x"}"#,
    );
    let mut windows = template_req("w", &image);
    windows.guest_os = GuestOs::Windows11;
    let mut bad_user = template_req("u", &image);
    bad_user.user = Some("Root User".into());
    let mut short = template_req("s", &image);
    short.build_timeout_secs = Some(5);
    let mut offline_windows = template_req("ow", &image);
    offline_windows.guest_os = GuestOs::Windows11;
    offline_windows.image = None;
    offline_windows.iso = Some(image.clone());
    offline_windows.firmware = None;
    offline_windows.offline = true;
    for req in [
        windows,
        offline_windows,
        bad_user,
        short,
        template_req("rel", Path::new("relative.qcow2")),
    ] {
        let err = env.ctl.create_template(CLI, &req).unwrap_err();
        assert!(matches!(err, ControllerError::Invalid { .. }), "{err}");
    }
    assert!(matches!(
        env.ctl
            .create_template(CLI, &template_req("m", &env.user_dir().join("missing")))
            .unwrap_err(),
        ControllerError::NotFound(_)
    ));
    assert!(env.ctl.list_templates().unwrap().is_empty());

    // An overlay image is refused by the build, which then fails.
    *env.backend.build_seals.lock().unwrap() = Some(true);
    env.ctl
        .create_template(CLI, &template_req("ov", &image))
        .unwrap();
    env.ctl.wait_for_template_builds();
    let t = env.ctl.show_template("ov").unwrap();
    assert_eq!(t.state, "failed");
    assert!(t.error.unwrap().contains("overlay"));
    assert!(
        env.backend.requests.lock().unwrap().is_empty(),
        "never booted"
    );
    // Names are unique.
    let err = env
        .ctl
        .create_template(CLI, &template_req("ov", &image))
        .unwrap_err();
    assert!(matches!(err, ControllerError::Conflict(_)), "{err}");
}

#[test]
fn vm_from_template_gets_an_overlay_keys_and_a_seed() {
    let env = Env::new("tplv");
    let t = env.build_template("debian", true);
    let vm = env
        .ctl
        .create_vm_from_template(CLI, &from_template("Web_1", "debian", Some(10 * GIB)))
        .unwrap();
    // The same view as `vm.show`: with the template it came from.
    assert_eq!(
        vm.guest.as_ref().and_then(|g| g.template.as_deref()),
        Some("debian")
    );
    assert_eq!(
        vm.config.firmware,
        Firmware::Bios,
        "the template's defaults"
    );
    assert_eq!(vm.disks.len(), 1);
    let disk = &vm.disks[0];
    assert_eq!(disk.size_bytes, 10 * GIB);
    assert!(
        std::fs::read_to_string(&disk.path)
            .unwrap()
            .contains("base.qcow2")
    );
    assert!(vm.not_ready.is_empty(), "{:?}", vm.not_ready);

    let guest = vm.config.guest.clone().unwrap();
    assert_eq!(guest.profile, avm_domain::GuestProfile::Linux);
    assert_eq!(guest.user, "avm");
    let vm_dir = env.ctl.layout().vm_dir(&vm.id).unwrap();
    let seed_dir = guest.seed_dir.unwrap();
    assert_eq!(seed_dir, vm_dir.join("seed"));
    let user_data = std::fs::read_to_string(seed_dir.join("user-data")).unwrap();
    let meta = std::fs::read_to_string(seed_dir.join("meta-data")).unwrap();
    assert!(meta.contains(&format!("instance-id: avm-{}", vm.id)));
    assert!(meta.contains("local-hostname: web-1"));
    // The client key is authorized, the host key is installed.
    assert!(user_data.contains("AAAAI1 avm-"), "{user_data}");
    assert!(
        user_data.contains("SECRET2"),
        "host private key in the seed"
    );
    // The client key stays in the VM directory; the host key's files do not.
    let key_path = env.ctl.layout().guest_key_path(&vm.id).unwrap();
    assert!(key_path.is_file());
    assert!(!vm_dir.join("host_key").exists());
    let access = env.ctl.store().guest_access(&vm.id).unwrap().unwrap();
    assert_eq!(access.key_path, key_path);
    assert!(access.host_public_key.contains("AAAAI2 avm-host-"));

    // The template knows its VM and cannot go while it exists.
    assert_eq!(env.ctl.show_template("debian").unwrap().vms, ["Web_1"]);
    let err = env.ctl.delete_template(CLI, "debian").unwrap_err();
    assert!(matches!(err, ControllerError::Conflict(_)), "{err}");
    // Secrets never reach the audit log.
    let events = env.ctl.audit(20).unwrap();
    assert!(
        events
            .iter()
            .all(|e| !e.detail.clone().unwrap_or_default().contains("SECRET"))
    );

    env.ctl.delete_vm(CLI, "Web_1", false).unwrap();
    assert!(!vm_dir.exists() && !disk.path.exists());
    assert!(env.ctl.store().guest_access(&vm.id).unwrap().is_none());
    env.ctl.delete_template(CLI, &t.id).unwrap();
    let actions: Vec<String> = env.audit().into_iter().map(|(a, _)| a).collect();
    assert_eq!(
        actions,
        [
            "template.create",
            "template.build",
            "vm.create",
            "template.delete",
            "vm.delete",
            "template.delete"
        ]
    );
}

#[test]
fn vm_from_template_failures_leave_nothing_behind() {
    let env = Env::new("tplx");
    env.build_template("debian", true);
    // Smaller than the template's disk.
    let err = env
        .ctl
        .create_vm_from_template(CLI, &from_template("a", "debian", Some(GIB)))
        .unwrap_err();
    assert!(matches!(err, ControllerError::Invalid { .. }), "{err}");
    // No ssh-keygen.
    *env.keys.fail.lock().unwrap() = true;
    let err = env
        .ctl
        .create_vm_from_template(CLI, &from_template("b", "debian", None))
        .unwrap_err();
    assert!(err.to_string().contains("ssh-keygen"), "{err}");
    *env.keys.fail.lock().unwrap() = false;
    // qemu-img fails.
    env.fail_images("qemu-img: boom");
    let err = env
        .ctl
        .create_vm_from_template(CLI, &from_template("c", "debian", None))
        .unwrap_err();
    assert!(matches!(err, ControllerError::Failed(_)), "{err}");
    assert!(env.ctl.list_vms(false).unwrap().is_empty());
    assert!(env.ctl.list_disks().unwrap().is_empty());
    let vms_dir = env.ctl.layout().root().join("vms");
    let left: Vec<_> = std::fs::read_dir(&vms_dir)
        .map(|d| d.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    assert!(left.is_empty(), "{left:?}");
    // Unknown templates.
    let err = env
        .ctl
        .create_vm_from_template(CLI, &from_template("d", "nope", None))
        .unwrap_err();
    assert!(matches!(err, ControllerError::NotFound(_)), "{err}");
}

#[test]
fn reopening_fails_unfinished_template_builds() {
    let env = Env::new("tplc");
    // A build that never ends, abandoned like a killed avmd.
    let image = write_image(
        &env.user_dir(),
        "i.qcow2",
        r#"{"format": "qcow2", "virtual-size": 1048576}"#,
    );
    let mut store = env.ctl.store();
    let id = store.new_id().unwrap();
    store
        .insert_template(&avm_storage::NewTemplate {
            id,
            name: "half".into(),
            guest_os: GuestOs::Linux,
            disk_path: image.clone(),
            config: avm_domain::VmConfig::with_defaults("half", GuestOs::Linux),
            guest_user: "avm".into(),
            source: "test".into(),
            parent_id: None,
            setup_sha256: None,
        })
        .unwrap();
    drop(store);
    let (ctl, _) = Controller::open(
        env.ctl.layout().clone(),
        Box::new(Arc::new(FakeImages::default())),
        Arc::new(FakeBackend::default()),
        Box::new(Arc::new(FakeRuntimes::default())),
        env._dir.0.join("run2"),
    )
    .unwrap();
    let t = ctl.show_template("half").unwrap();
    assert_eq!(t.state, "failed");
    let event = &ctl.audit(1).unwrap()[0];
    assert_eq!(event.action, "template.mark_failed");
}

// ---- Guest readiness (Phase 2 slice 3) ------------------------------------

#[test]
fn guest_vms_get_a_channel_and_become_ready() {
    let env = Env::new("rdy");
    env.build_template("debian", true);
    let vm = env
        .ctl
        .create_vm_from_template(CLI, &from_template("g", "debian", None))
        .unwrap();
    // Not running yet.
    let err = env.ctl.wait_ready("g", Some(5)).unwrap_err();
    assert!(matches!(err, ControllerError::InvalidState(_)), "{err}");

    let shown = env.ctl.start_vm(CLI, "g").unwrap();
    let request = env.backend.requests.lock().unwrap().last().unwrap().clone();
    let port = request.ssh_forward_port.unwrap();
    assert_eq!(shown.ssh_port, Some(port));
    assert_eq!(request.qga_socket, Some(request.run_dir.join("qga.sock")));

    // Two failed probes, then success.
    *env.channel.ssh.lock().unwrap() = vec![
        Err("no SSH server answers".into()),
        Err("no SSH server answers".into()),
        Ok(()),
    ];
    let ready = env.ctl.wait_ready("g", Some(30)).unwrap();
    assert_eq!(ready.id, vm.id);
    assert_eq!(ready.ssh_port, Some(port));
    assert!(ready.agent_seconds.is_some());
    assert_eq!(
        *env.channel.agent_calls.lock().unwrap(),
        [request.run_dir.join("qga.sock")]
    );
    let targets = env.channel.targets.lock().unwrap().clone();
    assert_eq!(targets.len(), 3);
    let t = &targets[0];
    assert_eq!((t.user.as_str(), t.port), ("avm", port));
    assert_eq!(t.key_path, env.ctl.layout().guest_key_path(&vm.id).unwrap());
    // `vm show` has the guest, its template and the successful check.
    let g = env.ctl.show_vm("g").unwrap().guest.unwrap();
    assert_eq!(g.template.as_deref(), Some("debian"));
    assert_eq!(g.readiness_check, "QEMU Guest Agent, then SSH");
    let r = g.readiness.unwrap();
    assert!(r.ready && r.error.is_none() && r.hint.is_none());
    let pinned = std::fs::read_to_string(&t.known_hosts).unwrap();
    assert!(
        pinned.starts_with(&format!(
            "[127.0.0.1]:{port} ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI2"
        )),
        "{pinned}"
    );
    // Waiting is not audited; the start is.
    assert!(!env.audit().iter().any(|(a, _)| a.contains("ready")));
}

#[test]
fn a_guest_that_never_answers_gets_a_reason() {
    let env = Env::new("rdyf");
    env.build_template("debian", true);
    env.ctl
        .create_vm_from_template(CLI, &from_template("g", "debian", None))
        .unwrap();
    env.ctl.start_vm(CLI, "g").unwrap();
    *env.channel.ssh.lock().unwrap() = vec![Err("no SSH server answers on port 22".into())];
    let started = Instant::now();
    let err = env.ctl.wait_ready("g", Some(2)).unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(5));
    let text = err.to_string();
    assert!(matches!(err, ControllerError::Failed(_)), "{text}");
    assert!(
        text.contains("no SSH connection within 2 s: no SSH server answers"),
        "{text}"
    );
    let shown = env.ctl.show_vm("g").unwrap();
    assert_eq!(shown.last_error.unwrap().message, text);
    // `vm show` explains it: the reason and what to look at.
    let r = shown.guest.unwrap().readiness.unwrap();
    assert!(!r.ready);
    assert!(r.error.unwrap().starts_with("no SSH connection within 2 s"));
    let hint = r.hint.unwrap();
    assert!(
        hint.contains("avm console g") && hint.contains("sshd"),
        "{hint}"
    );

    // The agent is checked first.
    *env.channel.agent.lock().unwrap() = Some("guest agent did not respond".into());
    let err = env.ctl.wait_ready("g", Some(1)).unwrap_err().to_string();
    assert!(err.contains("QEMU Guest Agent did not answer"), "{err}");
    let hint = env
        .ctl
        .show_vm("g")
        .unwrap()
        .guest
        .unwrap()
        .readiness
        .unwrap()
        .hint
        .unwrap();
    assert!(hint.contains("--log serial"), "{hint}");
    // A later successful check clears that error, and only that kind.
    *env.channel.agent.lock().unwrap() = None;
    *env.channel.ssh.lock().unwrap() = vec![Ok(())];
    env.ctl.wait_ready("g", Some(5)).unwrap();
    assert!(env.ctl.show_vm("g").unwrap().last_error.is_none());
    let id = env.ctl.show_vm("g").unwrap().id;
    env.ctl
        .store()
        .set_vm_last_error(&id, "QEMU crashed")
        .unwrap();
    env.ctl.wait_ready("g", Some(5)).unwrap();
    assert_eq!(
        env.ctl.show_vm("g").unwrap().last_error.unwrap().message,
        "QEMU crashed"
    );
    // A new run starts unchecked; a stopped VM shows no check.
    env.ctl.force_stop_vm(CLI, "g").unwrap();
    assert!(
        env.ctl
            .show_vm("g")
            .unwrap()
            .guest
            .unwrap()
            .readiness
            .is_none()
    );
    assert!(matches!(
        env.ctl.wait_ready("g", Some(0)),
        Err(ControllerError::Invalid { .. })
    ));
}

#[test]
fn plain_vms_have_no_guest_channel() {
    let env = Env::new("rdyn");
    env.ctl.create_vm(CLI, &create("p", Some(GIB))).unwrap();
    let shown = env.ctl.start_vm(CLI, "p").unwrap();
    assert_eq!(shown.ssh_port, None);
    assert!(env.ctl.show_vm("p").unwrap().guest.is_none());
    let request = env.backend.requests.lock().unwrap()[0].clone();
    assert_eq!((request.ssh_forward_port, request.qga_socket), (None, None));
    let err = env.ctl.wait_ready("p", None).unwrap_err();
    assert!(err.to_string().contains("no guest integration"), "{err}");
}

// ---- Guest commands (Phase 2 slice 4) -------------------------------------

/// A running VM from a template, named `g`.
fn running_guest(tag: &str) -> Env {
    let env = Env::new(tag);
    env.build_template("debian", true);
    env.ctl
        .create_vm_from_template(CLI, &from_template("g", "debian", None))
        .unwrap();
    env.ctl.start_vm(CLI, "g").unwrap();
    env
}

fn exec_req(program: &str, args: &[&str]) -> GuestExec {
    GuestExec {
        vm: "g".into(),
        program: program.into(),
        args: args.iter().map(|a| (*a).to_owned()).collect(),
        cwd: None,
        env: std::collections::BTreeMap::new(),
        timeout_secs: Some(10),
        stream: false,
        shell: None,
    }
}

fn decode(view: &OutputView) -> Vec<u8> {
    avm_guest::encoding::base64_decode(view.base64.as_deref().unwrap()).unwrap()
}

#[test]
fn guest_commands_return_output_and_exit_code() {
    let env = running_guest("exec");
    *env.channel.exec.lock().unwrap() = FakeExec {
        stdout: b"hello\n".to_vec(),
        stderr: b"warn\n".to_vec(),
        code: Some(3),
        hang: false,
        ..FakeExec::default()
    };
    let mut req = exec_req("printf", &["%s", "secret-token"]);
    req.cwd = Some("/srv".into());
    req.env.insert("TOKEN".into(), "hunter2".into());
    let mut events = Vec::new();
    let result = env
        .ctl
        .exec_guest(CLI, &req, &mut |e| {
            events.push(e.clone());
            true
        })
        .unwrap();
    assert_eq!(result.outcome, ExecOutcome::Exited);
    assert_eq!(result.exit_code, Some(3));
    assert_eq!(decode(&result.stdout), b"hello\n");
    assert_eq!(decode(&result.stderr), b"warn\n");
    assert_eq!((result.stdout.bytes, result.stdout.truncated), (6, false));
    // Not streamed: only the start event.
    assert!(matches!(&events[..], [ExecEvent::Started { exec_id }] if *exec_id == result.exec_id));

    // The guest gets the wrapped, word-quoted command.
    let cmd = env.channel.spawned.lock().unwrap()[0].clone();
    assert_eq!(cmd.program, "/bin/sh");
    assert_eq!(
        &cmd.args[2..],
        [
            "avm-exec",
            "/srv",
            "env",
            "TOKEN=hunter2",
            "printf",
            "%s",
            "secret-token"
        ]
    );
    // The audit log has the program and the count, nothing else.
    let event = &env.ctl.audit(1).unwrap()[0];
    assert_eq!(event.action, "guest.exec");
    assert!(event.ok);
    let detail = event.detail.clone().unwrap();
    assert!(
        detail.contains("program \"printf\", 2 argument(s), exited with code 3"),
        "{detail}"
    );
    assert!(!detail.contains("secret") && !detail.contains("hunter2") && !detail.contains("srv"));
    assert_eq!(env.ctl.active_execs(), 0);
}

#[test]
fn guest_output_streams_and_is_capped() {
    let env = running_guest("execs");
    let big = vec![b'x'; MAX_KEPT_OUTPUT + 100_000];
    *env.channel.exec.lock().unwrap() = FakeExec {
        stdout: big.clone(),
        stderr: Vec::new(),
        code: Some(0),
        hang: false,
        ..FakeExec::default()
    };
    let mut streamed = Vec::new();
    let mut req = exec_req("yes", &[]);
    req.stream = true;
    let result = env
        .ctl
        .exec_guest(CLI, &req, &mut |e| {
            if let ExecEvent::Output { stream, data, .. } = e {
                assert_eq!(*stream, OutputStream::Stdout);
                streamed.extend_from_slice(data);
            }
            true
        })
        .unwrap();
    assert_eq!(streamed, big, "everything is streamed");
    assert_eq!(result.stdout.bytes, big.len() as u64);
    assert!(result.stdout.truncated);
    assert!(
        result.stdout.base64.is_none(),
        "streamed output is not repeated"
    );

    // Not streamed: the result keeps the first 16 MiB.
    req.stream = false;
    let result = env.ctl.exec_guest(CLI, &req, &mut |_| true).unwrap();
    assert_eq!(decode(&result.stdout).len(), MAX_KEPT_OUTPUT);
    assert!(result.stdout.truncated);
}

#[test]
fn guest_commands_time_out_and_can_be_cancelled() {
    let env = running_guest("exect");
    *env.channel.exec.lock().unwrap() = FakeExec {
        stdout: b"started\n".to_vec(),
        stderr: Vec::new(),
        code: None,
        hang: true,
        ..FakeExec::default()
    };
    let mut req = exec_req("sleep", &["1000"]);
    req.timeout_secs = Some(1);
    let started = Instant::now();
    let result = env.ctl.exec_guest(CLI, &req, &mut |_| true).unwrap();
    assert_eq!(result.outcome, ExecOutcome::TimedOut);
    assert_eq!(result.exit_code, None);
    assert_eq!(decode(&result.stdout), b"started\n");
    assert!(started.elapsed() < Duration::from_secs(4));
    assert_eq!(env.audit().last().unwrap(), &("guest.exec".into(), false));

    // Cancelled from another caller.
    req.timeout_secs = Some(60);
    let exec_id = Arc::new(Mutex::new(None::<String>));
    let result = std::thread::scope(|scope| {
        let id = Arc::clone(&exec_id);
        let ctl = &env.ctl;
        scope.spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Some(id) = id.lock().unwrap().clone() {
                    ctl.cancel_exec(CLI, &id).unwrap();
                    return;
                }
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        let id = Arc::clone(&exec_id);
        env.ctl
            .exec_guest(CLI, &req, &mut |e| {
                if let ExecEvent::Started { exec_id } = e {
                    *id.lock().unwrap() = Some(exec_id.clone());
                }
                true
            })
            .unwrap()
    });
    assert_eq!(result.outcome, ExecOutcome::Cancelled);
    let actions = env.audit();
    assert!(
        actions.contains(&("guest.cancel".into(), true)),
        "{actions:?}"
    );
    assert!(matches!(
        env.ctl.cancel_exec(CLI, &result.exec_id),
        Err(ControllerError::NotFound(_))
    ));

    // A streaming caller that goes away ends the command.
    req.stream = true;
    let result = env
        .ctl
        .exec_guest(CLI, &req, &mut |e| !matches!(e, ExecEvent::Output { .. }))
        .unwrap();
    assert_eq!(result.outcome, ExecOutcome::Disconnected);
    assert_eq!(env.ctl.active_execs(), 0);
}

#[test]
fn ssh_failures_and_bad_requests_are_errors() {
    let env = running_guest("exece");
    *env.channel.exec.lock().unwrap() = FakeExec {
        stdout: Vec::new(),
        stderr: b"kex_exchange_identification: read: Connection reset by peer\r\n".to_vec(),
        code: Some(255),
        hang: false,
        ..FakeExec::default()
    };
    let err = env
        .ctl
        .exec_guest(CLI, &exec_req("true", &[]), &mut |_| true)
        .unwrap_err()
        .to_string();
    assert!(err.contains("no SSH server answers"), "{err}");
    // A command that itself exits with 255 is just that.
    env.channel.exec.lock().unwrap().stderr = b"my own error\n".to_vec();
    let result = env
        .ctl
        .exec_guest(CLI, &exec_req("false", &[]), &mut |_| true)
        .unwrap();
    assert_eq!(result.exit_code, Some(255));

    let mut bad = exec_req("true", &[]);
    bad.env.insert("NOT-OK".into(), "1".into());
    assert!(matches!(
        env.ctl.exec_guest(CLI, &bad, &mut |_| true),
        Err(ControllerError::Invalid { .. })
    ));
    let mut stopped = exec_req("true", &[]);
    stopped.vm = "nope".into();
    assert!(matches!(
        env.ctl.exec_guest(CLI, &stopped, &mut |_| true),
        Err(ControllerError::NotFound(_))
    ));
    let failed: Vec<_> = env
        .audit()
        .into_iter()
        .filter(|(a, ok)| a == "guest.exec" && !ok)
        .collect();
    assert_eq!(failed.len(), 3);
}

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("avm-xfer-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A tar stream as GNU tar in the guest would send it for `out`.
fn guest_stream(entries: &[(&str, Option<&[u8]>)]) -> Vec<u8> {
    let mut w = avm_guest::tar::Writer::new(Vec::new());
    for (path, data) in entries {
        match data {
            None => w.dir(path, 0o755, 1_700_000_000).unwrap(),
            Some(d) => w
                .file(path, 0o644, 1_700_000_000, d.len() as u64, *d)
                .unwrap(),
        }
    }
    let mut bytes = w.finish().unwrap();
    bytes.resize(bytes.len() + 10240, 0); // record padding
    bytes
}

fn no_progress(_: crate::TransferProgress) -> bool {
    true
}

#[test]
fn uploads_send_a_tar_stream_to_the_guest() {
    let env = running_guest("upl");
    let src = scratch("upl");
    std::fs::create_dir_all(src.join("proj/src")).unwrap();
    std::fs::create_dir_all(src.join("proj/target")).unwrap();
    std::fs::write(src.join("proj/src/main.rs"), b"fn main() {}").unwrap();
    std::fs::write(src.join("proj/target/big"), vec![1u8; 1000]).unwrap();
    std::fs::write(src.join("proj/ü leer"), b"").unwrap();
    *env.channel.exec.lock().unwrap() = FakeExec {
        code: Some(0),
        ..FakeExec::default()
    };
    let req = crate::GuestUpload {
        vm: "g".into(),
        source: src.join("proj"),
        dest: "work/p".into(),
        exclude: vec!["target".into()],
        timeout_secs: None,
    };
    let r = env
        .ctl
        .upload_to_guest(CLI, &req, &mut no_progress)
        .unwrap();
    assert_eq!(
        (r.kind, r.files, r.directories, r.bytes, r.excluded),
        ("directory", 2, 2, 12, 1)
    );
    let cmd = env.channel.spawned.lock().unwrap()[0].clone();
    assert_eq!(cmd.args.last().unwrap(), "work");
    assert!(cmd.args[1].contains("tar -x"));
    // The stream names everything below `p`, with the contents.
    let sent = env.channel.input.0.lock().unwrap().clone();
    let mut got = Vec::new();
    avm_guest::tar::Reader::new(&sent[..])
        .for_each(&mut |e, data| {
            let mut buf = Vec::new();
            data.read_to_end(&mut buf).unwrap();
            got.push((e.path.clone(), buf));
            Ok(())
        })
        .unwrap();
    let names: Vec<_> = got.iter().map(|(p, _)| p.as_str()).collect();
    assert_eq!(names, ["p", "p/src", "p/src/main.rs", "p/ü leer"]);
    assert_eq!(got[2].1, b"fn main() {}");
    let event = &env.ctl.audit(1).unwrap()[0];
    assert_eq!(event.action, "guest.upload");
    assert!(event.ok);
    let detail = event.detail.as_deref().unwrap();
    assert!(
        detail.contains("2 file(s)") && !detail.contains("main.rs"),
        "{detail}"
    );

    // Refused before anything runs.
    let mut bad = req.clone();
    bad.source = PathBuf::from("relative/path");
    assert!(
        env.ctl
            .upload_to_guest(CLI, &bad, &mut no_progress)
            .is_err()
    );
    let mut bad = req.clone();
    bad.dest = "a/..".into();
    assert!(
        env.ctl
            .upload_to_guest(CLI, &bad, &mut no_progress)
            .is_err()
    );
    assert_eq!(env.channel.spawned.lock().unwrap().len(), 1);
    // A failing guest tar is reported with its message.
    *env.channel.exec.lock().unwrap() = FakeExec {
        stderr: b"tar: p: Cannot mkdir: Permission denied\n".to_vec(),
        code: Some(2),
        ..FakeExec::default()
    };
    let e = env
        .ctl
        .upload_to_guest(CLI, &req, &mut no_progress)
        .unwrap_err();
    assert!(e.to_string().contains("Permission denied"), "{e}");
    assert!(!env.ctl.audit(1).unwrap()[0].ok);
    std::fs::remove_dir_all(&src).unwrap();
}

#[test]
fn downloads_land_only_where_they_may() {
    let env = running_guest("dnl");
    let host = scratch("dnl");
    let stream = guest_stream(&[
        ("out", None),
        ("out/a.txt", Some(b"alpha")),
        ("out/sub", None),
        ("out/sub/b.bin", Some(&[0u8, 1, 2])),
    ]);
    let set = |stdout: Vec<u8>, code: i32, stderr: &[u8]| {
        *env.channel.exec.lock().unwrap() = FakeExec {
            stdout,
            stderr: stderr.to_vec(),
            code: Some(code),
            hang: false,
            ..FakeExec::default()
        };
    };
    set(stream.clone(), 0, b"");
    let req = crate::GuestDownload {
        vm: "g".into(),
        source: "build/out".into(),
        dest: host.join("copy"),
        force: false,
        timeout_secs: None,
    };
    let r = env
        .ctl
        .download_from_guest(CLI, &req, &mut no_progress)
        .unwrap();
    assert_eq!(
        (r.kind, r.files, r.directories, r.bytes),
        ("directory", 2, 2, 8)
    );
    assert_eq!(std::fs::read(host.join("copy/a.txt")).unwrap(), b"alpha");
    assert_eq!(
        std::fs::read(host.join("copy/sub/b.bin")).unwrap(),
        [0, 1, 2]
    );
    let cmd = env.channel.spawned.lock().unwrap()[0].clone();
    assert_eq!(&cmd.args[cmd.args.len() - 2..], ["build", "out"]);
    let mtime = std::fs::metadata(host.join("copy/a.txt"))
        .unwrap()
        .modified()
        .unwrap();
    assert_eq!(
        mtime,
        std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000)
    );
    assert_eq!(env.ctl.audit(1).unwrap()[0].action, "guest.download");

    // Not into a non-empty directory without force; with force it merges.
    let e = env
        .ctl
        .download_from_guest(CLI, &req, &mut no_progress)
        .unwrap_err();
    assert!(e.to_string().contains("not empty"), "{e}");
    let forced = crate::GuestDownload {
        force: true,
        ..req.clone()
    };
    env.ctl
        .download_from_guest(CLI, &forced, &mut no_progress)
        .unwrap();
    // An empty directory is fine.
    std::fs::create_dir(host.join("empty")).unwrap();
    let into_empty = crate::GuestDownload {
        dest: host.join("empty"),
        ..req.clone()
    };
    env.ctl
        .download_from_guest(CLI, &into_empty, &mut no_progress)
        .unwrap();
    assert!(host.join("empty/sub/b.bin").is_file());
    // A missing parent is refused.
    let orphan = crate::GuestDownload {
        dest: host.join("no/such/dir"),
        ..req.clone()
    };
    assert!(
        env.ctl
            .download_from_guest(CLI, &orphan, &mut no_progress)
            .is_err()
    );

    // A stream that climbs out or names something else is refused, and
    // what the download created is removed again.
    for evil in [
        guest_stream(&[("out", None), ("other/x", Some(b"x"))]),
        guest_stream(&[("out", None), ("out/../../x", Some(b"x"))]),
    ] {
        set(evil, 0, b"");
        let fresh = crate::GuestDownload {
            dest: host.join("fresh"),
            ..req.clone()
        };
        assert!(
            env.ctl
                .download_from_guest(CLI, &fresh, &mut no_progress)
                .is_err()
        );
        assert!(!host.join("fresh").exists());
        assert!(!host.join("x").exists());
    }
    // A symlink inside the target is never written through.
    #[cfg(unix)]
    {
        set(stream.clone(), 0, b"");
        std::fs::create_dir(host.join("linked")).unwrap();
        std::fs::create_dir(host.join("elsewhere")).unwrap();
        std::os::unix::fs::symlink(host.join("elsewhere"), host.join("linked/sub")).unwrap();
        let linked = crate::GuestDownload {
            dest: host.join("linked"),
            force: true,
            ..req.clone()
        };
        let e = env
            .ctl
            .download_from_guest(CLI, &linked, &mut no_progress)
            .unwrap_err();
        assert!(e.to_string().contains("symlink"), "{e}");
        assert!(!host.join("elsewhere/b.bin").exists());
    }
    // The guest's tar error is the message; nothing is left behind.
    set(
        guest_stream(&[]),
        2,
        b"tar: out: Cannot stat: No such file or directory\n",
    );
    let missing = crate::GuestDownload {
        dest: host.join("m"),
        ..req.clone()
    };
    let e = env
        .ctl
        .download_from_guest(CLI, &missing, &mut no_progress)
        .unwrap_err();
    assert!(e.to_string().contains("No such file"), "{e}");
    assert!(!host.join("m").exists());
    // A single file becomes `dest`.
    set(guest_stream(&[("log.txt", Some(b"line\n"))]), 0, b"");
    let file = crate::GuestDownload {
        source: "/var/log.txt".into(),
        dest: host.join("got.txt"),
        ..req.clone()
    };
    let r = env
        .ctl
        .download_from_guest(CLI, &file, &mut no_progress)
        .unwrap();
    assert_eq!((r.kind, r.files), ("file", 1));
    assert_eq!(std::fs::read(host.join("got.txt")).unwrap(), b"line\n");
    assert!(
        env.ctl
            .download_from_guest(CLI, &file, &mut no_progress)
            .is_err()
    );
    std::fs::remove_dir_all(&host).unwrap();
}

/// When the host side of a download fails, the guest's tar fails too (its
/// output was cut). The host's reason is the error, not the guest's.
#[test]
fn a_host_error_wins_over_the_guest_tar_error() {
    let env = running_guest("dhe");
    let host = scratch("dhe");
    *env.channel.exec.lock().unwrap() = FakeExec {
        // `out/a` is a file, then a directory: the host cannot make it.
        stdout: guest_stream(&[
            ("out", None),
            ("out/a", Some(b"x")),
            ("out/a/x", Some(b"y")),
        ]),
        stderr: b"tar: write error: Broken pipe\n".to_vec(),
        code: Some(2),
        ..FakeExec::default()
    };
    let req = crate::GuestDownload {
        vm: "g".into(),
        source: "out".into(),
        dest: host.join("copy"),
        force: false,
        timeout_secs: None,
    };
    let e = env
        .ctl
        .download_from_guest(CLI, &req, &mut no_progress)
        .unwrap_err()
        .to_string();
    assert!(e.contains("exists and is not a directory"), "{e}");
    assert!(!e.contains("Broken pipe"), "{e}");
    assert!(!host.join("copy").exists());
    // A damaged stream still defers to the guest's own error.
    *env.channel.exec.lock().unwrap() = FakeExec {
        stdout: b"not a tar stream".to_vec(),
        stderr: b"tar: out: Cannot open: Permission denied\n".to_vec(),
        code: Some(2),
        ..FakeExec::default()
    };
    let e = env
        .ctl
        .download_from_guest(CLI, &req, &mut no_progress)
        .unwrap_err()
        .to_string();
    assert!(e.contains("Permission denied"), "{e}");
    std::fs::remove_dir_all(&host).unwrap();
}

#[test]
fn transfers_time_out_and_notice_a_caller_that_left() {
    let env = running_guest("xto");
    let host = scratch("xto");
    *env.channel.exec.lock().unwrap() = FakeExec {
        stdout: Vec::new(),
        stderr: Vec::new(),
        code: Some(0),
        hang: true,
        ..FakeExec::default()
    };
    let req = crate::GuestDownload {
        vm: "g".into(),
        source: "out".into(),
        dest: host.join("copy"),
        force: false,
        timeout_secs: Some(1),
    };
    let started = std::time::Instant::now();
    let e = env
        .ctl
        .download_from_guest(CLI, &req, &mut no_progress)
        .unwrap_err();
    assert!(e.to_string().contains("timed out"), "{e}");
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(!host.join("copy").exists());
    assert!(!env.ctl.audit(1).unwrap()[0].ok);
    // The first progress notification finds the caller gone.
    let req = crate::GuestDownload {
        timeout_secs: Some(60),
        ..req
    };
    let started = std::time::Instant::now();
    let e = env
        .ctl
        .download_from_guest(CLI, &req, &mut |_| false)
        .unwrap_err();
    assert!(e.to_string().contains("caller went away"), "{e}");
    assert!(started.elapsed() < Duration::from_secs(10));
    std::fs::remove_dir_all(&host).unwrap();
}

/// A small upload is written into the session before the guest reads it; a
/// guest that is slow to start its tar (a Windows guest right after boot)
/// gets the transfer's time, not only the short end grace.
#[test]
fn an_upload_waits_for_a_slow_guest() {
    let env = running_guest("uslow");
    let src = scratch("uslow");
    std::fs::create_dir_all(src.join("proj")).unwrap();
    std::fs::write(src.join("proj/a.txt"), b"a").unwrap();
    let req = crate::GuestUpload {
        vm: "g".into(),
        source: src.join("proj"),
        dest: "p".into(),
        exclude: Vec::new(),
        timeout_secs: Some(60),
    };
    // The guest ends well after the end grace (300 ms in tests).
    *env.channel.exec.lock().unwrap() = FakeExec {
        code: Some(0),
        delay: Duration::from_millis(1500),
        ..FakeExec::default()
    };
    let r = env
        .ctl
        .upload_to_guest(CLI, &req, &mut no_progress)
        .unwrap();
    assert_eq!(r.files, 1);
    // A guest that never ends still times out, and a caller that left is
    // still noticed while waiting for it.
    *env.channel.exec.lock().unwrap() = FakeExec {
        code: Some(0),
        hang: true,
        ..FakeExec::default()
    };
    let started = std::time::Instant::now();
    let quick = crate::GuestUpload {
        timeout_secs: Some(1),
        ..req.clone()
    };
    let e = env
        .ctl
        .upload_to_guest(CLI, &quick, &mut no_progress)
        .unwrap_err();
    assert!(e.to_string().contains("timed out"), "{e}");
    assert!(started.elapsed() < Duration::from_secs(5));
    let started = std::time::Instant::now();
    let e = env
        .ctl
        .upload_to_guest(CLI, &req, &mut |_| false)
        .unwrap_err();
    assert!(e.to_string().contains("caller went away"), "{e}");
    assert!(started.elapsed() < Duration::from_secs(10));
    std::fs::remove_dir_all(&src).unwrap();
}
// ---- Windows templates (Phase 2 slice 6) ----------------------------------

fn windows_req(name: &str, iso: &Path) -> CreateTemplate {
    CreateTemplate {
        name: name.into(),
        guest_os: GuestOs::Windows11,
        image: None,
        iso: Some(iso.to_path_buf()),
        edition: None,
        firmware: None,
        user: None,
        build_timeout_secs: None,
        offline: false,
        boot_menu_enter: None,
        ready_text: None,
        login_user: None,
        login_password: None,
        from: None,
        from_vm: None,
        setup: None,
        shell: None,
        vcpus: None,
        memory_mib: None,
        disk_size_bytes: None,
    }
}

#[test]
fn windows_template_build_installs_and_records_the_host_key() {
    let env = Env::new("tplw");
    *env.backend.windows_setup.lock().unwrap() = Some(FakeWindowsSetup {
        reboots: 2,
        fails: false,
    });
    *env.backend.relaunches.lock().unwrap() = true;
    let iso = write_image(&env.user_dir(), "win.iso", "not really an ISO");
    let t = env
        .ctl
        .create_template(CLI, &windows_req("win", &iso))
        .unwrap();
    assert_eq!(t.state, "building");
    env.ctl.wait_for_template_builds();
    let t = env.ctl.show_template("win").unwrap();
    assert_eq!(t.state, "ready", "{:?}", t.error);
    assert_eq!(t.guest_os, GuestOs::Windows11);
    assert_eq!(t.size_bytes, Some(64 * GIB));
    // The fake host has neither TPM nor SMM: Setup's checks are bypassed,
    // and the template says that this is unsupported.
    assert_eq!(t.firmware, Firmware::Uefi);
    assert!(t.source.contains("unsupported"), "{}", t.source);
    assert!(t.source.contains("Windows 11 Pro"), "{}", t.source);

    // Three launches: two reboots end QEMU (WHPX), the third finishes.
    let requests = env.backend.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 3);
    let first = &requests[0];
    let volume = first.setup_volume.as_ref().unwrap();
    assert_eq!(volume.label, "AVMSETUP");
    assert_eq!(first.config.cdroms, std::slice::from_ref(&iso));
    assert_eq!(first.config.boot, avm_domain::BootDevice::Cdrom);
    assert_eq!(first.config.system_disk.as_ref().unwrap().path, t.disk_path);
    assert!(first.config.guest.is_none());
    let answers = env.backend.answer_files.lock().unwrap().clone();
    assert!(answers[0].contains("Windows 11 Pro"));
    assert!(answers[0].contains("BypassTPMCheck"));

    // The answer file (it holds the password) and the build's firmware
    // state are gone; the logs of earlier boots and the client key stay.
    let dir = env.ctl.layout().template_dir(&t.id).unwrap();
    assert!(!volume.dir.exists());
    assert!(dir.join("build/serial-boot1.log").is_file());
    assert!(dir.join("guest_key").is_file());
    assert!(
        std::fs::metadata(&t.disk_path)
            .unwrap()
            .permissions()
            .readonly()
    );
    assert_eq!(
        env.audit(),
        [
            ("template.create".into(), true),
            ("template.build".into(), true)
        ]
    );

    // A VM from it: an overlay, the template's client key, the shared
    // host key, no cloud-init seed.
    let vm = env
        .ctl
        .create_vm_from_template(CLI, &from_template("w1", "win", None))
        .unwrap();
    let guest = vm.config.guest.as_ref().unwrap();
    assert_eq!(guest.profile, avm_domain::GuestProfile::Windows);
    assert!(guest.seed_dir.is_none());
    let access = env.ctl.store().guest_access(&vm.id).unwrap().unwrap();
    assert_eq!(access.host_public_key, FAKE_WINDOWS_HOST_KEY);
    assert_eq!(
        std::fs::read(&access.key_path).unwrap(),
        std::fs::read(dir.join("guest_key")).unwrap()
    );
    assert_eq!(vm.config.firmware, Firmware::Uefi);
    assert_eq!(env.ctl.show_template("win").unwrap().vms, ["w1"]);
}

#[test]
fn a_failed_windows_setup_fails_the_build() {
    let env = Env::new("tplwf");
    *env.backend.windows_setup.lock().unwrap() = Some(FakeWindowsSetup {
        reboots: 0,
        fails: true,
    });
    let iso = write_image(&env.user_dir(), "win.iso", "iso");
    env.ctl
        .create_template(CLI, &windows_req("win", &iso))
        .unwrap();
    env.ctl.wait_for_template_builds();
    let t = env.ctl.show_template("win").unwrap();
    assert_eq!(t.state, "failed");
    let error = t.error.unwrap();
    assert!(
        error.contains("OpenSSH Server could not be installed"),
        "{error}"
    );
    assert!(env.backend.last_machine().lock().unwrap().killed);
    let dir = env.ctl.layout().template_dir(&t.id).unwrap();
    assert!(!dir.join("build/setup").exists());
    assert_eq!(
        env.audit().last().unwrap(),
        &("template.build".into(), false)
    );
}

#[test]
fn windows_template_requests_are_checked() {
    let env = Env::new("tplwr");
    let iso = write_image(&env.user_dir(), "win.iso", "iso");
    let mut no_iso = windows_req("a", &iso);
    no_iso.iso = None;
    let mut with_image = windows_req("b", &iso);
    with_image.image = Some(iso.clone());
    let mut win10 = windows_req("c", &iso);
    win10.guest_os = GuestOs::Windows10;
    let mut edition = windows_req("d", &iso);
    edition.edition = Some("Pro\"/><x".into());
    let mut user = windows_req("e", &iso);
    user.user = Some("a_b".into());
    let mut bios = windows_req("f", &iso);
    bios.firmware = Some(Firmware::Bios);
    // The fake host is Windows: no TPM, no Secure Boot.
    let mut secure = windows_req("g", &iso);
    secure.firmware = Some(Firmware::UefiSecureBootTpm);
    let mut linux_iso = template_req("h", &iso);
    linux_iso.iso = Some(iso.clone());
    for req in [
        no_iso, with_image, win10, edition, user, bios, secure, linux_iso,
    ] {
        let err = env.ctl.create_template(CLI, &req).unwrap_err();
        assert!(matches!(err, ControllerError::Invalid { .. }), "{err}");
    }
    assert!(matches!(
        env.ctl
            .create_template(CLI, &windows_req("m", &env.user_dir().join("missing.iso")))
            .unwrap_err(),
        ControllerError::NotFound(_)
    ));
    assert!(env.ctl.list_templates().unwrap().is_empty());
    assert!(env.backend.requests.lock().unwrap().is_empty());
}

// ---- Windows guests in exec and transfer (Phase 2 slice 7) ----------------

/// A running VM `g` from a Windows template.
fn running_windows_guest(tag: &str) -> Env {
    let env = Env::new(tag);
    *env.backend.windows_setup.lock().unwrap() = Some(FakeWindowsSetup {
        reboots: 0,
        fails: false,
    });
    let iso = write_image(&env.user_dir(), "win.iso", "not really an ISO");
    env.ctl
        .create_template(CLI, &windows_req("win", &iso))
        .unwrap();
    env.ctl.wait_for_template_builds();
    env.ctl
        .create_vm_from_template(CLI, &from_template("g", "win", None))
        .unwrap();
    env.ctl.start_vm(CLI, "g").unwrap();
    env
}

/// The values a Windows guest got with its script, by name, and the rest of
/// the session's input.
fn windows_values(env: &Env) -> (BTreeMap<String, String>, Vec<u8>) {
    values_in(&env.channel.input.0.lock().unwrap())
}

fn values_in(input: &[u8]) -> (BTreeMap<String, String>, Vec<u8>) {
    let mut lines = input.splitn(3, |&b| b == b'\n');
    let _script = lines.next().unwrap();
    let values = lines.next().expect("a line with the values");
    let values = values_of(std::str::from_utf8(values).unwrap());
    (values, lines.next().unwrap_or_default().to_vec())
}

/// The values of each script, where the guest got one after the other and
/// nothing else.
fn values_of_each(env: &Env) -> Vec<BTreeMap<String, String>> {
    let input = env.channel.input.0.lock().unwrap().clone();
    let lines: Vec<&str> = std::str::from_utf8(&input).unwrap().lines().collect();
    lines.chunks(2).map(|two| values_of(two[1])).collect()
}

/// The values on one line: `name:base64 name:base64`.
fn values_of(line: &str) -> BTreeMap<String, String> {
    let one = |one: &str| {
        let (name, value) = one.split_once(':').expect("name:value");
        let value = avm_guest::encoding::base64_decode(value).unwrap();
        (name.to_owned(), String::from_utf8(value).unwrap())
    };
    line.split(' ').map(one).collect()
}

#[test]
fn windows_guest_commands_arrive_on_stdin() {
    let env = running_windows_guest("wexec");
    *env.channel.exec.lock().unwrap() = FakeExec {
        stdout: b"a b\r\n".to_vec(),
        code: Some(0),
        ..FakeExec::default()
    };
    let mut req = exec_req("cmd.exe", &["/d", "/c", "echo %X%"]);
    req.cwd = Some(r"C:\work".into());
    req.env.insert("X".into(), "a b".into());
    let result = env.ctl.exec_guest(CLI, &req, &mut |_| true).unwrap();
    assert_eq!(result.exit_code, Some(0));
    assert_eq!(decode(&result.stdout), b"a b\r\n");

    // The SSH command is the fixed bootstrap; the command is in the input.
    let cmd = env.channel.spawned.lock().unwrap()[0].clone();
    assert_eq!(cmd.program, "powershell.exe");
    assert_eq!(cmd.args[cmd.args.len() - 2], "-EncodedCommand");
    let (values, rest) = windows_values(&env);
    assert!(rest.is_empty());
    assert_eq!(values["prog"], "cmd.exe");
    assert_eq!(values["cmdArgs"], r#"/d /c "echo %X%""#);
    assert_eq!(values["cwd"], r"C:\work");
    assert_eq!(values["env.X"], "a b");
    let detail = env.ctl.audit(1).unwrap()[0].detail.clone().unwrap();
    assert!(
        detail.contains("program \"cmd.exe\", 3 argument(s)"),
        "{detail}"
    );
}

#[test]
fn scripts_run_in_the_guests_own_shell() {
    let env = running_windows_guest("wps");
    *env.channel.exec.lock().unwrap() = FakeExec {
        code: Some(0),
        ..FakeExec::default()
    };
    let mut req = exec_req("Get-Date; $env:SECRET", &[]);
    req.shell = Some(ExecShell::Powershell);
    env.ctl.exec_guest(CLI, &req, &mut |_| true).unwrap();
    let (values, _) = windows_values(&env);
    let text = avm_guest::windows_powershell_script("Get-Date; $env:SECRET");
    assert_eq!(values["script"], text);
    // The script is not audited, like arguments.
    let detail = env.ctl.audit(1).unwrap()[0].detail.clone().unwrap();
    assert!(
        detail.contains("program \"<powershell script>\", 0 argument(s)"),
        "{detail}"
    );
    assert!(!detail.contains("SECRET"));

    // The wrong shell for the guest, and arguments to a script, are refused.
    req.shell = Some(ExecShell::Sh);
    let e = env.ctl.exec_guest(CLI, &req, &mut |_| true).unwrap_err();
    assert!(e.to_string().contains("\"powershell\""), "{e}");
    req.shell = Some(ExecShell::Powershell);
    req.args = vec!["x".into()];
    let e = env.ctl.exec_guest(CLI, &req, &mut |_| true).unwrap_err();
    assert!(e.to_string().contains("no arguments"), "{e}");

    // In a Linux guest, `sh` runs the script with `/bin/sh -c`.
    let linux = running_guest("wsh");
    *linux.channel.exec.lock().unwrap() = FakeExec {
        code: Some(0),
        ..FakeExec::default()
    };
    let mut req = exec_req("echo $HOME | wc -c", &[]);
    req.shell = Some(ExecShell::Powershell);
    assert!(linux.ctl.exec_guest(CLI, &req, &mut |_| true).is_err());
    req.shell = Some(ExecShell::Sh);
    linux.ctl.exec_guest(CLI, &req, &mut |_| true).unwrap();
    let cmd = linux.channel.spawned.lock().unwrap()[0].clone();
    assert_eq!(&cmd.args[4..], ["/bin/sh", "-c", "echo $HOME | wc -c"]);
}

#[test]
fn guest_exec_takes_bash_in_both_families() {
    let linux = running_guest("wbl");
    *linux.channel.exec.lock().unwrap() = FakeExec {
        code: Some(0),
        ..FakeExec::default()
    };
    let mut req = exec_req("echo \"$BASH_VERSION\"", &[]);
    req.shell = Some(ExecShell::Bash);
    linux.ctl.exec_guest(CLI, &req, &mut |_| true).unwrap();
    let cmd = linux.channel.spawned.lock().unwrap()[0].clone();
    assert_eq!(
        &cmd.args[4..],
        [
            "/bin/sh",
            "-c",
            avm_guest::LINUX_BASH_WRAPPER,
            "avm-bash",
            "echo \"$BASH_VERSION\""
        ]
    );

    let win = running_windows_guest("wbw");
    *win.channel.exec.lock().unwrap() = FakeExec {
        code: Some(0),
        ..FakeExec::default()
    };
    win.ctl.exec_guest(CLI, &req, &mut |_| true).unwrap();
    let (values, _) = windows_values(&win);
    let body = avm_guest::windows_bash_script("echo \"$BASH_VERSION\"");
    assert_eq!(values["script"], body);
}

#[test]
fn powershell_commands_stop_on_errors() {
    let win = running_windows_guest("wpse");
    *win.channel.exec.lock().unwrap() = FakeExec {
        code: Some(0),
        ..FakeExec::default()
    };
    let mut req = exec_req("cargo test", &[]);
    req.shell = Some(ExecShell::Powershell);
    win.ctl.exec_guest(CLI, &req, &mut |_| true).unwrap();
    let (values, _) = windows_values(&win);
    let body = avm_guest::windows_powershell_script("cargo test");
    assert_eq!(values["script"], body);
}

#[test]
fn windows_guest_transfers_use_tar_exe() {
    let env = running_windows_guest("wxfer");
    let src = scratch("wxfer");
    std::fs::create_dir_all(src.join("proj")).unwrap();
    std::fs::write(src.join("proj/a.txt"), b"alpha").unwrap();
    *env.channel.exec.lock().unwrap() = FakeExec {
        code: Some(0),
        ..FakeExec::default()
    };
    let up = crate::GuestUpload {
        vm: "g".into(),
        source: src.join("proj"),
        dest: r"C:\Users\avm\my proj".into(),
        exclude: vec![],
        timeout_secs: None,
    };
    let r = env.ctl.upload_to_guest(CLI, &up, &mut no_progress).unwrap();
    assert_eq!((r.files, r.directories), (1, 1));
    let (values, stream) = windows_values(&env);
    assert_eq!(values["parent"], r"C:\Users\avm");
    assert_eq!(values["tarArgs"], r"-x -f - -C C:\Users\avm");
    // After the header comes the tar stream, its entries under the new name.
    let mut names = Vec::new();
    avm_guest::tar::Reader::new(&mut &stream[..])
        .for_each(&mut |e, data| {
            names.push(e.path.clone());
            std::io::copy(data, &mut std::io::sink()).map_err(|e| e.to_string())?;
            Ok(())
        })
        .unwrap();
    assert_eq!(names, ["my proj", "my proj/a.txt"]);

    // Bad Windows names are refused before anything runs.
    let mut bad = up.clone();
    bad.dest = r"C:\x\a:b".into();
    assert!(
        env.ctl
            .upload_to_guest(CLI, &bad, &mut no_progress)
            .is_err()
    );

    // A download: the header asks for the path, the stream comes back.
    env.channel.input.0.lock().unwrap().clear();
    *env.channel.exec.lock().unwrap() = FakeExec {
        stdout: guest_stream(&[("out", None), ("out/b.txt", Some(b"beta"))]),
        code: Some(0),
        ..FakeExec::default()
    };
    let down = crate::GuestDownload {
        vm: "g".into(),
        source: "build/out".into(),
        dest: src.join("copy"),
        force: false,
        timeout_secs: None,
    };
    env.ctl
        .download_from_guest(CLI, &down, &mut no_progress)
        .unwrap();
    assert_eq!(std::fs::read(src.join("copy/b.txt")).unwrap(), b"beta");
    let (values, rest) = windows_values(&env);
    assert!(rest.is_empty());
    assert_eq!(values["path"], r"build\out");
    assert_eq!(values["tarArgs"], "-c -f - -C build -- out");
    std::fs::remove_dir_all(&src).unwrap();
}

// ---- Test suites (Phase 3 slice 1) ----------------------------------------

impl Env {
    /// Records template `name` directly in the store, ready or still
    /// building.
    fn record_template(&self, name: &str, os: GuestOs, ready: bool) {
        let image = write_image(
            &self.user_dir(),
            &format!("{name}.qcow2"),
            r#"{"format": "qcow2", "virtual-size": 1048576}"#,
        );
        let mut store = self.ctl.store();
        let id = store.new_id().unwrap();
        store
            .insert_template(&avm_storage::NewTemplate {
                id: id.clone(),
                name: name.into(),
                guest_os: os,
                disk_path: image,
                config: avm_domain::VmConfig::with_defaults(name, os),
                guest_user: "avm".into(),
                source: "test".into(),
                parent_id: None,
                setup_sha256: None,
            })
            .unwrap();
        if ready {
            store
                .mark_template_ready(
                    &id,
                    &"a".repeat(128),
                    1 << 20,
                    None,
                    avm_domain::GuestAgentSource::PackageManager,
                )
                .unwrap();
        }
    }
}

const SUITE: &str = "schema: 1
name: wc
project: {path: proj}
targets: [{template: deb}, {template: win, name: windows}]
steps:
  - run: [sh, build.sh]
    when: linux
  - script: ./build.ps1
";

fn issue_paths(check: &SuiteCheck) -> Vec<&str> {
    check.issues.iter().map(|i| i.path.as_str()).collect()
}

#[test]
fn suites_validate_against_templates_and_the_project_dir() {
    let env = Env::new("sui");
    env.record_template("deb", GuestOs::Linux, true);
    env.record_template("win", GuestOs::Windows11, true);
    let dir = env.user_dir();
    std::fs::create_dir_all(dir.join("proj")).unwrap();
    let file = dir.join("suite.yaml");
    // Windows editors may write a byte order mark.
    std::fs::write(&file, format!("\u{feff}{SUITE}")).unwrap();

    let check = env
        .ctl
        .validate_suite(
            CLI,
            &ValidateSuite {
                file: Some(file.clone()),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(check.valid, "{check:?}");
    assert!(check.notes.is_empty());
    assert_eq!(check.name.as_deref(), Some("wc"));
    assert!(check.spec_hash.as_ref().unwrap().starts_with("sha256:"));
    assert_eq!(
        check.project_dir.as_deref(),
        Some(dir.join("proj").as_path())
    );
    let families: Vec<_> = check
        .targets
        .iter()
        .map(|t| (t.name.as_str(), t.family))
        .collect();
    assert_eq!(
        families,
        [
            ("deb", Some(avm_test_spec::Family::Linux)),
            ("windows", Some(avm_test_spec::Family::Windows))
        ]
    );

    // The same document as text: a relative project needs base_dir.
    let check = env
        .ctl
        .validate_suite(
            CLI,
            &ValidateSuite {
                yaml: Some(SUITE.into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(issue_paths(&check), ["project.path"]);
    let check = env
        .ctl
        .validate_suite(
            CLI,
            &ValidateSuite {
                yaml: Some(SUITE.into()),
                base_dir: Some(dir.clone()),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(check.valid, "{check:?}");
    // A note does not make a suite invalid.
    let check = env
        .ctl
        .validate_suite(
            CLI,
            &ValidateSuite {
                yaml: Some(format!("{SUITE}artifacts: [{{path: out.txt}}]\n")),
                base_dir: Some(dir.clone()),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(check.valid, "{check:?}");
    assert_eq!(check.notes[0].path, "artifacts[0].path");
    assert!(serde_json::to_value(&check).unwrap()["notes"].is_array());
    // `path: .` is the suite's directory itself.
    let check = env
        .ctl
        .validate_suite(
            CLI,
            &ValidateSuite {
                yaml: Some(SUITE.replace("{path: proj}", "{path: .}")),
                base_dir: Some(dir.join("proj")),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        check.project_dir.as_deref(),
        Some(dir.join("proj").as_path())
    );
    // Nothing was recorded: validation changes nothing.
    assert!(env.ctl.audit(10).unwrap().is_empty());
}

#[test]
fn suites_report_missing_unready_and_mismatched_targets() {
    let env = Env::new("suj");
    env.record_template("deb", GuestOs::Linux, true);
    env.record_template("half", GuestOs::Windows11, false);
    let yaml = "schema: 1
name: t
targets: [{template: deb}, {template: gone}, {template: half}]
steps:
  - script: Write-Output hi
    shell: powershell
  - run: [x]
";
    let check = env
        .ctl
        .validate_suite(
            CLI,
            &ValidateSuite {
                yaml: Some(yaml.into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(!check.valid);
    assert_eq!(
        issue_paths(&check),
        [
            "steps[0].shell",
            "targets[1].template",
            "targets[2].template"
        ],
        "{check:?}"
    );
    let msgs: Vec<_> = check.issues.iter().map(|i| i.message.as_str()).collect();
    assert!(msgs[1].contains("no template named \"gone\""), "{msgs:?}");
    assert!(msgs[2].contains("is building"), "{msgs:?}");
    assert_eq!(check.targets[1].template_id, None);
    assert!(check.targets[2].template_id.is_some());
    assert_eq!(check.targets[2].family, None);
}

#[test]
fn unusable_suite_requests_are_errors_and_bad_documents_are_findings() {
    let env = Env::new("suk");
    let dir = env.user_dir();
    for req in [
        ValidateSuite::default(),
        ValidateSuite {
            file: Some(dir.join("a.yaml")),
            yaml: Some("x".into()),
            ..Default::default()
        },
        ValidateSuite {
            file: Some("relative.yaml".into()),
            ..Default::default()
        },
        ValidateSuite {
            file: Some(dir.join("missing.yaml")),
            ..Default::default()
        },
        ValidateSuite {
            yaml: Some("x".into()),
            base_dir: Some("rel".into()),
            ..Default::default()
        },
    ] {
        let err = env.ctl.validate_suite(CLI, &req).unwrap_err();
        assert!(matches!(err, ControllerError::Invalid { .. }), "{err}");
    }
    let bin = dir.join("bin.yaml");
    std::fs::write(&bin, [0xff, 0xfe, 0x00]).unwrap();
    let err = env
        .ctl
        .validate_suite(
            CLI,
            &ValidateSuite {
                file: Some(bin),
                ..Default::default()
            },
        )
        .unwrap_err();
    assert!(err.to_string().contains("not UTF-8"), "{err}");

    let check = env
        .ctl
        .validate_suite(
            CLI,
            &ValidateSuite {
                yaml: Some("schema: 1\nname: t\nstepz: []\n".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(!check.valid && check.name.is_none());
    assert!(check.issues[0].message.contains("line"), "{check:?}");
}

// ---- Disposable VMs of test runs (Phase 3 slice 2) -------------------------

/// Records a queued ephemeral run with one target on `template`.
fn record_run(env: &Env, template: &TemplateView) -> String {
    env.ctl
        .store()
        .insert_run(&avm_storage::NewRun {
            suite_name: "wc".into(),
            spec_hash: format!("sha256:{}", "ab".repeat(32)),
            spec_json: r#"{"schema":1,"name":"s","targets":[],"steps":[]}"#.into(),
            suite_file: None,
            project_dir: None,
            mode: avm_domain::RunMode::Ephemeral,
            preserve: false,
            client: ClientKind::Mcp,
            targets: vec![avm_storage::NewRunTarget {
                name: "Debian 13".into(),
                template_ref: template.name.clone(),
                template_id: Some(template.id.clone()),
                template_sha512: None,
                vm_id: None,
                vm_name: None,
                helpers: Vec::new(),
            }],
        })
        .unwrap()
        .id
}

#[test]
fn run_vms_are_hidden_protected_and_removed_without_a_trace() {
    let env = Env::new("runvm");
    let t = env.build_template("debian", true);
    let run = record_run(&env, &t);
    env.ctl.create_vm(CLI, &create("mine", None)).unwrap();

    // The engine passes the caller who submitted the run (here an MCP client).
    let mcp = &Caller::of(ClientKind::Mcp);
    let vm = env.ctl.create_run_vm(mcp, &run, 0, None).unwrap();
    assert_eq!(vm.config.name, format!("run-{}-0-Debian-13", &run[..8]));
    assert_eq!(vm.run_id.as_deref(), Some(run.as_str()));
    assert!(vm.config.guest.is_some() && vm.not_ready.is_empty());
    let target = &env.ctl.store().run(&run).unwrap().unwrap().targets[0];
    assert_eq!(target.vm_id.as_deref(), Some(vm.id.as_str()));
    assert_eq!(target.vm_name.as_deref(), Some(vm.config.name.as_str()));
    // One VM per target.
    let err = env.ctl.create_run_vm(CLI, &run, 0, None).unwrap_err();
    assert!(matches!(err, ControllerError::Conflict(_)), "{err}");

    // Hidden from the list unless asked for; visible by name.
    let names = |all| -> Vec<String> {
        env.ctl
            .list_vms(all)
            .unwrap()
            .into_iter()
            .map(|v| v.name)
            .collect()
    };
    assert_eq!(names(false), ["mine"]);
    assert_eq!(names(true), ["mine", vm.config.name.as_str()]);
    assert_eq!(env.ctl.show_vm(&vm.id).unwrap().run_id, vm.run_id);

    // While the run is active, clients cannot change or use the VM.
    let owned = |e: ControllerError| {
        assert!(matches!(e, ControllerError::InvalidState(_)), "{e}");
        assert!(e.to_string().contains("belongs to test run"), "{e}");
    };
    owned(env.ctl.start_vm(CLI, &vm.id).unwrap_err());
    owned(env.ctl.force_stop_vm(CLI, &vm.id).unwrap_err());
    owned(env.ctl.delete_vm(CLI, &vm.id, false).unwrap_err());
    let rename = VmChanges {
        vcpus: Some(1),
        ..VmChanges::default()
    };
    owned(env.ctl.edit_vm(CLI, &vm.id, &rename).unwrap_err());
    owned(
        env.ctl
            .resize_disk(CLI, &vm.disks[0].id, 64 * GIB)
            .unwrap_err(),
    );
    owned(env.ctl.detach_disk(CLI, &vm.disks[0].id).unwrap_err());
    let mut exec = exec_req("true", &[]);
    exec.vm = vm.id.clone();
    owned(env.ctl.exec_guest(CLI, &exec, &mut |_| true).unwrap_err());
    // Another run cannot delete it either.
    let other = record_run(&env, &t);
    let err = env.ctl.delete_run_vm(CLI, &other, &vm.id).unwrap_err();
    assert!(matches!(err, ControllerError::InvalidState(_)), "{err}");

    // The run deletes it: records, overlay, keys and directory.
    let vm_dir = env.ctl.layout().vm_dir(&vm.id).unwrap();
    let key = env.ctl.layout().guest_key_path(&vm.id).unwrap();
    assert!(vm_dir.is_dir() && key.is_file() && vm.disks[0].path.is_file());
    let deleted = env.ctl.delete_run_vm(mcp, &run, &vm.id).unwrap();
    assert_eq!(deleted.deleted_disks, [vm.disks[0].id.clone()]);
    assert!(deleted.leftover_files.is_empty());
    assert!(!vm_dir.exists() && !key.exists() && !vm.disks[0].path.exists());
    let store = env.ctl.store();
    assert!(store.vm(&vm.id).unwrap().is_none());
    assert!(store.disk(&vm.disks[0].id).unwrap().is_none());
    assert!(store.guest_access(&vm.id).unwrap().is_none());
    assert_eq!(store.run(&run).unwrap().unwrap().targets[0].vm_id, None);
    drop(store);
    assert!(env.ctl.show_template("debian").unwrap().vms.is_empty());
    assert_eq!(names(true), ["mine"]);

    // The audit log names the run's client and the run.
    let events = env.ctl.audit(50).unwrap();
    let run_events: Vec<_> = events
        .iter()
        .filter(|e| e.ok && e.detail.as_deref().unwrap_or_default().contains(&run))
        .collect();
    assert_eq!(run_events.len(), 2, "{events:?}");
    assert!(run_events.iter().all(|e| e.client == ClientKind::Mcp));
}

#[test]
fn a_kept_run_vm_is_free_once_its_run_has_ended() {
    let env = Env::new("runkp");
    let t = env.build_template("debian", true);
    let run = record_run(&env, &t);
    let vm = env.ctl.create_run_vm(CLI, &run, 0, None).unwrap();
    {
        let mut store = env.ctl.store();
        store.set_target_preserved(&run, 0).unwrap();
        store
            .set_run_state(&run, avm_domain::RunState::Failed, None)
            .unwrap();
    }
    // An ended run gets no new VM.
    let err = env.ctl.create_run_vm(CLI, &run, 0, None).unwrap_err();
    assert!(matches!(err, ControllerError::Conflict(_)), "{err}");
    // Its kept VM stays hidden, but the user may now use and delete it.
    assert!(env.ctl.list_vms(false).unwrap().is_empty());
    let changes = VmChanges {
        vcpus: Some(1),
        ..VmChanges::default()
    };
    env.ctl.edit_vm(CLI, &vm.id, &changes).unwrap();
    env.ctl.delete_vm(CLI, &vm.config.name, false).unwrap();
    assert!(!env.ctl.layout().vm_dir(&vm.id).unwrap().exists());
    let mut store = env.ctl.store();
    store.delete_run(&run).unwrap();
}

// ---- Test runs (Phase 3 slice 3) -------------------------------------------

const RUN_SUITE: &str = "schema: 1
name: smoke
targets: [{template: debian, name: deb}]
steps:
  - run: [make]
  - name: second
    run: ['true']
";

/// An environment with a ready Debian template whose VMs power off.
fn run_env(tag: &str, code: i32) -> Env {
    let env = Env::new(tag);
    env.build_template("debian", true);
    *env.backend.obeys_powerdown.lock().unwrap() = true;
    *env.backend.powers_off.lock().unwrap() = true;
    *env.channel.exec.lock().unwrap() = FakeExec {
        stdout: b"built\n".to_vec(),
        stderr: b"warn\n".to_vec(),
        code: Some(code),
        hang: false,
        delay: Duration::ZERO,
        piece: 0,
        ends: None,
    };
    // The free space of the test's temp dir is the host's (a small /tmp
    // tmpfs under WSL had 7.7 GiB, below the 10 GiB default), so runs here
    // must not wait for disk space. The ceilings for memory and processors
    // default to the host's, too: a target with a helper does not fit into
    // half of an 8 GiB machine.
    for (key, value) in [
        ("min_free_disk", 0u64),
        ("max_guest_ram", 1 << 40),
        ("max_vcpus", 1024),
    ] {
        env.ctl.set_setting(CLI, key, &value.into()).unwrap();
    }
    env
}

fn suite_req(yaml: &str, preserve: bool) -> RunSuite {
    RunSuite {
        yaml: Some(yaml.into()),
        preserve,
        ..RunSuite::default()
    }
}

/// Submits a run and collects its events until it has ended.
fn run_suite(env: &Env, yaml: &str, preserve: bool) -> (RunView, Vec<RunEvent>) {
    let (tx, rx) = std::sync::mpsc::channel();
    let run = env
        .ctl
        .submit_run(CLI, &suite_req(yaml, preserve), Some(tx))
        .unwrap();
    let mut events = Vec::new();
    while let Ok(e) = rx.recv_timeout(Duration::from_secs(60)) {
        events.push(e);
    }
    assert!(
        matches!(events.last(), Some(RunEvent::Finished { .. })),
        "{events:?}"
    );
    (env.ctl.show_run(&run.id).unwrap(), events)
}

/// A run whose directory cannot be made ends in `error` at once; it does
/// not stay queued.
#[test]
fn a_run_without_its_directory_ends_in_error() {
    let env = run_env("rundir", 0);
    let runs = env.ctl.layout().runs_dir();
    let _ = std::fs::remove_dir_all(&runs);
    std::fs::write(&runs, b"not a directory").unwrap();
    let err = env
        .ctl
        .submit_run(CLI, &suite_req(RUN_SUITE, false), None)
        .unwrap_err();
    assert!(matches!(err, ControllerError::Internal(_)), "{err}");
    let listed = env.ctl.list_runs(None).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].state, RunState::Error, "{:#?}", listed[0]);
    std::fs::remove_file(&runs).unwrap();
}

/// The engine acts for the caller who submitted the run: for an agent,
/// every audit event of the run, including the disposable VM's creation and
/// deletion, names the agent (found in the Phase 4 exit run).
#[test]
fn an_agent_s_run_is_audited_with_the_agent_s_name() {
    let env = run_env("runag", 0);
    let project = env.user_dir().join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let agent = agent_in(&env, &project);
    let (tx, rx) = std::sync::mpsc::channel();
    let run = env
        .ctl
        .submit_run(&agent, &suite_req(RUN_SUITE, false), Some(tx))
        .unwrap();
    while rx.recv_timeout(Duration::from_secs(60)).is_ok() {}
    assert_eq!(env.ctl.show_run(&run.id).unwrap().state, RunState::Passed);
    let events = env.ctl.audit(100).unwrap();
    let actions: Vec<_> = events
        .iter()
        .filter(|e| e.client == ClientKind::Mcp)
        .inspect(|e| {
            assert_eq!(e.client_detail.as_deref(), Some("test-agent 1.0"), "{e:?}");
        })
        .map(|e| e.action.as_str())
        .collect();
    for action in [
        "test.run",
        "vm.create",
        "vm.start",
        "vm.delete",
        "test.finish",
    ] {
        assert!(actions.contains(&action), "{action} in {actions:?}");
    }
}

#[test]
fn a_passing_run_records_its_steps_and_leaves_no_vm() {
    let env = run_env("runok", 0);
    let (run, events) = run_suite(&env, RUN_SUITE, false);
    assert_eq!(run.state, RunState::Passed, "{run:#?}");
    assert_eq!(run.client, ClientKind::Cli);
    let t = &run.targets[0];
    assert_eq!((t.name.as_str(), t.state), ("deb", TargetState::Passed));
    assert_eq!(t.vm_id, None, "the VM is gone");
    assert!(t.vm_name.as_deref().unwrap().starts_with("run-"));
    let steps: Vec<_> = t
        .steps
        .iter()
        .map(|s| (s.name.as_str(), s.result, s.exit_code))
        .collect();
    assert_eq!(
        steps,
        [
            ("step 1", StepResult::Pass, Some(0)),
            ("second", StepResult::Pass, Some(0))
        ]
    );
    // Nothing is left: no VM, no disk, no running VM or command.
    assert!(env.ctl.list_vms(true).unwrap().is_empty());
    assert!(env.ctl.list_disks().unwrap().is_empty());
    assert_eq!((env.ctl.active_vms(), env.ctl.active_execs()), (0, 0));
    assert_eq!(env.ctl.active_runs(), 0);
    // The complete output is in the step logs and was streamed.
    let logs = run.dir.join("logs").join("0-deb");
    assert_eq!(
        std::fs::read(logs.join("00-step-1.stdout")).unwrap(),
        b"built\n"
    );
    assert_eq!(
        std::fs::read(logs.join("01-second.stderr")).unwrap(),
        b"warn\n"
    );
    let states: Vec<TargetState> = events
        .iter()
        .filter_map(|e| match e {
            RunEvent::Target { state, .. } => Some(*state),
            _ => None,
        })
        .collect();
    assert_eq!(
        states,
        [
            TargetState::Preparing,
            TargetState::Starting,
            TargetState::Provisioning,
            TargetState::Running,
            TargetState::CleaningUp,
            TargetState::Passed
        ]
    );
    assert!(events.iter().any(|e| matches!(e, RunEvent::Output { .. })));
    // Listed, and audited from submit to finish.
    assert_eq!(env.ctl.list_runs(None).unwrap()[0].id, run.id);
    let actions: Vec<String> = env.audit().into_iter().map(|(a, _)| a).collect();
    assert_eq!(actions.iter().filter(|a| *a == "test.run").count(), 1);
    assert_eq!(actions.last().unwrap(), "test.finish");
    // A finished run has nothing to watch.
    assert!(env.ctl.watch_run(&run.id[..6]).unwrap().1.is_none());
}

#[test]
fn a_failing_step_fails_the_run_and_preserve_keeps_the_vm() {
    let env = run_env("runfail", 2);
    let (run, _) = run_suite(&env, RUN_SUITE, true);
    assert_eq!(run.state, RunState::Failed);
    let t = &run.targets[0];
    assert_eq!(t.state, TargetState::Failed);
    assert_eq!(
        t.error.as_deref(),
        Some("step \"step 1\" failed: exit code 2, expected 0")
    );
    assert_eq!(t.steps[1].result, StepResult::Skipped);
    // The VM is kept, stopped, hidden, and free for the user now.
    assert!(t.vm_preserved);
    let vm = t.vm_id.clone().unwrap();
    assert_eq!(env.ctl.show_vm(&vm).unwrap().state, VmState::Stopped);
    assert!(env.ctl.list_vms(false).unwrap().is_empty());
    assert_eq!(env.ctl.list_vms(true).unwrap().len(), 1);
    env.ctl.delete_vm(CLI, &vm, false).unwrap();
}

#[test]
fn a_run_can_be_limited_to_named_targets() {
    let env = run_env("runsel", 0);
    // Target "g" names a template that does not exist: left out, it does
    // not matter.
    let suite = "schema: 1\nname: pick\ntargets: [{template: debian, name: a}, \
                 {template: debian, name: b}, {template: gone, name: g}]\nsteps:\n  - run: [make]\n";
    let req = RunSuite {
        targets: vec!["b".into()],
        ..suite_req(suite, false)
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let run = env.ctl.submit_run(CLI, &req, Some(tx)).unwrap();
    while rx.recv_timeout(Duration::from_secs(30)).is_ok() {}
    let run = env.ctl.show_run(&run.id).unwrap();
    assert_eq!(run.state, RunState::Passed, "{run:#?}");
    let names: Vec<&str> = run.targets.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["b"]);

    // An unknown name is refused before anything starts, with the names.
    let req = RunSuite {
        targets: vec!["b".into(), "nosuch".into()],
        ..suite_req(suite, false)
    };
    let err = env.ctl.submit_run(CLI, &req, None).unwrap_err();
    assert!(
        err.to_string()
            .contains(r#"no target "nosuch"; its targets are "a", "b", "g""#),
        "{err}"
    );
    // Without a selection, the missing template makes the suite invalid.
    let err = env
        .ctl
        .submit_run(CLI, &suite_req(suite, false), None)
        .unwrap_err();
    assert!(err.to_string().contains("not valid"), "{err}");
}

#[test]
fn an_ended_run_has_a_markdown_report() {
    let env = run_env("runmd", 2);
    env.channel.exec.lock().unwrap().delay = Duration::from_millis(1500);
    let queued = env
        .ctl
        .submit_run(CLI, &suite_req(RUN_SUITE, false), None)
        .unwrap();
    // Not before it has ended.
    let err = env.ctl.run_markdown(&queued.id, None).unwrap_err();
    assert!(err.to_string().contains("once it has ended"), "{err}");
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while !env.ctl.show_run(&queued.id).unwrap().state.is_final() {
        assert!(std::time::Instant::now() < deadline, "the run did not end");
        std::thread::sleep(Duration::from_millis(50));
    }
    let md = env.ctl.run_markdown(&queued.id[..8], None).unwrap();
    assert_eq!(md.id, queued.id);
    assert_eq!(md.format, "markdown");
    assert!(md.text.starts_with("## ❌ smoke: failed\n"), "{}", md.text);
    assert!(
        md.text.contains("- failed check: exit code 2, expected 0"),
        "{}",
        md.text
    );
    // The failed step's output, read from its log.
    assert!(md.text.contains("```text\nbuilt\n```"), "{}", md.text);
    assert!(md.text.contains("```text\nwarn\n```"), "{}", md.text);
    let small = env.ctl.run_markdown(&queued.id, Some(1024)).unwrap();
    assert!(small.text.len() <= 1024);

    // After an upgrade it still names the avmd that made the run. The run
    // is over a moment before its report file is there.
    let ours = format!("avmd {}", env!("CARGO_PKG_VERSION"));
    assert!(md.text.contains(&ours), "{}", md.text);
    let file = env.ctl.layout().run_dir(&queued.id).unwrap();
    let file = file.join("report.json");
    while !file.is_file() {
        assert!(std::time::Instant::now() < deadline, "no report.json");
        std::thread::sleep(Duration::from_millis(50));
    }
    let mut saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    saved["host"]["avmd_version"] = "0.0.1-alpha.7".into();
    std::fs::write(&file, saved.to_string()).unwrap();
    let old = env.ctl.run_markdown(&queued.id, None).unwrap().text;
    assert!(old.contains("avmd 0.0.1-alpha.7"), "{old}");
    assert!(!old.contains(&ours), "{old}");
    let err = env.ctl.run_markdown(&queued.id, Some(10)).unwrap_err();
    assert!(err.to_string().contains("at least 1024"), "{err}");
}

#[test]
fn a_failing_run_without_preserve_deletes_its_vm() {
    let env = run_env("runfdel", 1);
    let (run, _) = run_suite(&env, RUN_SUITE, false);
    assert_eq!(run.state, RunState::Failed);
    assert!(!run.targets[0].vm_preserved);
    assert!(env.ctl.list_vms(true).unwrap().is_empty());
}

#[test]
fn an_invalid_suite_is_refused_before_anything_starts() {
    let env = run_env("runbad", 0);
    let launched = env.backend.requests.lock().unwrap().len();
    let yaml = RUN_SUITE.replace("template: debian", "template: nope");
    let err = env
        .ctl
        .submit_run(CLI, &suite_req(&yaml, false), None)
        .unwrap_err();
    assert!(matches!(err, ControllerError::Invalid { .. }), "{err}");
    assert!(err.to_string().contains("targets[0].template"), "{err}");
    assert!(env.ctl.list_runs(None).unwrap().is_empty());
    assert_eq!(env.backend.requests.lock().unwrap().len(), launched);
    assert!(env.ctl.list_vms(true).unwrap().is_empty());
}

// ---- Cancellation and crash recovery (Phase 3 slice 4) ---------------------

#[test]
fn a_cancel_ends_the_step_and_leaves_nothing_behind() {
    let env = run_env("runcan", 0);
    env.channel.exec.lock().unwrap().hang = true;
    let (tx, rx) = std::sync::mpsc::channel();
    let run = env
        .ctl
        .submit_run(CLI, &suite_req(RUN_SUITE, true), Some(tx))
        .unwrap();
    // Wait until the first step runs, then cancel.
    loop {
        match rx.recv_timeout(Duration::from_secs(30)).unwrap() {
            RunEvent::StepStarted { .. } => break,
            _ => continue,
        }
    }
    let view = env.ctl.cancel_run(CLI, &run.id[..8]).unwrap();
    assert_eq!(view.id, run.id);
    while rx.recv_timeout(Duration::from_secs(30)).is_ok() {}
    let run = env.ctl.show_run(&run.id).unwrap();
    assert_eq!(run.state, RunState::Cancelled, "{run:#?}");
    let t = &run.targets[0];
    assert_eq!(t.state, TargetState::Cancelled);
    let results: Vec<_> = t.steps.iter().map(|s| s.result).collect();
    assert_eq!(results, [StepResult::Cancelled, StepResult::Cancelled]);
    // Preserve does not apply to a cancel: nothing is left.
    assert!(!t.vm_preserved);
    assert!(env.ctl.list_vms(true).unwrap().is_empty());
    assert!(env.ctl.list_disks().unwrap().is_empty());
    assert_eq!((env.ctl.active_vms(), env.ctl.active_execs()), (0, 0));
    // An ended run cannot be cancelled again.
    let err = env.ctl.cancel_run(CLI, &run.id).unwrap_err();
    assert!(matches!(err, ControllerError::InvalidState(_)), "{err}");
    // A prefix shorter than four characters names no run, even if unique.
    let err = env.ctl.delete_run(CLI, &run.id[..3]).unwrap_err();
    assert!(matches!(err, ControllerError::NotFound(_)), "{err}");
    assert!(err.to_string().contains("at least 4"), "{err}");
    assert!(env.ctl.show_run(&run.id[..4]).is_ok());
    let audit = env.audit();
    assert!(audit.contains(&("test.cancel".into(), true)));
    assert!(audit.contains(&("test.cancel".into(), false)));
}

#[test]
fn step_checks_are_recorded() {
    let env = run_env("runchk", 0);
    let yaml = "schema: 1
name: checks
targets: [{template: debian}]
steps:
  - run: [make]
    expect:
      stdout: {contains: [built], not_contains: [warn], matches: ['b\\w+t']}
      stderr: {contains: [nope]}
";
    let (run, _) = run_suite(&env, yaml, false);
    assert_eq!(run.state, RunState::Failed);
    let step = &run.targets[0].steps[0];
    assert_eq!(
        step.message.as_deref(),
        Some("stderr contains \"nope\": not found")
    );
    let checks: Vec<_> = step
        .assertions
        .iter()
        .map(|a| (a.check.as_str(), a.passed))
        .collect();
    assert_eq!(
        checks,
        [
            ("exit code 0", true),
            ("stdout contains \"built\"", true),
            ("stdout does not contain \"warn\"", true),
            ("stdout matches \"b\\\\w+t\"", true),
            ("stderr contains \"nope\"", false)
        ]
    );
}

#[test]
fn reopening_ends_unfinished_runs_and_removes_their_vms() {
    let env = run_env("runrec", 0);
    let t = env.ctl.show_template("debian").unwrap();
    let mut runs = Vec::new();
    for preserve in [false, true] {
        let run = env
            .ctl
            .store()
            .insert_run(&avm_storage::NewRun {
                suite_name: "s".into(),
                spec_hash: format!("sha256:{}", "ab".repeat(32)),
                spec_json: r#"{"schema":1,"name":"s","targets":[],"steps":[]}"#.into(),
                suite_file: None,
                project_dir: None,
                mode: avm_domain::RunMode::Ephemeral,
                preserve,
                client: ClientKind::Cli,
                targets: vec![avm_storage::NewRunTarget {
                    name: "deb".into(),
                    template_ref: "debian".into(),
                    template_id: Some(t.id.clone()),
                    template_sha512: None,
                    vm_id: None,
                    vm_name: None,
                    helpers: Vec::new(),
                }],
            })
            .unwrap();
        env.ctl
            .store()
            .set_run_state(&run.id, RunState::Running, None)
            .unwrap();
        let vm = env.ctl.create_run_vm(CLI, &run.id, 0, None).unwrap();
        runs.push((run.id, vm.id));
    }
    let (ctl, _) = Controller::open(
        env.ctl.layout().clone(),
        Box::new(Arc::new(FakeImages::default())),
        Arc::new(FakeBackend::default()),
        Box::new(Arc::new(FakeRuntimes::default())),
        env._dir.0.join("run2"),
    )
    .unwrap();
    for (run_id, vm_id) in &runs {
        let run = ctl.show_run(run_id).unwrap();
        assert_eq!(run.state, RunState::Error);
        assert_eq!(
            run.error.as_deref(),
            Some("the controller (avmd) ended during the run")
        );
        assert_eq!(run.targets[0].state, TargetState::Error);
        let kept = run.preserve;
        assert_eq!(run.targets[0].vm_preserved, kept);
        assert_eq!(ctl.show_vm(vm_id).is_ok(), kept);
        assert_eq!(ctl.layout().vm_dir(vm_id).unwrap().exists(), kept);
        // A recovered run has its reports too.
        assert!(run.report.is_some() && run.junit.is_some(), "{run:#?}");
    }
    let recovered = ctl
        .audit(20)
        .unwrap()
        .into_iter()
        .filter(|e| e.action == "test.recover")
        .count();
    assert_eq!(recovered, 2);
}

const TWO_TARGETS: &str = "schema: 1
name: pair
targets: [{template: debian, name: a}, {template: debian, name: b}]
steps:
  - run: [make]
";

#[test]
fn the_scheduler_keeps_to_max_concurrent_runs() {
    for (limit, expected) in [(1u64, 1u32), (2, 2)] {
        let env = run_env(&format!("sch{limit}"), 0);
        // Long enough that the two jobs overlap also on a loaded machine.
        env.channel.exec.lock().unwrap().delay = Duration::from_millis(1500);
        let s = env
            .ctl
            .set_setting(CLI, "max_concurrent_runs", &limit.into())
            .unwrap();
        assert!(s.set);
        let (run, events) = run_suite(&env, TWO_TARGETS, false);
        assert_eq!(run.state, RunState::Passed, "{run:#?}");
        let most = env.channel.running.1.load(Ordering::SeqCst);
        assert_eq!(most, expected, "limit {limit}");
        let waited = events
            .iter()
            .any(|e| matches!(e, RunEvent::Waiting { reason, .. } if reason.contains("max_concurrent_runs")));
        assert_eq!(waited, limit == 1, "{events:?}");
        assert!(env.ctl.list_vms(true).unwrap().is_empty());
    }
}

#[test]
fn a_run_that_can_never_fit_is_refused_at_submit() {
    let env = run_env("schnv", 0);
    // The template's VMs have more memory than this ceiling allows.
    env.ctl
        .set_setting(CLI, "max_guest_ram", &(256u64 << 20).into())
        .unwrap();
    let before = env.backend.requests.lock().unwrap().len();
    let err = env
        .ctl
        .submit_run(CLI, &suite_req(RUN_SUITE, false), None)
        .unwrap_err();
    assert!(matches!(err, ControllerError::Invalid { .. }), "{err}");
    assert!(err.to_string().contains("can never run"), "{err}");
    assert!(err.to_string().contains("max_guest_ram"), "{err}");
    assert_eq!(env.backend.requests.lock().unwrap().len(), before);
    assert!(env.ctl.list_runs(None).unwrap().is_empty());
}

#[test]
fn settings_are_listed_set_reset_and_audited() {
    let env = Env::new("set");
    let list = env.ctl.list_settings().unwrap();
    let keys: Vec<_> = list.iter().map(|s| s.key).collect();
    assert_eq!(
        keys,
        [
            "max_concurrent_runs",
            "max_vcpus",
            "max_guest_ram",
            "min_free_disk",
            "max_artifact_bytes",
            "keep_runs"
        ]
    );
    assert!(list.iter().all(|s| !s.set && s.value == s.default));
    assert_eq!(list[0].value, serde_json::json!(2));

    let s = env
        .ctl
        .set_setting(CLI, "max_guest_ram", &(4u64 << 30).into())
        .unwrap();
    assert_eq!((s.set, s.bytes), (true, true));
    assert_eq!(s.value, serde_json::json!(4u64 << 30));
    assert_eq!(env.ctl.ceilings().unwrap().max_guest_ram, 4 << 30);
    for (key, value) in [
        ("max_concurrent_runs", serde_json::json!(0)),
        ("nope", serde_json::json!(1)),
        ("max_vcpus", serde_json::json!("x")),
    ] {
        let err = env.ctl.set_setting(CLI, key, &value).unwrap_err();
        assert!(
            matches!(err, ControllerError::Invalid { .. }),
            "{key}: {err}"
        );
    }
    let s = env.ctl.reset_setting(CLI, "max_guest_ram").unwrap();
    assert!(!s.set);
    assert_eq!(s.value, s.default);
    assert!(env.ctl.reset_setting(CLI, "nope").is_err());

    let audit = env.ctl.audit(100).unwrap();
    let ops: Vec<_> = audit
        .iter()
        .filter(|e| e.action.starts_with("settings."))
        .map(|e| (e.action.as_str(), e.ok))
        .collect();
    assert!(ops.contains(&("settings.set", true)), "{ops:?}");
    assert!(ops.contains(&("settings.set", false)), "{ops:?}");
    assert!(ops.contains(&("settings.reset", true)), "{ops:?}");
}

#[test]
fn mcp_is_disabled_until_the_user_enables_it() {
    let env = Env::new("mcp");
    let mcp = &Caller::of(ClientKind::Mcp);
    assert!(!env.ctl.mcp_status(CLI).unwrap().enabled);
    env.ctl.admit(CLI).unwrap();
    let err = env.ctl.admit(mcp).unwrap_err();
    assert!(matches!(err, ControllerError::NotAllowed(_)), "{err}");
    assert!(err.to_string().contains("avm mcp enable"), "{err}");

    assert!(env.ctl.set_mcp_enabled(CLI, true).unwrap().enabled);
    env.ctl.admit(mcp).unwrap();
    // An agent can neither switch MCP off nor on.
    for on in [false, true] {
        let err = env.ctl.set_mcp_enabled(mcp, on).unwrap_err();
        assert!(matches!(err, ControllerError::NotAllowed(_)), "{err}");
    }
    assert!(env.ctl.mcp_enabled().unwrap());
    // Not a ceiling: invisible to and refused by `settings.*`, and the
    // ceilings ignore it quietly.
    assert!(
        env.ctl
            .list_settings()
            .unwrap()
            .iter()
            .all(|s| s.key != "mcp.enabled")
    );
    let refused = env
        .ctl
        .set_setting(CLI, "mcp.enabled", &serde_json::json!(false));
    assert!(refused.is_err());
    assert!(env.ctl.reset_setting(CLI, "mcp.enabled").is_err());
    env.ctl.ceilings().unwrap();
    assert!(env.ctl.mcp_enabled().unwrap());

    assert!(!env.ctl.set_mcp_enabled(CLI, false).unwrap().enabled);
    assert!(env.ctl.admit(mcp).is_err());

    let audit = env.ctl.audit(100).unwrap();
    let ops: Vec<_> = audit
        .iter()
        .filter(|e| e.action.starts_with("mcp."))
        .map(|e| (e.client, e.action.as_str(), e.ok))
        .collect();
    assert_eq!(
        ops,
        [
            (ClientKind::Cli, "mcp.disable", true),
            (ClientKind::Mcp, "mcp.enable", false),
            (ClientKind::Mcp, "mcp.disable", false),
            (ClientKind::Cli, "mcp.enable", true),
        ]
    );
}

/// An agent caller with `project` as its project directory.
fn agent_in(env: &Env, project: &Path) -> Caller {
    let (caller, ignored) = env
        .ctl
        .mcp_caller(project.to_str(), Some("test-agent 1.0".into()));
    assert_eq!(ignored, None);
    caller
}

fn not_allowed<T: std::fmt::Debug>(r: Result<T>) -> String {
    match r {
        Err(ControllerError::NotAllowed(m)) => m,
        other => panic!("expected NotAllowed, got {other:?}"),
    }
}

#[test]
fn agents_reach_only_their_project_and_allowed_dirs() {
    let env = running_guest("pth");
    let user = env.user_dir();
    let (project, other) = (user.join("proj"), user.join("other"));
    for d in [&project, &other] {
        std::fs::create_dir_all(d).unwrap();
        std::fs::write(d.join("f"), b"x").unwrap();
    }
    let agent = agent_in(&env, &project);
    let check = |path: &Path| env.ctl.host_path(&agent, path, "the path");

    let inside = check(&project.join("f")).unwrap();
    // The plain form on Windows (`C:\…`, not `\?\C:\…`).
    let canonical = std::fs::canonicalize(project.join("f")).unwrap();
    assert_eq!(inside, crate::access::plain(canonical));
    // Not created yet, e.g. a download destination.
    check(&project.join("out/new")).unwrap();
    let m = not_allowed(check(&other.join("f")));
    assert!(
        m.contains("outside the agent's paths") && m.contains("avm mcp allow"),
        "{m}"
    );
    not_allowed(check(&project.join("../other/f")));
    assert!(check(&project.join("nope/../../other")).is_err());
    assert!(matches!(
        check(Path::new("relative/f")),
        Err(ControllerError::Invalid { .. })
    ));
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&other, project.join("link")).unwrap();
        not_allowed(check(&project.join("link/f")));
    }
    // A-VM's own data stays out of reach, even when allowed.
    env.ctl.allow_mcp_dir(CLI, env.ctl.layout().root()).unwrap();
    let m = not_allowed(check(&env.ctl.layout().root().join("avm.db")));
    assert!(m.contains("A-VM's own data"), "{m}");
    // The user's paths are not checked.
    assert_eq!(
        env.ctl.host_path(CLI, &other.join("f"), "x").unwrap(),
        other.join("f")
    );

    // Allowing a directory lets the agent use it; only the user can.
    not_allowed(env.ctl.allow_mcp_dir(&agent, &other));
    let status = env.ctl.allow_mcp_dir(CLI, &other).unwrap();
    // Shown in the plain form, without `\\?\` on Windows.
    let real_other = crate::access::plain(std::fs::canonicalize(&other).unwrap());
    assert!(
        status
            .allowed_dirs
            .contains(&real_other.to_string_lossy().into_owned()),
        "{:?}",
        status.allowed_dirs
    );
    check(&other.join("f")).unwrap();
    env.ctl.allow_mcp_dir(CLI, &other).unwrap();
    assert_eq!(env.ctl.mcp_status(CLI).unwrap().allowed_dirs.len(), 2);
    assert!(env.ctl.allow_mcp_dir(CLI, Path::new("/")).is_err());
    assert!(env.ctl.allow_mcp_dir(CLI, &other.join("f")).is_err());
    not_allowed(env.ctl.disallow_mcp_dir(&agent, &other));
    env.ctl.disallow_mcp_dir(CLI, &other).unwrap();
    not_allowed(check(&other.join("f")));
    assert!(matches!(
        env.ctl.disallow_mcp_dir(CLI, &other),
        Err(ControllerError::NotFound(_))
    ));

    // The agent's status names its project directory.
    let status = env.ctl.mcp_status(&agent).unwrap();
    assert_eq!(
        status.project_dir.map(PathBuf::from),
        Some(std::fs::canonicalize(&project).unwrap())
    );
}

#[test]
fn every_path_taking_operation_checks_agent_paths() {
    let env = running_guest("ops");
    env.record_template("deb", GuestOs::Linux, true);
    let user = env.user_dir();
    let (project, other) = (user.join("proj"), user.join("other"));
    std::fs::create_dir_all(project.join("proj")).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    for d in [&project, &other] {
        std::fs::write(d.join("disk.iso"), b"iso").unwrap();
        std::fs::write(d.join("suite.yaml"), SUITE).unwrap();
    }
    let outside = other.join("disk.iso");
    let agent = agent_in(&env, &project);

    not_allowed(env.ctl.add_media(&agent, &add(&outside, None, false)));
    not_allowed(env.ctl.import_vm(
        &agent,
        &ImportVm {
            name: "imp".into(),
            image: outside.clone(),
            guest_os: GuestOs::Linux,
            vcpus: None,
            memory_mib: None,
            firmware: None,
            disk_bus: None,
            disk_size_bytes: None,
            display: None,
        },
    ));
    not_allowed(
        env.ctl
            .create_template(&agent, &template_req("t", &outside)),
    );
    let up = crate::GuestUpload {
        vm: "g".into(),
        source: other.clone(),
        dest: "w".into(),
        exclude: Vec::new(),
        timeout_secs: None,
    };
    not_allowed(env.ctl.upload_to_guest(&agent, &up, &mut no_progress));
    let down = crate::GuestDownload {
        vm: "g".into(),
        source: "/etc/hostname".into(),
        dest: other.join("h"),
        force: false,
        timeout_secs: None,
    };
    not_allowed(env.ctl.download_from_guest(&agent, &down, &mut no_progress));
    // Nothing reached the guest.
    assert!(env.channel.spawned.lock().unwrap().is_empty());

    // Suites: the file, base_dir, and the project directory they name.
    not_allowed(env.ctl.validate_suite(
        &agent,
        &ValidateSuite {
            file: Some(other.join("suite.yaml")),
            ..Default::default()
        },
    ));
    not_allowed(env.ctl.validate_suite(
        &agent,
        &ValidateSuite {
            yaml: Some(SUITE.into()),
            base_dir: Some(other.clone()),
            ..Default::default()
        },
    ));
    let escape = SUITE.replace(
        "project: {path: proj}",
        &format!("project: {{path: '{}'}}", other.display()),
    );
    let check = env
        .ctl
        .validate_suite(
            &agent,
            &ValidateSuite {
                yaml: Some(escape),
                base_dir: Some(project.clone()),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(
        !check.valid && issue_paths(&check).contains(&"project.path"),
        "{check:?}"
    );
    let ok = env
        .ctl
        .validate_suite(
            &agent,
            &ValidateSuite {
                file: Some(project.join("suite.yaml")),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(
        !issue_paths(&ok).contains(&"project.path"),
        "{:?}",
        ok.issues
    );

    // Host policy stays with the user.
    not_allowed(env.ctl.select_runtime(&agent, "qemu-11.1.0"));
    not_allowed(env.ctl.rollback_runtime(&agent));
    not_allowed(
        env.ctl
            .set_setting(&agent, "max_concurrent_runs", &1.into()),
    );
    not_allowed(env.ctl.reset_setting(&agent, "max_concurrent_runs"));

    // The audit log names the agent.
    let audit = env.ctl.audit(100).unwrap();
    let agent_events: Vec<_> = audit
        .iter()
        .filter(|e| e.client == ClientKind::Mcp)
        .collect();
    assert!(agent_events.len() >= 9, "{agent_events:?}");
    assert!(
        agent_events
            .iter()
            .all(|e| e.client_detail.as_deref() == Some("test-agent 1.0") && !e.ok)
    );
    for action in [
        "media.add",
        "vm.import",
        "template.create",
        "guest.upload",
        "guest.download",
        "runtime.select",
        "runtime.rollback",
        "settings.set",
        "settings.reset",
    ] {
        assert!(agent_events.iter().any(|e| e.action == action), "{action}");
    }
}

#[test]
fn broad_or_missing_project_directories_are_ignored() {
    let env = Env::new("prj");
    let root = if cfg!(windows) { "C:\\" } else { "/" };
    let (caller, why) = env.ctl.mcp_caller(Some(root), None);
    assert_eq!(caller.project_dir, None);
    assert!(why.unwrap().contains("root"));
    let missing = env.user_dir().join("missing");
    let (caller, why) = env.ctl.mcp_caller(missing.to_str(), None);
    assert!(caller.project_dir.is_none() && why.is_some());
    if let Some(home) = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }) {
        let (caller, why) = env.ctl.mcp_caller(home.to_str(), None);
        assert!(caller.project_dir.is_none());
        assert!(why.unwrap().contains("home directory"));
    }
    // Without a project, nothing but allowed directories is reachable.
    let (lone, why) = env.ctl.mcp_caller(None, None);
    assert_eq!(why, None);
    not_allowed(env.ctl.host_path(&lone, &env.user_dir(), "x"));
}

/// Every file under `dir`, recursively.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(files_under(&p));
        } else {
            out.push(p);
        }
    }
    out
}

#[test]
fn an_ended_run_has_reports_without_secrets() {
    let env = run_env("rep", 3);
    let yaml = "schema: 1
name: reported
targets: [{template: debian, name: deb}]
env:
  TOKEN: {value: s3cr3t-value-42, secret: true}
steps:
  - run: [make]
    env: {OTHER: {value: other-s3cr3t, secret: true}}
  - name: second
    run: ['true']
";
    let (run, _) = run_suite(&env, yaml, false);
    assert_eq!(run.state, RunState::Failed);
    let report = run.report.clone().expect("report.json");
    let junit = run.junit.clone().expect("junit.xml");
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&report).unwrap()).unwrap();
    assert_eq!(json["schema"], 1);
    assert_eq!(json["state"], "failed");
    assert_eq!(json["environment_fresh"], true);
    let t = &json["targets"][0];
    assert_eq!(t["template_id"].as_str().map(str::len), Some(32));
    assert!(t["environment"]["vcpus"].as_u64().is_some(), "{t:#}");
    assert_eq!(t["steps"][0]["result"], "fail");
    assert_eq!(t["steps"][0]["stdout_log"], "logs/0-deb/00-step-1.stdout");
    assert_eq!(t["steps"][1]["result"], "skipped");
    let xml = std::fs::read_to_string(&junit).unwrap();
    assert!(
        xml.contains(
            "<testsuite name=\"deb\" tests=\"2\" failures=\"1\" errors=\"0\" skipped=\"1\""
        ),
        "{xml}"
    );
    // The secret values were sent to the guest...
    let sent = format!("{:?}", env.channel.spawned.lock().unwrap());
    assert!(
        sent.contains("s3cr3t-value-42"),
        "the guest gets the secret"
    );
    // ...but appear in no file of the run, no record and no audit entry.
    for f in files_under(&run.dir) {
        let data = std::fs::read(&f).unwrap();
        let text = String::from_utf8_lossy(&data);
        assert!(
            !text.contains("s3cr3t-value-42") && !text.contains("other-s3cr3t"),
            "{} holds a secret",
            f.display()
        );
    }
    let shown = serde_json::to_string(&env.ctl.show_run(&run.id).unwrap()).unwrap();
    assert!(!shown.contains("s3cr3t"));
    let audit = format!("{:?}", env.ctl.audit(500).unwrap());
    assert!(!audit.contains("s3cr3t"));
}

/// `keep_runs`: older runs go at the end of a run, never one whose VM is
/// still there.
#[test]
fn only_the_newest_runs_are_kept_if_the_user_says_so() {
    let env = run_env("rkeep", 3);
    let ids = |env: &Env| -> Vec<String> {
        let runs = env.ctl.list_runs(None).unwrap();
        runs.into_iter().map(|r| r.id).collect()
    };
    let (with_vm, _) = run_suite(&env, RUN_SUITE, true);
    let old: Vec<RunView> = (0..3)
        .map(|_| run_suite(&env, RUN_SUITE, false).0)
        .collect();
    // Without the setting, all stay.
    assert_eq!(ids(&env).len(), 4);

    // Changing it deletes nothing yet: that would be a surprise.
    env.ctl.set_setting(CLI, "keep_runs", &2u64.into()).unwrap();
    assert_eq!(ids(&env).len(), 4);
    let (new, _) = run_suite(&env, RUN_SUITE, false);
    let stay = [&new.id, &old[2].id, &with_vm.id].map(String::clone);
    assert_eq!(ids(&env), stay);
    assert!(new.dir.is_dir() && old[2].dir.is_dir() && with_vm.dir.is_dir());
    assert!(!old[0].dir.exists() && !old[1].dir.exists());

    // It is in the audit log, as something `avmd` did.
    let deleted: Vec<_> = env
        .ctl
        .audit(100)
        .unwrap()
        .into_iter()
        .filter(|e| e.action == "test.delete")
        .map(|e| (e.client, e.target.unwrap(), e.ok))
        .collect();
    assert_eq!(deleted.len(), 2, "{deleted:?}");
    for run in &old[..2] {
        let target = format!("run:{}", run.id);
        assert!(deleted.contains(&(ClientKind::Avmd, target, true)));
    }
}

/// The run that just ended stays, even if others started later.
#[test]
fn a_run_is_not_deleted_at_its_own_end() {
    let env = run_env("rkeeo", 0);
    env.ctl.set_setting(CLI, "keep_runs", &1u64.into()).unwrap();
    // The first run still works while the second one starts and ends.
    let debian = env.ctl.show_template("debian").unwrap();
    let begun = record_run(&env, &debian);
    let (second, _) = run_suite(&env, RUN_SUITE, false);
    std::thread::sleep(Duration::from_millis(5));
    env.ctl
        .store()
        .set_run_state(&begun, avm_domain::RunState::Passed, None)
        .unwrap();
    env.ctl.tidy_runs();
    let left = env.ctl.list_runs(None).unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].id, begun);
    assert!(!second.dir.exists());
}

#[test]
fn ended_runs_can_be_deleted_but_not_with_a_kept_vm() {
    let env = run_env("rdel", 3);
    let (kept, _) = run_suite(&env, RUN_SUITE, true);
    assert!(kept.targets[0].vm_preserved);
    let err = env.ctl.delete_run(CLI, &kept.id).unwrap_err();
    assert!(matches!(err, ControllerError::Conflict(_)), "{err}");
    assert!(err.to_string().contains("vm delete"), "{err}");

    let (run, _) = run_suite(&env, RUN_SUITE, false);
    assert!(run.dir.is_dir());
    let deleted = env.ctl.delete_run(CLI, &run.id[..8]).unwrap();
    assert_eq!(
        (deleted.id.as_str(), deleted.leftover),
        (run.id.as_str(), None)
    );
    assert!(!run.dir.exists());
    assert!(matches!(
        env.ctl.show_run(&run.id),
        Err(ControllerError::NotFound(_))
    ));
    assert!(env.ctl.delete_run(CLI, &run.id).is_err());

    // Once its VM is gone, the kept run can go too.
    let vm = kept.targets[0].vm_id.clone().unwrap();
    env.ctl.delete_vm(CLI, &vm, false).unwrap();
    env.ctl.delete_run(CLI, &kept.id).unwrap();
    let actions: Vec<_> = env
        .ctl
        .audit(100)
        .unwrap()
        .into_iter()
        .filter(|e| e.action == "test.delete")
        .map(|e| e.ok)
        .collect();
    assert_eq!(actions.iter().filter(|ok| **ok).count(), 2, "{actions:?}");
    assert!(actions.contains(&false));
}

/// A running VM of the user's from the Debian template.
fn running_user_vm(env: &Env, name: &str) -> String {
    let vm = env
        .ctl
        .create_vm_from_template(CLI, &from_template(name, "debian", None))
        .unwrap();
    env.ctl.start_vm(CLI, name).unwrap();
    vm.id
}

#[test]
fn a_persistent_run_uses_the_vm_and_leaves_it_running() {
    let env = run_env("per", 3);
    // The step lasts long enough that the run is still active when the
    // test, on a loaded machine, gets to its event.
    env.channel.exec.lock().unwrap().delay = Duration::from_millis(1500);
    let vm = running_user_vm(&env, "mine");
    let before = env.backend.requests.lock().unwrap().len();
    let req = RunSuite {
        vm: Some("mine".into()),
        ..suite_req(RUN_SUITE, false)
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let run = env.ctl.submit_run(CLI, &req, Some(tx)).unwrap();
    assert_eq!(run.mode, avm_domain::RunMode::Persistent);
    // While it runs, the VM is the run's: clients cannot stop it.
    let mut guarded = false;
    while let Ok(e) = rx.recv_timeout(Duration::from_secs(30)) {
        if !guarded && matches!(e, RunEvent::StepStarted { .. }) {
            let err = env.ctl.force_stop_vm(CLI, "mine").unwrap_err();
            assert!(err.to_string().contains("belongs to test run"), "{err}");
            guarded = true;
        }
    }
    assert!(guarded);
    let run = env.ctl.show_run(&run.id).unwrap();
    assert_eq!(run.state, RunState::Failed, "{run:#?}");
    let t = &run.targets[0];
    assert_eq!(t.vm_id.as_deref(), Some(vm.as_str()));
    assert!(!t.vm_preserved);
    // No VM was created, started or stopped; the user's VM still runs.
    assert_eq!(env.backend.requests.lock().unwrap().len(), before);
    let shown = env.ctl.show_vm("mine").unwrap();
    assert_eq!(shown.state, VmState::Running);
    assert_eq!(env.ctl.list_vms(true).unwrap().len(), 1);
    let report: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(run.report.unwrap()).unwrap()).unwrap();
    assert_eq!(report["mode"], "persistent");
    assert_eq!(report["environment_fresh"], false);
    // The run has ended: the VM is the user's again, and the run can go.
    env.ctl.force_stop_vm(CLI, "mine").unwrap();
    env.ctl.delete_run(CLI, &run.id).unwrap();
    assert!(env.ctl.show_vm("mine").is_ok());
}

#[test]
fn persistent_runs_are_refused_on_unfit_vms() {
    let env = run_env("perno", 0);
    let try_run = |vm: &str, yaml: &str, preserve: bool| {
        let req = RunSuite {
            vm: Some(vm.into()),
            ..suite_req(yaml, preserve)
        };
        env.ctl.submit_run(CLI, &req, None).unwrap_err()
    };
    // Stopped.
    env.ctl
        .create_vm_from_template(CLI, &from_template("off", "debian", None))
        .unwrap();
    let err = try_run("off", RUN_SUITE, false);
    assert!(matches!(err, ControllerError::InvalidState(_)), "{err}");
    running_user_vm(&env, "on");
    // Preserve, more than one target, unknown VM.
    assert!(
        try_run("on", RUN_SUITE, true)
            .to_string()
            .contains("preserve")
    );
    let err = try_run("on", TWO_TARGETS, false);
    assert!(err.to_string().contains("one target"), "{err}");
    assert!(matches!(
        try_run("nope", RUN_SUITE, false),
        ControllerError::NotFound(_)
    ));
    // A Windows-only step cannot run on a Linux VM.
    let windows = "schema: 1\nname: w\ntargets: [{template: any}]\n\
                   steps: [{script: x, shell: powershell}]\n";
    let err = try_run("on", windows, false);
    assert!(matches!(err, ControllerError::Invalid { .. }), "{err}");
    // Nor can a VM that boots no ISO restart without one.
    let boot = "schema: 3\nname: b\ntargets: [{template: any}]\nsteps: [{boot: disk}]\n";
    let err = format!("{:?}", try_run("on", boot, false));
    assert!(err.contains("this run uses an existing VM"), "{err}");
    // A template that does not exist does not matter on an existing VM.
    let any = "schema: 1\nname: a\ntargets: [{template: gone}]\nsteps: [{run: ['true']}]\n";
    let req = RunSuite {
        vm: Some("on".into()),
        ..suite_req(any, false)
    };
    let run = env.ctl.submit_run(CLI, &req, None).unwrap();
    // A second run on the same VM waits for nobody: it is refused.
    let err = try_run("on", any, false);
    assert!(err.to_string().contains("in use"), "{err}");
    env.ctl.cancel_run(CLI, &run.id).ok();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !env.ctl.show_run(&run.id).unwrap().state.is_final() {
        assert!(Instant::now() < deadline, "the run did not end");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(env.ctl.show_vm("on").unwrap().state, VmState::Running);
}

#[test]
fn recovery_leaves_the_vm_of_a_persistent_run_alone() {
    let env = run_env("perrec", 0);
    let vm = running_user_vm(&env, "mine");
    let mut store = env.ctl.store();
    let suite = avm_test_spec::parse(RUN_SUITE).unwrap();
    let run = store
        .insert_run(&avm_storage::NewRun {
            suite_name: suite.name.clone(),
            spec_hash: avm_test_spec::spec_hash(&suite),
            spec_json: avm_test_spec::canonical_json(&suite),
            suite_file: None,
            project_dir: None,
            mode: avm_domain::RunMode::Persistent,
            preserve: false,
            client: CLI.kind,
            targets: vec![avm_storage::NewRunTarget {
                name: "deb".into(),
                template_ref: "debian".into(),
                template_id: None,
                template_sha512: None,
                vm_id: Some(vm.clone()),
                vm_name: Some("mine".into()),
                helpers: Vec::new(),
            }],
        })
        .unwrap();
    store
        .set_run_state(&run.id, RunState::Running, None)
        .unwrap();
    drop(store);
    let recovered = env.ctl.recover_runs().unwrap();
    assert_eq!(recovered, std::slice::from_ref(&run.id));
    assert_eq!(env.ctl.show_run(&run.id).unwrap().state, RunState::Error);
    assert!(env.ctl.show_vm(&vm).is_ok(), "the user's VM is kept");
}

#[test]
fn a_requested_display_is_kept() {
    let env = Env::new("cddisp");
    let user = env.user_dir();
    let iso = write_iso(&user, "netinst.iso", 3);
    env.ctl
        .add_media(CLI, &add(&iso, Some("netinst"), false))
        .unwrap();
    // A Linux VM has no screen by default; asked for one, it gets it.
    let plain = env.ctl.create_vm(CLI, &create("plain", None)).unwrap();
    assert_eq!(plain.config.display, avm_domain::Display::None);
    let screen = env
        .ctl
        .create_vm(
            CLI,
            &CreateVm {
                display: Some(avm_domain::Display::Vga),
                ..create("screen", None)
            },
        )
        .unwrap();
    assert_eq!(screen.config.display, avm_domain::Display::Vga);
    // From an ISO the default is a screen, but an explicit none wins.
    let headless = env
        .ctl
        .create_vm(
            CLI,
            &CreateVm {
                cdrom: Some("netinst".into()),
                display: Some(avm_domain::Display::None),
                ..create("headless", Some(1 << 30))
            },
        )
        .unwrap();
    assert_eq!(headless.config.display, avm_domain::Display::None);
}

#[test]
fn a_vm_created_with_a_cdrom_boots_from_it() {
    let env = Env::new("cdcreate");
    let user = env.user_dir();
    let iso = write_iso(&user, "netinst.iso", 3);
    env.ctl
        .add_media(CLI, &add(&iso, Some("netinst"), false))
        .unwrap();

    let vm = env
        .ctl
        .create_vm(
            CLI,
            &CreateVm {
                cdrom: Some("netinst".into()),
                ..create("inst", Some(1 << 30))
            },
        )
        .unwrap();
    assert_eq!(vm.config.cdroms, vec![iso.clone()]);
    assert_eq!(
        vm.config.boot,
        BootDevice::Disk,
        "the disk stays first; an empty one falls through to the ISO"
    );
    assert_eq!(vm.config.display, avm_domain::Display::Vga);
    assert_eq!(vm.media.len(), 1);
    assert_eq!(vm.media[0].name.as_deref(), Some("netinst"));
    assert!(vm.config.system_disk.is_some());

    // An unknown medium or a missing file refuses the whole create: no VM,
    // no disk.
    assert!(matches!(
        env.ctl.create_vm(
            CLI,
            &CreateVm {
                cdrom: Some("nope".into()),
                ..create("bad", Some(1 << 30))
            }
        ),
        Err(ControllerError::NotFound(_))
    ));
    std::fs::remove_file(&iso).unwrap();
    assert!(matches!(
        env.ctl.create_vm(
            CLI,
            &CreateVm {
                cdrom: Some("netinst".into()),
                ..create("gone", None)
            }
        ),
        Err(ControllerError::NotFound(_))
    ));
    let names: Vec<_> = env
        .ctl
        .list_vms(false)
        .unwrap()
        .into_iter()
        .map(|v| v.name)
        .collect();
    assert_eq!(names, vec!["inst"]);
    assert_eq!(env.ctl.list_disks().unwrap().len(), 1);
}

#[test]
fn storage_usage_counts_vms_disks_and_the_rest() {
    let env = Env::new("usage");
    let vm = env.ctl.create_vm(CLI, &create("used", Some(GIB))).unwrap();
    let attached = &vm.disks[0];
    std::fs::write(&attached.path, vec![7u8; 64 * 1024]).unwrap();
    let loose = env
        .ctl
        .create_disk(
            CLI,
            &CreateDisk {
                size_bytes: GIB,
                vm: None,
                bus: None,
            },
        )
        .unwrap();
    std::fs::write(&loose.path, vec![7u8; 32 * 1024]).unwrap();
    std::fs::write(
        env.ctl.layout().root().join("stray.bin"),
        vec![1u8; 16 * 1024],
    )
    .unwrap();

    let usage = env.ctl.storage_usage().unwrap();
    assert_eq!(usage.data_dir, env.ctl.layout().root());
    let disk = |id: &str| {
        usage
            .items
            .iter()
            .find(|i| i.kind == "disk" && i.id == id)
            .unwrap()
    };
    let a = disk(&attached.id);
    assert!(a.bytes >= 64 * 1024, "{a:?}");
    assert_eq!(a.vm_id.as_deref(), Some(vm.id.as_str()));
    assert_eq!(a.name, "used");
    assert!(a.in_data_dir);
    let l = disk(&loose.id);
    assert!(l.bytes >= 32 * 1024 && l.vm_id.is_none(), "{l:?}");
    let v = usage.items.iter().find(|i| i.kind == "vm").unwrap();
    assert_eq!(
        (v.id.as_str(), v.state.as_deref()),
        (vm.id.as_str(), Some("stopped"))
    );
    // The disks count once, as disks; the stray file and the database are other.
    assert!(usage.other_bytes >= 16 * 1024, "{usage:?}");
    assert!(usage.items_bytes >= 96 * 1024, "{usage:?}");
    assert!(usage.free_bytes.is_some_and(|b| b > 0));
    // Largest first.
    assert!(usage.items.windows(2).all(|w| w[0].bytes >= w[1].bytes));
}

// ---- runtime.install (ADR-0032) -------------------------------------------

/// An installer without network or NSIS: the download writes `payload`, the
/// install writes a file into the target and, when `tree_ok`, makes the
/// fake runtimes accept it.
struct FakeInstaller {
    entries: Vec<avm_qemu::RuntimeEntry>,
    payload: Vec<u8>,
    tree_ok: bool,
    runtimes: Arc<FakeRuntimes>,
    downloads: Arc<AtomicU32>,
    runs: Arc<AtomicU32>,
}

impl RuntimeInstaller for FakeInstaller {
    fn entries(&self) -> Vec<avm_qemu::RuntimeEntry> {
        self.entries.clone()
    }

    fn download(
        &self,
        _url: &str,
        max_bytes: u64,
        dest: &Path,
        progress: &mut dyn FnMut(u64) -> bool,
    ) -> std::result::Result<(), String> {
        self.downloads.fetch_add(1, Ordering::SeqCst);
        assert!(!dest.exists());
        if self.payload.len() as u64 > max_bytes {
            return Err("the server sent more than the pinned size".into());
        }
        std::fs::write(dest, &self.payload).unwrap();
        if !progress(self.payload.len() as u64) {
            return Err("cancelled".into());
        }
        Ok(())
    }

    fn run(
        &self,
        installer: &Path,
        target: &Path,
        alive: &mut dyn FnMut() -> bool,
    ) -> std::result::Result<(), InstallerError> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        assert!(installer.is_file());
        assert!(target.is_dir(), "claimed before the installer runs");
        if !alive() {
            return Err(InstallerError::Cancelled("the caller went away".into()));
        }
        std::fs::write(target.join("qemu-system-x86_64.exe"), b"qemu").unwrap();
        if self.tree_ok {
            self.runtimes
                .good
                .lock()
                .unwrap()
                .push((target.to_path_buf(), "11.1.0".into()));
        }
        Ok(())
    }
}

fn sha512_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha512};
    Sha512::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn pinned_entry(installer: &[u8]) -> avm_qemu::RuntimeEntry {
    let h = sha512_hex(b"x");
    let json = serde_json::json!({
        "schema": 1,
        "runtimes": [{
            "id": "qemu-11.1.0-test",
            "platform": avm_qemu::host_platform(),
            "version": "11.1.0",
            "install_dir_name": "qemu-11.1.0",
            "source": {
                "publisher": "test",
                "url": "https://example.invalid/w64/qemu-setup.exe",
                "installer_sha512": sha512_hex(installer),
                "installer_bytes": installer.len(),
                "signature": "none",
                "checked": "2026-12-20"
            },
            "license": "GPL-2.0-only",
            "executables": {
                avm_qemu::executable_name("qemu-system-x86_64"): h,
                avm_qemu::executable_name("qemu-img"): h
            },
            "code_set": { "rule": "dlls+executables", "files": 2, "sha512": h }
        }]
    });
    avm_qemu::RuntimeManifest::parse(&json.to_string())
        .unwrap()
        .runtimes
        .remove(0)
}

struct InstallEnv {
    env: Env,
    root: PathBuf,
    downloads: Arc<AtomicU32>,
    runs: Arc<AtomicU32>,
}

/// An `Env` whose fake installer downloads `payload` for an entry pinned to
/// `pinned`.
fn install_env(tag: &str, pinned: &[u8], payload: &[u8], tree_ok: bool) -> InstallEnv {
    let downloads = Arc::new(AtomicU32::new(0));
    let runs = Arc::new(AtomicU32::new(0));
    let make = |runtimes: &Arc<FakeRuntimes>| -> Box<dyn RuntimeInstaller> {
        Box::new(FakeInstaller {
            entries: vec![pinned_entry(pinned)],
            payload: payload.to_vec(),
            tree_ok,
            runtimes: Arc::clone(runtimes),
            downloads: Arc::clone(&downloads),
            runs: Arc::clone(&runs),
        })
    };
    let env = Env::build(tag, Some(&make));
    let root = env
        .ctl
        .layout()
        .root()
        .parent()
        .unwrap()
        .join("runtime-root");
    *env.runtimes.root.lock().unwrap() = Some(root.clone());
    InstallEnv {
        env,
        root,
        downloads,
        runs,
    }
}

fn phases<'a>(seen: &'a Mutex<Vec<&'static str>>) -> impl FnMut(InstallProgress) -> bool + 'a {
    move |p| {
        let mut seen = seen.lock().unwrap();
        if seen.last() != Some(&p.phase) {
            seen.push(p.phase);
        }
        true
    }
}

#[test]
fn a_pinned_runtime_is_installed_checked_and_recorded_but_not_selected() {
    let e = install_env("inst", b"installer", b"installer", true);
    let list = e.env.ctl.list_runtimes().unwrap();
    assert_eq!(list.installable.len(), 1);
    assert_eq!(list.installable[0].id, "qemu-11.1.0-test");
    assert_eq!(list.installable[0].installer_bytes, Some(9));

    let seen = Mutex::new(Vec::new());
    let done = e
        .env
        .ctl
        .install_runtime(CLI, None, &mut phases(&seen))
        .unwrap();
    let target = e.root.join("qemu-11.1.0");
    assert_eq!(done.dir, target);
    assert_eq!(
        (done.manifest_id.as_str(), done.downloaded),
        ("qemu-11.1.0-test", true)
    );
    assert_eq!(done.facts.version, "11.1.0");
    assert_eq!(
        *seen.lock().unwrap(),
        ["download", "verify", "install", "check"]
    );
    assert!(target.join("qemu-system-x86_64.exe").is_file());
    // The installer is deleted after success; the runtime is recorded, not
    // selected, and no longer installable.
    let downloads = e
        .env
        .ctl
        .layout()
        .root()
        .join("downloads")
        .join("qemu-11.1.0-test");
    assert!(!downloads.join("qemu-setup.exe").exists());
    let list = e.env.ctl.list_runtimes().unwrap();
    assert!(list.installable.is_empty());
    let recorded = e.env.ctl.store().list_runtimes().unwrap();
    assert_eq!(recorded.len(), 1);
    assert!(!recorded[0].selected);
    assert_eq!(*e.env.runtimes.selected.lock().unwrap(), None);
    let audit = e.env.ctl.audit(1).unwrap();
    assert_eq!(
        (audit[0].action.as_str(), audit[0].ok),
        ("runtime.install", true)
    );
    assert!(
        audit[0]
            .detail
            .as_deref()
            .unwrap()
            .contains(&sha512_hex(b"installer"))
    );

    // A second install of the same entry finds the directory and stops.
    let err = e
        .env
        .ctl
        .install_runtime(CLI, None, &mut |_| true)
        .unwrap_err();
    assert!(matches!(err, ControllerError::Conflict(_)), "{err}");
    assert!(err.to_string().contains("never installs over"), "{err}");
    assert_eq!(e.downloads.load(Ordering::SeqCst), 1);
}

#[test]
fn a_download_that_does_not_match_runs_nothing() {
    let e = install_env("instbad", b"installer", b"installex", true);
    let err = e
        .env
        .ctl
        .install_runtime(CLI, None, &mut |_| true)
        .unwrap_err();
    assert!(
        err.to_string().contains("does not match A-VM's manifest"),
        "{err}"
    );
    assert_eq!(e.runs.load(Ordering::SeqCst), 0, "nothing ran");
    assert!(!e.root.join("qemu-11.1.0").exists(), "the claim is removed");
    let downloads = e
        .env
        .ctl
        .layout()
        .root()
        .join("downloads")
        .join("qemu-11.1.0-test");
    assert!(
        !downloads.join("qemu-setup.exe").exists(),
        "the bad file is deleted"
    );
    let audit = e.env.ctl.audit(1).unwrap();
    assert_eq!(
        (audit[0].action.as_str(), audit[0].ok),
        ("runtime.install", false)
    );
}

#[test]
fn a_tree_that_fails_its_check_is_removed_and_the_installer_kept() {
    let e = install_env("insttree", b"installer", b"installer", false);
    let err = e
        .env
        .ctl
        .install_runtime(CLI, None, &mut |_| true)
        .unwrap_err();
    assert!(err.to_string().contains("did not pass its check"), "{err}");
    assert!(!e.root.join("qemu-11.1.0").exists());
    // Kept for a retry, which reuses it without downloading again.
    let downloads = e
        .env
        .ctl
        .layout()
        .root()
        .join("downloads")
        .join("qemu-11.1.0-test");
    assert!(downloads.join("qemu-setup.exe").is_file());
    let _ = e.env.ctl.install_runtime(CLI, None, &mut |_| true);
    assert_eq!(e.downloads.load(Ordering::SeqCst), 1, "reused");
    assert_eq!(e.runs.load(Ordering::SeqCst), 2);
}

#[test]
fn nothing_is_installed_over_an_existing_directory() {
    let e = install_env("instex", b"installer", b"installer", true);
    std::fs::create_dir_all(e.root.join("qemu-11.1.0")).unwrap();
    std::fs::write(e.root.join("qemu-11.1.0").join("mine.txt"), b"keep").unwrap();
    let err = e
        .env
        .ctl
        .install_runtime(CLI, None, &mut |_| true)
        .unwrap_err();
    assert!(matches!(err, ControllerError::Conflict(_)), "{err}");
    assert_eq!(e.downloads.load(Ordering::SeqCst), 0);
    assert!(
        e.root.join("qemu-11.1.0").join("mine.txt").is_file(),
        "untouched"
    );
    assert!(e.env.ctl.list_runtimes().unwrap().installable.is_empty());
}

#[test]
fn a_caller_that_goes_away_cancels_the_install() {
    let e = install_env("instgone", b"installer", b"installer", true);
    // Gone during the download.
    let err = e
        .env
        .ctl
        .install_runtime(CLI, None, &mut |_| false)
        .unwrap_err();
    assert!(err.to_string().contains("cancelled"), "{err}");
    assert!(!e.root.join("qemu-11.1.0").exists());
    // Gone while the installer runs.
    let mut calls = 0;
    let err = e
        .env
        .ctl
        .install_runtime(CLI, None, &mut |p| {
            calls += 1;
            p.phase != "install"
        })
        .unwrap_err();
    assert!(err.to_string().contains("cancelled"), "{err}");
    assert!(calls > 0);
    assert!(!e.root.join("qemu-11.1.0").exists());
}

#[test]
fn agents_and_hosts_without_a_pinned_runtime_install_nothing() {
    let e = install_env("instmcp", b"installer", b"installer", true);
    let agent = Caller::of(avm_domain::ClientKind::Mcp);
    let err = e
        .env
        .ctl
        .install_runtime(&agent, None, &mut |_| true)
        .unwrap_err();
    assert!(matches!(err, ControllerError::NotAllowed(_)), "{err}");
    let err = e
        .env
        .ctl
        .install_runtime(CLI, Some("qemu-9"), &mut |_| true)
        .unwrap_err();
    assert!(matches!(err, ControllerError::NotFound(_)), "{err}");
    assert_eq!(e.downloads.load(Ordering::SeqCst), 0);

    let make = |_: &Arc<FakeRuntimes>| -> Box<dyn RuntimeInstaller> { Box::new(NoInstaller) };
    let linux = Env::build("instnone", Some(&make));
    let err = linux
        .ctl
        .install_runtime(CLI, None, &mut |_| true)
        .unwrap_err();
    assert!(matches!(err, ControllerError::InvalidState(_)), "{err}");
    assert!(err.to_string().contains("qemu-kvm"), "{err}");
    assert!(linux.ctl.list_runtimes().unwrap().installable.is_empty());
}

#[test]
fn a_running_install_is_offered_as_installing_and_not_listed_as_a_runtime() {
    let e = install_env("instrun", b"installer", b"installer", true);
    // The fake runtimes find the target in the managed root.
    let target = e.root.join("qemu-11.1.0");
    e.env
        .runtimes
        .candidates
        .lock()
        .unwrap()
        .push(avm_qemu::RuntimeCandidate {
            dir: target.clone(),
            source: avm_qemu::RuntimeSource::ManagedRoot,
            manifest_id: Some("qemu-11.1.0-test".into()),
            manifest_version: Some("11.1.0".into()),
            problem: None,
        });
    // While the installer runs: claimed, offered as installing, not listed.
    let mut during = None;
    e.env
        .ctl
        .install_runtime(CLI, None, &mut |p| {
            if p.phase == "install" && during.is_none() {
                during = Some(e.env.ctl.list_runtimes().unwrap());
                assert_eq!(e.env.ctl.active_operations(), 1);
            }
            true
        })
        .unwrap();
    let during = during.expect("a list while installing");
    assert!(
        during
            .runtimes
            .iter()
            .all(|r| !avm_qemu::same_dir(&r.dir, &target)),
        "{:?}",
        during.runtimes
    );
    assert_eq!(during.installable.len(), 1);
    assert!(during.installable[0].installing);
    // Afterwards: listed, not offered.
    let after = e.env.ctl.list_runtimes().unwrap();
    assert!(
        after
            .runtimes
            .iter()
            .any(|r| avm_qemu::same_dir(&r.dir, &target))
    );
    assert!(after.installable.is_empty());
}

#[test]
fn the_runtime_in_use_stays_selected_after_an_install() {
    let e = install_env("instkeep", b"installer", b"installer", true);
    // Found by the automatic search, nothing selected.
    let old = e.env.ctl.layout().root().parent().unwrap().join("usr-bin");
    e.env
        .runtimes
        .good
        .lock()
        .unwrap()
        .push((old.clone(), "10.2.0".into()));
    *e.env.runtimes.auto.lock().unwrap() = Some(old.clone());

    let done = e.env.ctl.install_runtime(CLI, None, &mut |_| true).unwrap();
    assert_eq!(done.kept_selection.as_deref(), Some(old.as_path()));
    assert_eq!(*e.env.runtimes.selected.lock().unwrap(), Some(old.clone()));
    let selected = e.env.ctl.store().selected_runtime().unwrap().unwrap();
    assert!(avm_qemu::same_dir(&selected.dir, &old));
    let audit = e.env.ctl.audit(1).unwrap();
    assert!(
        audit[0].detail.as_deref().unwrap().contains("kept"),
        "{:?}",
        audit[0].detail
    );
}

#[test]
fn an_unfinished_install_left_behind_is_offered_and_replaced() {
    let e = install_env("instleft", b"installer", b"installer", true);
    let target = e.root.join("qemu-11.1.0");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join(INSTALL_MARKER), b"").unwrap();
    std::fs::write(target.join("half.dll"), b"x").unwrap();
    e.env
        .runtimes
        .candidates
        .lock()
        .unwrap()
        .push(avm_qemu::RuntimeCandidate {
            dir: target.clone(),
            source: avm_qemu::RuntimeSource::ManagedRoot,
            manifest_id: Some("qemu-11.1.0-test".into()),
            manifest_version: Some("11.1.0".into()),
            problem: None,
        });
    let list = e.env.ctl.list_runtimes().unwrap();
    assert!(list.runtimes.is_empty(), "not listed half-written");
    assert_eq!(list.installable.len(), 1);
    assert!(!list.installable[0].installing);

    e.env.ctl.install_runtime(CLI, None, &mut |_| true).unwrap();
    assert!(!target.join("half.dll").exists(), "the leftover is gone");
    assert!(!target.join(INSTALL_MARKER).exists(), "the marker is gone");
    assert!(target.join("qemu-system-x86_64.exe").is_file());
    assert_eq!(e.env.ctl.list_runtimes().unwrap().runtimes.len(), 1);
}

#[test]
fn a_caller_gone_during_the_check_runs_nothing_and_the_audit_names_the_step() {
    let e = install_env("instver", b"installer", b"installer", true);
    let err = e
        .env
        .ctl
        .install_runtime(CLI, None, &mut |p| p.phase != "verify")
        .unwrap_err();
    assert!(err.to_string().contains("cancelled"), "{err}");
    assert_eq!(
        e.runs.load(Ordering::SeqCst),
        0,
        "the installer never started"
    );
    assert!(!e.root.join("qemu-11.1.0").exists());
    let audit = e.env.ctl.audit(1).unwrap();
    assert_eq!(
        audit[0].target.as_deref(),
        Some("runtime-manifest:qemu-11.1.0-test")
    );
    let detail = audit[0].detail.as_deref().unwrap();
    assert!(detail.starts_with("failed at verify ("), "{detail}");
    assert!(detail.contains("qemu-11.1.0"), "{detail}");
}

fn project_dir(tag: &str, files: &[(&str, &[u8])]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("avm-proj-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (name, data) in files {
        std::fs::write(dir.join(name), data).unwrap();
    }
    dir
}

#[test]
fn detects_a_rust_folder() {
    let env = Env::new("pdet");
    let dir = project_dir("rust", &[("Cargo.toml", b"[package]\nname = 'x'\n")]);
    let before = env.ctl.audit(1000).unwrap().len();
    let d = env
        .ctl
        .detect_project(CLI, &DetectProject { dir: dir.clone() })
        .unwrap();
    assert_eq!(d.kinds, ["rust"]);
    assert_eq!(d.suggestion["steps"][1]["script"], "cargo test");
    assert!(
        d.suggestion
            .get("targets")
            .is_none_or(|t| t.as_array().unwrap().is_empty())
    );
    // detection_is_not_audited
    assert_eq!(env.ctl.audit(1000).unwrap().len(), before);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn refuses_a_file_or_a_relative_path_as_dir() {
    let env = Env::new("pdf");
    let dir = project_dir("file", &[("Cargo.toml", b"")]);
    for bad in [dir.join("Cargo.toml"), PathBuf::from("relative")] {
        let e = env
            .ctl
            .detect_project(CLI, &DetectProject { dir: bad })
            .unwrap_err();
        assert!(matches!(e, ControllerError::Invalid { .. }), "{e}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn big_marker_files_are_not_read() {
    let env = Env::new("pbig");
    let big = format!(
        "{{\"scripts\": {{\"test\": \"x\"}}, \"pad\": \"{}\"}}",
        "x".repeat(2 << 20)
    );
    let dir = project_dir("big", &[("package.json", big.as_bytes())]);
    let d = env
        .ctl
        .detect_project(CLI, &DetectProject { dir: dir.clone() })
        .unwrap();
    assert_eq!(d.kinds, ["node"]);
    assert!(
        d.notes
            .iter()
            .any(|n| n.contains("package.json could not be read"))
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn agents_are_held_to_their_paths_in_detection() {
    let env = Env::new("pagt");
    let dir = project_dir("agent", &[("go.mod", b"module x\n")]);
    let mcp = &Caller::of(ClientKind::Mcp);
    let e = env
        .ctl
        .detect_project(mcp, &DetectProject { dir: dir.clone() })
        .unwrap_err();
    assert!(matches!(e, ControllerError::NotAllowed(_)), "{e}");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- Guest passwords ------------------------------------------------------

fn password_req(vm: &str, password: &str) -> GuestSetPassword {
    GuestSetPassword {
        vm: vm.into(),
        password: password.into(),
        wait_secs: None,
    }
}

#[test]
fn a_linux_guest_password_goes_to_chpasswd_on_stdin() {
    let env = running_guest("pwl");
    *env.channel.exec.lock().unwrap() = FakeExec {
        code: Some(0),
        ..FakeExec::default()
    };
    let set = env
        .ctl
        .set_guest_password(CLI, &password_req("g", "s3cret pass"))
        .unwrap();
    assert_eq!(
        (set.vm_name.as_str(), set.user.as_str()),
        ("g", DEFAULT_GUEST_USER)
    );
    let cmd = env.channel.spawned.lock().unwrap()[0].clone();
    assert_eq!(
        (cmd.program.as_str(), &cmd.args[..]),
        ("sudo", &["-n".to_owned(), "chpasswd".to_owned()][..])
    );
    let input = env.channel.input.0.lock().unwrap().clone();
    assert_eq!(
        input,
        format!("{DEFAULT_GUEST_USER}:s3cret pass\n").into_bytes()
    );
    // The audit log names the account, never the password.
    let event = &env.ctl.audit(1).unwrap()[0];
    assert_eq!(
        (event.action.as_str(), event.ok),
        ("guest.set_password", true)
    );
    let detail = event.detail.clone().unwrap();
    assert!(
        detail.contains(DEFAULT_GUEST_USER) && !detail.contains("s3cret"),
        "{detail}"
    );
    assert!(!format!("{:?}", password_req("g", "s3cret")).contains("s3cret"));
}

#[test]
fn a_windows_guest_password_is_set_by_the_bootstrap() {
    let env = running_windows_guest("pww");
    *env.channel.exec.lock().unwrap() = FakeExec {
        code: Some(0),
        ..FakeExec::default()
    };
    env.ctl
        .set_guest_password(CLI, &password_req("g", "Pa$$'word"))
        .unwrap();
    let cmd = env.channel.spawned.lock().unwrap()[0].clone();
    assert_eq!(cmd.program, "powershell.exe");
    assert!(!cmd.args.join(" ").contains("word"));
    let (values, rest) = windows_values(&env);
    assert!(rest.is_empty());
    assert_eq!(values["password"], "Pa$$'word");
}

#[test]
fn guest_passwords_are_checked_and_failures_explained() {
    let env = running_guest("pwf");
    for bad in ["", "two\nlines"] {
        let e = env
            .ctl
            .set_guest_password(CLI, &password_req("g", bad))
            .unwrap_err();
        assert!(matches!(e, ControllerError::Invalid { .. }), "{e}");
    }
    assert!(env.channel.spawned.lock().unwrap().is_empty());

    *env.channel.exec.lock().unwrap() = FakeExec {
        stderr: b"chpasswd: (user avm) pam_chauthtok() failed\n".to_vec(),
        code: Some(1),
        ..FakeExec::default()
    };
    let e = env
        .ctl
        .set_guest_password(CLI, &password_req("g", "abc"))
        .unwrap_err();
    assert!(e.to_string().contains("pam_chauthtok"), "{e}");
    let event = &env.ctl.audit(1).unwrap()[0];
    assert_eq!(
        (event.action.as_str(), event.ok),
        ("guest.set_password", false)
    );

    // A stopped VM, and a VM without guest integration, are refused.
    env.ctl.force_stop_vm(CLI, "g").unwrap();
    let e = env
        .ctl
        .set_guest_password(CLI, &password_req("g", "abc"))
        .unwrap_err();
    assert!(e.to_string().contains("not running"), "{e}");
}

// ---- ISO templates (spec 2026-12-21) --------------------------------------

fn iso_req(name: &str, iso: &Path) -> CreateTemplate {
    CreateTemplate {
        name: name.into(),
        guest_os: GuestOs::Linux,
        image: None,
        iso: Some(iso.to_path_buf()),
        edition: None,
        firmware: Some(Firmware::Bios),
        user: None,
        build_timeout_secs: None,
        offline: false,
        boot_menu_enter: None,
        ready_text: Some("done failed=0".into()),
        login_user: None,
        login_password: None,
        from: None,
        from_vm: None,
        setup: None,
        shell: None,
        vcpus: None,
        memory_mib: None,
        disk_size_bytes: None,
    }
}

/// A small ISO 9660 image and its SHA-256.
fn write_live_iso(dir: &Path, name: &str) -> (PathBuf, String) {
    std::fs::create_dir_all(dir).unwrap();
    let path = write_iso(dir, name, 7);
    let (sha, _) = crate::media::hash_file(&path, None).unwrap();
    (path, sha)
}

impl Env {
    fn build_iso_template(&self, req: &CreateTemplate) -> TemplateView {
        let t = self.ctl.create_template(CLI, req).unwrap();
        assert_eq!(t.state, "building");
        self.ctl.wait_for_template_builds();
        self.ctl.show_template(&req.name).unwrap()
    }
}

#[test]
fn an_iso_template_is_copied_and_probed() {
    let env = Env::new("isot");
    *env.backend.live_serial.lock().unwrap() = Some("Booting\ndone failed=0\n".into());
    let (iso, sha) = write_live_iso(&env.user_dir(), "simple.iso");
    let t = env.build_iso_template(&iso_req("simple-os", &iso));
    assert_eq!(t.state, "ready", "{:?}", t.error);
    assert_eq!(t.kind, "live_iso");
    assert_eq!(t.iso_sha256.as_deref(), Some(sha.as_str()));
    assert_eq!(t.ready_text.as_deref(), Some("done failed=0"));
    assert_eq!(t.boot_menu_enter, Some(true));
    assert_eq!(t.size_bytes, Some(18 * 2048));
    let copy = env
        .ctl
        .layout()
        .template_dir(&t.id)
        .unwrap()
        .join("live.iso");
    assert_eq!(t.disk_path, copy);
    assert_eq!(std::fs::read(&copy).unwrap(), std::fs::read(&iso).unwrap());
    assert_eq!(
        crate::media::hash_file(&iso, None).unwrap().0,
        sha,
        "the source stays"
    );
    // The probe boot started the copy from its CD-ROM, without a disk.
    let request = env.backend.requests.lock().unwrap().last().unwrap().clone();
    assert_eq!(request.config.cdroms, std::slice::from_ref(&copy));
    assert_eq!(request.config.boot, avm_domain::BootDevice::Cdrom);
    assert!(request.config.system_disk.is_none() && request.config.guest.is_none());
    // A live ISO is watched on its screen: boot menu, stillness, screenshots.
    assert_eq!(request.config.display, avm_domain::Display::Vga);
    // The machine was ended after the probe, and the menu got Enter (a still screen).
    assert!(env.backend.last_machine().lock().unwrap().killed);
    // Disk templates say what they are, too.
    let stored = Store::open(env.ctl.layout().clone()).unwrap();
    let rec = stored.template(&t.id).unwrap().unwrap();
    assert_eq!(rec.config.live_iso.as_ref().unwrap().iso_sha256, sha);
    drop(stored);
}

#[test]
fn an_iso_path_with_spaces_and_umlauts_works() {
    let env = Env::new("isou");
    *env.backend.live_serial.lock().unwrap() = Some("done failed=0\n".into());
    let (iso, _) = write_live_iso(&env.user_dir().join("Mein Ordner"), "Ä ö.iso");
    let t = env.build_iso_template(&iso_req("u", &iso));
    assert_eq!(t.state, "ready", "{:?}", t.error);
}

#[test]
fn a_failed_probe_boot_names_the_stage_and_keeps_a_screenshot() {
    let env = Env::new("isof");
    *env.backend.live_exits.lock().unwrap() = true;
    let (iso, _) = write_live_iso(&env.user_dir(), "bad.iso");
    let t = env.build_iso_template(&iso_req("bad", &iso));
    assert_eq!(t.state, "failed");
    let error = t.error.unwrap();
    assert!(error.contains("ready text"), "{error}");
    let shot = env
        .ctl
        .layout()
        .template_dir(&t.id)
        .unwrap()
        .join("probe.png");
    assert!(error.contains("probe.png"), "{error}");
    assert_eq!(std::fs::read(shot).unwrap(), b"live screen");
    // A failed build keeps no copy of the ISO.
    assert!(
        !env.ctl
            .layout()
            .template_dir(&t.id)
            .unwrap()
            .join("live.iso")
            .exists()
    );
}

#[test]
fn a_failed_copy_removes_the_partial_iso() {
    let env = Env::new("isoc");
    let (iso, _) = write_live_iso(&env.user_dir(), "gone.iso");
    let req = iso_req("gone", &iso);
    // The source vanishes after the request was accepted.
    let t = env.ctl.create_template(CLI, &{
        let r = req.clone();
        std::fs::remove_file(&iso).unwrap();
        std::fs::create_dir(&iso).unwrap();
        r
    });
    // A directory is no ISO: refused at once, or failed by the build.
    match t {
        Err(e) => assert!(
            matches!(
                e,
                ControllerError::NotFound(_) | ControllerError::Invalid { .. }
            ),
            "{e}"
        ),
        Ok(_) => {
            env.ctl.wait_for_template_builds();
            let t = env.ctl.show_template("gone").unwrap();
            assert_eq!(t.state, "failed");
            let dir = env.ctl.layout().template_dir(&t.id).unwrap();
            assert!(!dir.join("live.iso").exists());
        }
    }
}

#[test]
fn linux_iso_templates_refuse_offline_edition_and_image() {
    let env = Env::new("isor");
    let (iso, _) = write_live_iso(&env.user_dir(), "r.iso");
    let mut offline = iso_req("o", &iso);
    offline.offline = true;
    let mut edition = iso_req("e", &iso);
    edition.edition = Some("Pro".into());
    let mut both = iso_req("b", &iso);
    both.image = Some(iso.clone());
    let mut text = iso_req("t", &iso);
    text.ready_text = Some("two\nlines".into());
    for req in [offline, edition, both, text] {
        let err = env.ctl.create_template(CLI, &req).unwrap_err();
        assert!(
            matches!(err, ControllerError::Invalid { .. }),
            "{}: {err}",
            req.name
        );
    }
    assert!(env.ctl.list_templates().unwrap().is_empty());
}

impl Env {
    /// A ready ISO template `simple-os` whose VMs print `serial` at once.
    fn iso_template(&self, serial: Option<&str>) -> TemplateView {
        *self.backend.live_serial.lock().unwrap() = Some("done failed=0\n".into());
        let (iso, _) = write_live_iso(&self.user_dir(), "simple.iso");
        let t = self.build_iso_template(&iso_req("simple-os", &iso));
        assert_eq!(t.state, "ready", "{:?}", t.error);
        *self.backend.live_serial.lock().unwrap() = serial.map(str::to_owned);
        t
    }
}

#[test]
fn a_vm_from_an_iso_template_boots_the_iso_with_an_empty_disk() {
    let env = Env::new("isov");
    let t = env.iso_template(Some("done failed=0\n"));
    env.images.calls.lock().unwrap().clear();
    let vm = env
        .ctl
        .create_vm_from_template(CLI, &from_template("live", "simple-os", None))
        .unwrap();
    let c = &vm.config;
    assert_eq!(c.cdroms, std::slice::from_ref(&t.disk_path));
    assert_eq!(c.boot, avm_domain::BootDevice::Cdrom);
    assert!(c.guest.is_none());
    assert!(c.system_disk.is_some());
    assert_eq!(c.live_iso.as_ref().unwrap().template_id, t.id);
    assert_eq!(
        env.images.calls.lock().unwrap().as_slice(),
        [format!("create {}", 20 * GIB)]
    );
    assert_eq!(env.ctl.show_template("simple-os").unwrap().vms, ["live"]);
    // Every start presses Enter at the boot menu.
    env.ctl.start_vm(CLI, "live").unwrap();
    let request = env.backend.requests.lock().unwrap().last().unwrap().clone();
    assert!(request.boot_menu_enter);
    env.ctl.force_stop_vm(CLI, "live").unwrap();
}

#[test]
fn an_iso_vm_without_a_screen_is_refused() {
    let env = Env::new("isnd");
    env.iso_template(None);
    let mut req = from_template("live", "simple-os", None);
    req.display = Some(avm_domain::Display::None);
    let err = env
        .ctl
        .create_vm_from_template(CLI, &req)
        .unwrap_err()
        .to_string();
    assert!(err.contains("needs a screen"), "{err}");
    assert!(env.ctl.list_vms(true).unwrap().is_empty());
}

#[test]
fn an_iso_vm_is_ready_on_the_ready_text() {
    let env = Env::new("isor2");
    env.iso_template(Some("Welcome\ndone failed=0\n"));
    env.ctl
        .create_vm_from_template(CLI, &from_template("live", "simple-os", None))
        .unwrap();
    env.ctl.start_vm(CLI, "live").unwrap();
    let ready = env.ctl.wait_ready("live", Some(10)).unwrap();
    assert_eq!(ready.ssh_port, None);
    let shown = env.ctl.show_vm("live").unwrap();
    assert_eq!(
        shown.live_iso.and_then(|l| l.readiness).map(|r| r.ready),
        Some(true)
    );
    env.ctl.force_stop_vm(CLI, "live").unwrap();
}

#[test]
fn an_iso_vm_s_readiness_names_the_stage_on_timeout() {
    let env = Env::new("isos");
    env.iso_template(None);
    env.ctl
        .create_vm_from_template(CLI, &from_template("live", "simple-os", None))
        .unwrap();
    env.ctl.start_vm(CLI, "live").unwrap();
    let err = env.ctl.wait_ready("live", Some(3)).unwrap_err().to_string();
    assert!(err.contains("ready text"), "{err}");
    env.ctl.force_stop_vm(CLI, "live").unwrap();
    // A stopped VM is not waited for.
    let err = env.ctl.wait_ready("live", Some(3)).unwrap_err().to_string();
    assert!(err.contains("not running"), "{err}");
}

#[test]
fn an_iso_template_in_use_cannot_be_deleted() {
    let env = Env::new("isod");
    env.iso_template(None);
    env.ctl
        .create_vm_from_template(CLI, &from_template("live", "simple-os", None))
        .unwrap();
    let err = env
        .ctl
        .delete_template(CLI, "simple-os")
        .unwrap_err()
        .to_string();
    assert!(err.contains("live"), "{err}");
    env.ctl.delete_vm(CLI, "live", true).unwrap();
    env.ctl.delete_template(CLI, "simple-os").unwrap();
}

#[test]
fn an_iso_build_is_stopped_and_deleted() {
    let env = Env::new("isbs");
    // Never ready: the probe boot waits.
    let (iso, _) = write_live_iso(&env.user_dir(), "simple.iso");
    let t = env
        .ctl
        .create_template(CLI, &iso_req("simple-os", &iso))
        .unwrap();
    let err = env.ctl.delete_template(CLI, "simple-os").unwrap_err();
    assert!(err.to_string().contains("still being built"), "{err}");
    let started = Instant::now();
    while env.backend.machines.lock().unwrap().is_empty() {
        assert!(started.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(20));
    }
    // Two at once: one deletes it, the other finds it gone.
    let results = std::thread::scope(|s| {
        [0, 1]
            .map(|_| s.spawn(|| env.ctl.stop_and_delete_template(CLI, "simple-os")))
            .map(|t| t.join().unwrap())
    });
    let deleted = results.iter().filter(|r| r.is_ok()).count();
    assert_eq!(deleted, 1, "{results:?}");
    assert!(started.elapsed() < Duration::from_secs(30));
    assert!(env.ctl.list_templates().unwrap().is_empty());
    assert!(!env.ctl.layout().template_dir(&t.id).unwrap().exists());
    assert!(env.backend.last_machine().lock().unwrap().killed);
    // A finished template is deleted as without it.
    env.iso_template(None);
    env.ctl.stop_and_delete_template(CLI, "simple-os").unwrap();
    let err = env.ctl.stop_and_delete_template(CLI, "simple-os");
    assert!(matches!(err, Err(ControllerError::NotFound(_))));
}

#[test]
fn a_run_uses_another_template_in_place_of_the_suite_s() {
    let (env, _) = iso_run_env("isu", vec![(Duration::ZERO, b"hello\n".to_vec())]);
    let yaml = "schema: 2\nname: live\ntargets: [{template: iso}]\nsteps:\n  - serial: hello\n";
    let submit = |templates: &[(&str, &str)]| {
        let req = RunSuite {
            templates: templates
                .iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect(),
            ..suite_req(yaml, false)
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let run = env.ctl.submit_run(CLI, &req, Some(tx))?;
        rx.iter().for_each(drop);
        env.ctl.show_run(&run.id)
    };
    let run = submit(&[("iso", "simple-os")]).unwrap();
    assert_eq!(run.state, RunState::Passed, "{run:#?}");
    // The target keeps the name it has in the suite.
    assert_eq!(run.targets[0].name, "iso");
    assert_eq!(run.targets[0].template, "simple-os");
    // The hash is the suite's as written, whatever template took part.
    let check = env
        .ctl
        .validate_suite(
            CLI,
            &ValidateSuite {
                yaml: Some(yaml.into()),
                ..ValidateSuite::default()
            },
        )
        .unwrap();
    assert_eq!(Some(run.spec_hash), check.spec_hash);
    let refused = |t: &[(&str, &str)]| submit(t).unwrap_err().to_string();
    let err = refused(&[("isoo", "simple-os")]);
    assert!(
        err.contains("nothing in the suite uses template \"isoo\""),
        "{err}"
    );
    let err = refused(&[("iso", "gone")]);
    assert!(err.contains("gone"), "{err}");
}

#[test]
fn set_password_refuses_an_iso_vm() {
    let env = Env::new("isop");
    env.iso_template(Some("done failed=0\n"));
    env.ctl
        .create_vm_from_template(CLI, &from_template("live", "simple-os", None))
        .unwrap();
    env.ctl.start_vm(CLI, "live").unwrap();
    let err = env
        .ctl
        .set_guest_password(CLI, &password_req("live", "pw"))
        .unwrap_err()
        .to_string();
    assert!(err.contains("account comes from the ISO"), "{err}");
    env.ctl.force_stop_vm(CLI, "live").unwrap();
}

/// A ready ISO template `simple-os` for runs: its VMs are ready at once,
/// then print `later`.
fn iso_run_env(tag: &str, later: Vec<(Duration, Vec<u8>)>) -> (Env, TemplateView) {
    let env = Env::new(tag);
    let t = env.iso_template(Some("done failed=0\n"));
    *env.backend.live_serial_later.lock().unwrap() = later;
    env.ctl
        .set_setting(CLI, "min_free_disk", &0u64.into())
        .unwrap();
    (env, t)
}

fn iso_suite(steps: &str) -> String {
    format!("schema: 2\nname: live\ntargets: [{{template: simple-os, name: os}}]\nsteps:\n{steps}")
}

/// The run's only step and its message.
fn only_step(run: &RunView) -> (StepResult, Option<String>) {
    let s = run.targets[0].steps.last().unwrap();
    (s.result, s.message.clone())
}

#[test]
fn a_serial_step_passes_when_the_text_appears() {
    let (env, _) = iso_run_env(
        "iss1",
        vec![
            (Duration::from_millis(300), b"SIMPLEOS: hel".to_vec()),
            (Duration::from_millis(600), b"lo world\n".to_vec()),
        ],
    );
    let (run, _) = run_suite(
        &env,
        &iso_suite("  - serial: hello world\n    timeout_secs: 20\n"),
        false,
    );
    assert_eq!(run.state, RunState::Passed, "{run:#?}");
}

#[test]
fn a_serial_step_matches_through_invalid_utf8_and_megabytes() {
    let mut noise = vec![0xff, 0xfe, b'\n'];
    noise.extend(std::iter::repeat_n(b'x', 3 << 20));
    noise.extend(b"\nresult: ok 42\n");
    let (env, _) = iso_run_env("iss2", vec![(Duration::from_millis(300), noise)]);
    let (run, _) = run_suite(
        &env,
        &iso_suite("  - serial_matches: 'ok \\d+'\n    timeout_secs: 20\n"),
        false,
    );
    assert_eq!(run.state, RunState::Passed, "{run:#?}");
}

/// The limit for a wait that must end at once, far below the waits' own
/// timeouts. Normally about 0.3 s pass; a busy machine can stall for seconds.
const AT_ONCE: Duration = Duration::from_secs(10);

/// Submits a suite whose last step waits forever, does `act` once that
/// step has started, and returns how long the step took to end after it.
fn time_a_stopped_wait(env: &Env, act: impl FnOnce(&Env, &str)) -> (Duration, RunView) {
    let (tx, rx) = std::sync::mpsc::channel();
    let run = env
        .ctl
        .submit_run(
            CLI,
            &suite_req(
                &iso_suite("  - serial: never printed\n    timeout_secs: 120\n"),
                false,
            ),
            Some(tx),
        )
        .unwrap();
    let mut acted = None;
    let mut act = Some(act);
    while let Ok(e) = rx.recv_timeout(Duration::from_secs(60)) {
        match e {
            RunEvent::StepStarted { .. } => {
                // Let the wait settle into its polling first.
                std::thread::sleep(Duration::from_millis(700));
                (act.take().expect("one step"))(env, &run.id);
                acted = Some(Instant::now());
            }
            RunEvent::StepFinished { .. } => break,
            _ => {}
        }
    }
    let took = acted.expect("the step started").elapsed();
    while rx.recv_timeout(Duration::from_secs(60)).is_ok() {}
    (took, env.ctl.show_run(&run.id).unwrap())
}

#[test]
fn a_serial_wait_ends_when_the_vm_stops() {
    let (env, _) = iso_run_env("iss3", Vec::new());
    let (took, run) = time_a_stopped_wait(&env, |env, _| {
        env.backend.last_machine().lock().unwrap().exited = Some("exit code: 1".into());
    });
    let (_, message) = only_step(&run);
    assert!(
        message.as_deref().unwrap_or("").contains("the VM stopped"),
        "{run:#?}"
    );
    assert!(took < AT_ONCE, "{took:?}: {run:#?}");
}

#[test]
fn a_serial_wait_ends_on_cancel() {
    let (env, _) = iso_run_env("iss4", Vec::new());
    let (took, run) = time_a_stopped_wait(&env, |env, id| {
        env.ctl.cancel_run(CLI, id).unwrap();
    });
    assert_eq!(run.state, RunState::Cancelled, "{run:#?}");
    assert!(took < AT_ONCE, "{took:?}: {run:#?}");
}

#[test]
fn screenshots_and_serial_log_land_with_the_artifacts() {
    let (env, _) = iso_run_env("iss5", Vec::new());
    let (run, _) = run_suite(
        &env,
        &iso_suite(
            "  - screenshot: boot\n  - keys: [esc, f2]\n    when_still: true\n    timeout_secs: 20\n",
        ),
        false,
    );
    assert_eq!(run.state, RunState::Passed, "{run:#?}");
    let dir = std::fs::read_dir(run.dir.join("artifacts"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(
        std::fs::read(dir.join("screenshot-boot.png")).unwrap(),
        b"live screen"
    );
    let serial = std::fs::read_to_string(dir.join("serial.log")).unwrap();
    assert!(serial.contains("done failed=0"), "{serial}");
    let report = std::fs::read_to_string(run.dir.join("report.json")).unwrap();
    let report: serde_json::Value = serde_json::from_str(&report).unwrap();
    let listed = report["targets"][0]["artifacts"].as_array().unwrap();
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert!(listed[0].as_str().unwrap().ends_with("/serial.log"));
    let keys = env.backend.last_machine().lock().unwrap().keys.clone();
    assert!(
        keys.ends_with(&["esc".to_owned(), "f2".to_owned()]),
        "{keys:?}"
    );
}

/// The target's artifacts directory of a run's first target.
fn first_artifacts(run: &RunView) -> PathBuf {
    std::fs::read_dir(run.dir.join("artifacts"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
}

#[test]
fn a_serial_timeout_keeps_the_screen() {
    let (env, _) = iso_run_env("iss8", Vec::new());
    let (run, _) = run_suite(
        &env,
        &iso_suite("  - name: wait for it\n    serial: never printed\n    timeout_secs: 2\n"),
        false,
    );
    assert_eq!(run.state, RunState::Failed, "{run:#?}");
    let (result, _) = only_step(&run);
    assert_eq!(result, StepResult::Fail);
    let shot = first_artifacts(&run).join("screenshot-failure-wait-for-it.png");
    assert_eq!(std::fs::read(&shot).unwrap(), b"live screen");
    // The step's output names the file.
    let target_logs = run
        .dir
        .join("logs")
        .read_dir()
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let stdout: String = target_logs
        .read_dir()
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".stdout"))
        .map(|e| std::fs::read_to_string(e.path()).unwrap_or_default())
        .collect();
    assert!(
        stdout.contains("screenshot-failure-wait-for-it.png"),
        "{stdout}"
    );
}

#[test]
fn an_iso_target_that_is_never_ready_keeps_the_screen() {
    let env = Env::new("iss9");
    // The serial line never shows the ready text.
    env.iso_template(Some("booting\n"));
    env.ctl
        .set_setting(CLI, "min_free_disk", &0u64.into())
        .unwrap();
    let (run, _) = run_suite(
        &env,
        &format!("timeout_secs: 10\n{}", iso_suite("  - serial: hi\n")),
        false,
    );
    assert_ne!(run.state, RunState::Passed, "{run:#?}");
    let error = run.targets[0].error.clone().unwrap_or_default();
    assert!(error.contains("screenshot-not-ready.png"), "{error}");
    assert_eq!(
        std::fs::read(first_artifacts(&run).join("screenshot-not-ready.png")).unwrap(),
        b"live screen"
    );
}

#[test]
fn commands_on_an_iso_target_are_refused_before_the_run() {
    let (env, _) = iso_run_env("iss6", Vec::new());
    let yaml = iso_suite("  - serial: hi\n  - name: build\n    run: [make]\n");
    let check = env
        .ctl
        .validate_suite(
            CLI,
            &ValidateSuite {
                yaml: Some(yaml.clone()),
                ..ValidateSuite::default()
            },
        )
        .unwrap();
    assert!(!check.valid);
    let messages: Vec<_> = check.issues.iter().map(|i| i.message.clone()).collect();
    assert!(
        messages.iter().any(|m| m.contains(
            "target \"os\" is ISO template \"simple-os\" without a login: it runs serial, \
             screenshot, keys, shows and input steps only (step \"build\")"
        )),
        "{messages:?}"
    );
    assert!(
        env.ctl
            .submit_run(CLI, &suite_req(&yaml, false), None)
            .is_err()
    );
}

#[test]
fn the_report_names_the_iso_and_the_firmware() {
    let (env, t) = iso_run_env("iss7", Vec::new());
    let (run, _) = run_suite(&env, &iso_suite("  - serial: done failed=0\n"), false);
    assert_eq!(run.state, RunState::Passed, "{run:#?}");
    let report: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(run.report.unwrap()).unwrap()).unwrap();
    let environment = &report["targets"][0]["environment"];
    assert_eq!(environment["firmware"], "bios", "{report:#}");
    assert_eq!(
        environment["iso_sha256"],
        t.iso_sha256.unwrap().as_str(),
        "{report:#}"
    );
}

/// An ISO with isolinux, whose default entry is a kernel entry.
fn write_login_iso(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let cfg: &[u8] = b"default live\nlabel live\n  kernel /live/vmlinuz\n  append boot=live\n";
    let path = dir.join("debian-live.iso");
    std::fs::write(
        &path,
        crate::iso9660::testiso::build(&[("isolinux/isolinux.cfg", cfg)], false),
    )
    .unwrap();
    path
}

const LOGIN_PASSWORD: &str = "pw-7f3a";

fn login_req(name: &str, iso: &Path) -> CreateTemplate {
    CreateTemplate {
        ready_text: None,
        login_user: Some("user".into()),
        login_password: Some(LOGIN_PASSWORD.into()),
        ..iso_req(name, iso)
    }
}

impl Env {
    fn login_template(&self, prompt_on_cr: bool) -> TemplateView {
        *self.backend.live_login.lock().unwrap() = Some(FakeLogin {
            password: LOGIN_PASSWORD.into(),
            prompt_on_cr,
            deaf_to_uploads: false,
        });
        let iso = write_login_iso(&self.user_dir());
        self.build_iso_template(&login_req("debian-live", &iso))
    }
}

#[test]
fn an_iso_template_with_a_login_logs_in_at_the_probe() {
    let env = Env::new("lgp");
    let t = env.login_template(false);
    assert_eq!(t.state, "ready", "{:?}", t.error);
    assert_eq!(t.login_user.as_deref(), Some("user"));
    // The probe edited the kernel line (isolinux: Tab) and had the second
    // serial line.
    let request = env.backend.requests.lock().unwrap().last().unwrap().clone();
    assert!(request.shell_serial);
    let live = request.config.live_iso.clone().unwrap();
    assert_eq!(live.kernel_edit, Some(avm_domain::KernelEdit::Isolinux));
    assert_eq!(
        env.backend
            .last_machine()
            .lock()
            .unwrap()
            .keys
            .iter()
            // A changing screen first gets the countdown stop key.
            .find(|k| *k != avm_vm::bootmenu::COUNTDOWN_STOP_KEY)
            .map(String::as_str),
        Some("tab")
    );
    let store = Store::open(env.ctl.layout().clone()).unwrap();
    assert_eq!(
        store.template_login(&t.id).unwrap().as_deref(),
        Some(LOGIN_PASSWORD)
    );
    drop(store);
    // The password is in no view, audit entry or log.
    let shown = serde_json::to_string(&env.ctl.show_template("debian-live").unwrap()).unwrap();
    assert!(!shown.contains(LOGIN_PASSWORD), "{shown}");
    let audit = format!("{:?}", env.ctl.audit(100).unwrap());
    assert!(!audit.contains(LOGIN_PASSWORD), "{audit}");
    for entry in walk(&env.ctl.layout().template_dir(&t.id).unwrap()) {
        let text = String::from_utf8_lossy(&std::fs::read(&entry).unwrap()).into_owned();
        assert!(!text.contains(LOGIN_PASSWORD), "{}", entry.display());
    }
}

/// Every file below `dir`.
fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}

#[test]
fn a_wrong_password_is_refused_quickly() {
    let env = Env::new("lgw");
    *env.backend.live_login.lock().unwrap() = Some(FakeLogin {
        password: "something else".into(),
        prompt_on_cr: false,
        deaf_to_uploads: false,
    });
    let iso = write_login_iso(&env.user_dir());
    let started = Instant::now();
    let t = env.build_iso_template(&login_req("debian-live", &iso));
    assert_eq!(t.state, "failed");
    let error = t.error.unwrap();
    assert!(
        error.contains("refused the login for user \"user\""),
        "{error}"
    );
    assert!(!error.contains(LOGIN_PASSWORD), "{error}");
    // Right after the refusal, not at the probe's timeout.
    assert!(
        started.elapsed() < Duration::from_secs(40),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn a_missed_login_prompt_is_asked_for_again() {
    let env = Env::new("lgm");
    let started = Instant::now();
    let t = env.login_template(true);
    assert_eq!(t.state, "ready", "{:?}", t.error);
    assert!(
        started.elapsed() < Duration::from_secs(40),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn login_options_go_with_an_iso() {
    let env = Env::new("lgo");
    let iso = write_login_iso(&env.user_dir());
    let image = env.user_dir().join("cloud.qcow2");
    std::fs::write(&image, b"qcow").unwrap();
    let cases = [
        (
            CreateTemplate {
                login_user: Some("user".into()),
                login_password: Some("pw".into()),
                ..template_req("a", &image)
            },
            "login_user",
        ),
        (
            CreateTemplate {
                login_password: None,
                ..login_req("b", &iso)
            },
            "login_password",
        ),
        (
            CreateTemplate {
                ready_text: Some("done".into()),
                ..login_req("c", &iso)
            },
            "ready_text",
        ),
    ];
    for (req, field) in cases {
        let err = env.ctl.create_template(CLI, &req).unwrap_err().to_string();
        assert!(err.contains(field), "{field}: {err}");
    }
    assert!(env.ctl.list_templates().unwrap().is_empty());
}

#[test]
fn an_iso_without_a_known_boot_loader_is_refused_at_create() {
    let env = Env::new("lgb");
    *env.backend.live_login.lock().unwrap() = Some(FakeLogin {
        password: LOGIN_PASSWORD.into(),
        prompt_on_cr: false,
        deaf_to_uploads: false,
    });
    // A valid ISO 9660 image, with a file but no boot loader.
    std::fs::create_dir_all(env.user_dir()).unwrap();
    let iso = env.user_dir().join("plain.iso");
    std::fs::write(
        &iso,
        crate::iso9660::testiso::build(&[("readme.txt", b"hello")], false),
    )
    .unwrap();
    let err = env
        .ctl
        .create_template(CLI, &login_req("plain", &iso))
        .unwrap_err()
        .to_string();
    assert!(err.contains("neither isolinux nor GRUB"), "{err}");
    assert!(env.ctl.list_templates().unwrap().is_empty());
}

#[test]
fn a_login_vm_is_ready_at_the_login_prompt() {
    let env = Env::new("lgv");
    let t = env.login_template(false);
    assert_eq!(t.state, "ready", "{:?}", t.error);
    env.ctl
        .create_vm_from_template(CLI, &from_template("live", "debian-live", None))
        .unwrap();
    env.ctl.start_vm(CLI, "live").unwrap();
    let request = env.backend.requests.lock().unwrap().last().unwrap().clone();
    assert!(request.shell_serial && request.boot_menu_enter);
    let ready = env.ctl.wait_ready("live", Some(60)).unwrap();
    assert_eq!(ready.ssh_port, None);
    let live = env.ctl.show_vm("live").unwrap().live_iso.unwrap();
    assert_eq!(live.readiness.map(|r| r.ready), Some(true));
    assert_eq!(live.login_user.as_deref(), Some("user"));
    assert!(
        live.readiness_check.contains("login prompt"),
        "{}",
        live.readiness_check
    );
    env.ctl.force_stop_vm(CLI, "live").unwrap();
}

/// A ready login ISO template `debian-live`, for runs.
fn login_run_env(tag: &str) -> Env {
    let env = Env::new(tag);
    let t = env.login_template(false);
    assert_eq!(t.state, "ready", "{:?}", t.error);
    env.ctl
        .set_setting(CLI, "min_free_disk", &0u64.into())
        .unwrap();
    env
}

fn login_suite(steps: &str) -> String {
    format!(
        "schema: 2\nname: live\ntargets: [{{template: debian-live, name: os}}]\nsteps:\n{steps}"
    )
}

#[test]
fn commands_run_over_the_serial_console() {
    if !have_sh() {
        eprintln!("no sh: skipped");
        return;
    }
    let env = login_run_env("lgc");
    let (run, _) = run_suite(
        &env,
        &login_suite(
            "  - name: hi\n    script: echo hi; echo oops >&2; exit 3\n    timeout_secs: 60\n    \
             expect: {exit_code: 3, stdout: {contains: [hi]}, stderr: {contains: [oops]}}\n  \
             - run: [printf, '%s', 'a b']\n    cwd: /tmp\n    env: {X: 'y z'}\n    \
             expect: {stdout: {contains: [a b]}}\n",
        ),
        false,
    );
    assert_eq!(run.state, RunState::Passed, "{run:#?}");
    let console = first_artifacts(&run).join("console.log");
    let text = String::from_utf8_lossy(&std::fs::read(&console).unwrap()).into_owned();
    assert!(text.contains("login:"), "{text}");
    assert!(!text.contains(LOGIN_PASSWORD), "{text}");
}

#[test]
fn a_timed_out_command_leaves_the_shell_usable() {
    if !have_sh() {
        return;
    }
    let env = login_run_env("lgt");
    let (run, _) = run_suite(
        &env,
        &login_suite(
            "  - name: hang\n    script: sleep 20\n    timeout_secs: 2\n    \
             continue_on_failure: true\n  - name: after\n    run: ['true']\n",
        ),
        false,
    );
    let steps = &run.targets[0].steps;
    let hang = steps.iter().find(|s| s.name == "hang").unwrap();
    let after = steps.iter().find(|s| s.name == "after").unwrap();
    assert_eq!(hang.result, StepResult::Fail, "{run:#?}");
    assert_eq!(after.result, StepResult::Pass, "{run:#?}");
}

/// Submits `yaml`, does `act` once its last step has started, and returns
/// how long that step took to end after it.
fn time_after_start(env: &Env, yaml: &str, act: impl FnOnce(&Env)) -> (Duration, RunView) {
    let (tx, rx) = std::sync::mpsc::channel();
    let run = env
        .ctl
        .submit_run(CLI, &suite_req(yaml, false), Some(tx))
        .unwrap();
    let mut act = Some(act);
    let mut acted = None;
    while let Ok(e) = rx.recv_timeout(Duration::from_secs(90)) {
        match e {
            RunEvent::StepStarted { .. } => {
                std::thread::sleep(Duration::from_millis(700));
                (act.take().expect("one step"))(env);
                acted = Some(Instant::now());
            }
            RunEvent::StepFinished { .. } => break,
            _ => {}
        }
    }
    let took = acted.expect("the step started").elapsed();
    while rx.recv_timeout(Duration::from_secs(60)).is_ok() {}
    (took, env.ctl.show_run(&run.id).unwrap())
}

fn reset_the_guest(env: &Env) {
    env.backend
        .last_machine()
        .lock()
        .unwrap()
        .events
        .push_back(MachineEvent::Reset);
}

#[test]
fn a_reboot_during_a_step_fails_the_target() {
    if !have_sh() {
        return;
    }
    let env = login_run_env("lgr");
    let (took, run) = time_after_start(
        &env,
        &login_suite("  - script: sleep 20\n    timeout_secs: 60\n"),
        reset_the_guest,
    );
    assert_ne!(run.state, RunState::Passed);
    assert!(
        format!("{run:?}").contains("the live ISO rebooted (its session is lost)"),
        "{run:#?}"
    );
    assert!(took < AT_ONCE, "{took:?}: {run:#?}");
}

#[test]
fn a_reboot_during_a_serial_wait_fails_the_step() {
    let env = login_run_env("lgs");
    let (took, run) = time_after_start(
        &env,
        &login_suite("  - serial: never printed\n    timeout_secs: 60\n"),
        reset_the_guest,
    );
    assert!(
        format!("{run:?}").contains("the live ISO rebooted (its session is lost)"),
        "{run:#?}"
    );
    assert!(took < AT_ONCE, "{took:?}: {run:#?}");
}

#[test]
fn commands_need_a_login_on_iso_targets() {
    let env = login_run_env("lgn");
    let check = |yaml: String| {
        env.ctl
            .validate_suite(
                CLI,
                &ValidateSuite {
                    yaml: Some(yaml),
                    ..ValidateSuite::default()
                },
            )
            .unwrap()
    };
    let ok = check(login_suite(
        "  - run: ['true']\n  - script: echo\n    shell: bash\n",
    ));
    assert!(ok.valid, "{:?}", ok.issues);
    let messages = |yaml: String| -> Vec<String> {
        check(yaml).issues.into_iter().map(|i| i.message).collect()
    };
    let ps = messages(login_suite("  - script: Get-Date\n    shell: powershell\n"));
    assert!(
        ps.iter()
            .any(|m| m.contains("ISO targets run sh and bash only")),
        "{ps:?}"
    );
}

/// A login suite with a project upload. The fake guest is this host's own
/// shell, so its side is a directory of the test (`E:/…` works in Git's
/// `sh`), which goes with the test's other files.
fn transfer_suite(env: &Env, template: &str, steps: &str, artifacts: &[&str]) -> (PathBuf, String) {
    let project = env.user_dir().join("project");
    std::fs::create_dir_all(project.join("src/-ü ö")).unwrap();
    std::fs::write(project.join("hello.txt"), b"hello\n").unwrap();
    std::fs::write(project.join("src/-ü ö/data.bin"), [7u8; 30_000]).unwrap();
    std::fs::write(project.join("skip.o"), vec![0u8; 2 << 20]).unwrap();
    let guest = env.user_dir().join("guest");
    let guest = guest.to_str().unwrap().replace('\\', "/");
    let artifacts: Vec<String> = artifacts
        .iter()
        .map(|a| format!("{{path: \"{guest}/{a}\"}}"))
        .collect();
    let yaml = format!(
        "{}project: {{path: '{}', dest: \"{guest}/it's/pro j\", exclude: ['*.o']}}\n\
         artifacts: [{}]\n",
        login_suite(steps).replace("debian-live", template),
        project.display(),
        artifacts.join(", ")
    );
    (project, yaml)
}

#[test]
fn a_project_and_its_artifacts_go_over_the_serial_console() {
    if !have_sh() {
        eprintln!("no sh: skipped");
        return;
    }
    let env = login_run_env("lgu");
    let (_, yaml) = transfer_suite(
        &env,
        "debian-live",
        "  - name: build\n    timeout_secs: 60\n    \
         script: cat hello.txt && test ! -e skip.o && mkdir -p '../../out/a b' && \
         cp 'src/-ü ö/data.bin' '../../out/a b/'\n    \
         expect: {stdout: {contains: [hello]}, files: [hello.txt]}\n",
        &["nope", "out"],
    );
    let (run, _) = run_suite(&env, &yaml, false);
    let steps = &run.targets[0].steps;
    assert!(
        steps.len() == 1 && steps[0].result == StepResult::Pass,
        "{run:#?}"
    );
    // The missing artifact is the target's error; the other one is here.
    assert_eq!(run.state, RunState::Error, "{run:#?}");
    let error = run.targets[0].error.clone().unwrap();
    assert!(error.contains("guest/nope: No such file"), "{error}");
    let dir = first_artifacts(&run);
    assert_eq!(
        std::fs::read(dir.join("1-out/a b/data.bin")).unwrap(),
        [7u8; 30_000]
    );
    let details: Vec<String> = env
        .ctl
        .audit(50)
        .unwrap()
        .iter()
        .map(|a| format!("{} {}", a.action, a.detail.clone().unwrap_or_default()))
        .collect();
    let has = |action: &str, text: &str| {
        details
            .iter()
            .any(|d| d.starts_with(action) && d.contains(text))
    };
    assert!(has("guest.upload", "2 file(s)"), "{details:#?}");
    assert!(has("guest.download", "1 file(s)"), "{details:#?}");
    assert!(has("guest.exec", "<sh script>"), "{details:#?}");
    // The artifact's data is not in the console log.
    let console = std::fs::read(dir.join("console.log")).unwrap();
    assert!(!String::from_utf8_lossy(&console).contains("BwcHBwcHBwcHBwcH"));
}

#[test]
fn a_large_project_file_is_refused_before_the_steps() {
    let env = login_run_env("lgf");
    let (project, yaml) = transfer_suite(&env, "debian-live", "  - run: ['true']\n", &[]);
    std::fs::write(project.join("big.bin"), vec![1u8; (1 << 20) + 1]).unwrap();
    let (run, _) = run_suite(&env, &yaml, false);
    assert_eq!(run.state, RunState::Error, "{run:#?}");
    let error = run.targets[0].error.clone().unwrap();
    assert!(
        error.contains("big.bin has 1048577 bytes") && error.contains("project.exclude"),
        "{error}"
    );
    assert_eq!(run.targets[0].steps[0].result, StepResult::Skipped);
}

#[test]
fn a_shell_lost_in_a_transfer_is_not_used_again() {
    if !have_sh() {
        eprintln!("no sh: skipped");
        return;
    }
    let env = login_run_env("lgd");
    env.backend
        .live_login
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .deaf_to_uploads = true;
    let (_, yaml) = transfer_suite(&env, "debian-live", "  - run: ['true']\n", &["a", "b"]);
    let started = Instant::now();
    let (run, _) = run_suite(&env, &yaml, false);
    assert_eq!(run.state, RunState::Error, "{run:#?}");
    let error = run.targets[0].error.clone().unwrap();
    assert!(error.contains("stopped reading"), "{error}");
    // The artifacts do not wait for the dead shell, an hour each.
    assert!(started.elapsed() < Duration::from_secs(60));
    let audit = env.ctl.audit(50).unwrap();
    assert!(audit.iter().all(|a| a.action != "guest.download"));
}

#[test]
fn serial_artifacts_over_the_run_s_limit_are_not_kept() {
    if !have_sh() {
        eprintln!("no sh: skipped");
        return;
    }
    let env = login_run_env("lgz");
    env.ctl
        .set_setting(CLI, "max_artifact_bytes", &(1u64 << 20).into())
        .unwrap();
    let (_, yaml) = transfer_suite(
        &env,
        "debian-live",
        "  - script: for f in a b; do head -c 600000 /dev/zero > ../../$f; done\n    \
         timeout_secs: 60\n",
        &["a", "b"],
    );
    let (run, _) = run_suite(&env, &yaml, false);
    assert_eq!(run.state, RunState::Error, "{run:#?}");
    let error = run.targets[0].error.clone().unwrap();
    assert!(error.contains("max_artifact_bytes"), "{error}");
    let dir = first_artifacts(&run);
    assert!(dir.join("0-a").exists());
    assert!(!dir.join("1-b").exists());
}

#[test]
fn transfers_need_a_login_on_iso_targets() {
    let paths = |env: &Env, yaml: String| -> Vec<String> {
        let req = ValidateSuite {
            yaml: Some(yaml),
            ..ValidateSuite::default()
        };
        let check = env.ctl.validate_suite(CLI, &req).unwrap();
        check.issues.into_iter().map(|i| i.path).collect()
    };
    let env = login_run_env("lgl");
    let (_, yaml) = transfer_suite(&env, "debian-live", "  - run: ['true']\n", &["out"]);
    assert!(paths(&env, yaml).is_empty());
    let (env, _) = iso_run_env("isl", Vec::new());
    let (_, yaml) = transfer_suite(&env, "simple-os", "  - serial: hi\n", &["out"]);
    assert_eq!(paths(&env, yaml), ["project", "artifacts"]);
}

#[test]
fn a_starter_suite_runs_on_its_iso_template() {
    let env = login_run_env("lgi");
    let starter = |t: &str| {
        env.ctl.starter_suite(&crate::StarterSuite {
            template: t.to_owned(),
        })
    };
    let s = starter("debian-live").unwrap();
    assert_eq!(s.template, "debian-live");
    if have_sh() {
        let (run, _) = run_suite(&env, &s.yaml, false);
        let steps: Vec<&str> = run.targets[0]
            .steps
            .iter()
            .map(|s| s.name.as_str())
            .collect();
        assert_eq!(steps[1], "no failed services", "{run:#?}");
        assert!(
            first_artifacts(&run)
                .join("screenshot-desktop.png")
                .exists()
        );
    }
    // Other templates, and unknown ones, are refused with the reason.
    let err = starter("nope").unwrap_err();
    assert!(matches!(err, ControllerError::NotFound(_)), "{err}");
    *env.backend.live_login.lock().unwrap() = None;
    *env.backend.live_exits.lock().unwrap() = true;
    let (iso, _) = write_live_iso(&env.user_dir(), "bad.iso");
    env.build_iso_template(&iso_req("bad", &iso));
    let err = starter("bad").unwrap_err().to_string();
    assert!(err.contains("\"bad\" is failed"), "{err}");
    env.record_template("cloud", GuestOs::Linux, true);
    let err = starter("cloud").unwrap_err().to_string();
    assert!(err.contains("not an ISO template"), "{err}");
}

#[test]
fn iso_vms_refuse_commands_outside_runs() {
    let env = login_run_env("lgx");
    env.ctl
        .create_vm_from_template(CLI, &from_template("live", "debian-live", None))
        .unwrap();
    env.ctl.start_vm(CLI, "live").unwrap();
    let want = "commands in ISO VMs run only in test runs";
    let exec = GuestExec {
        vm: "live".into(),
        ..exec_req("true", &[])
    };
    let err = env
        .ctl
        .exec_guest(CLI, &exec, &mut |_| true)
        .unwrap_err()
        .to_string();
    assert!(err.contains(want), "{err}");
    let src = env.user_dir().join("up");
    std::fs::create_dir_all(&src).unwrap();
    let up = crate::GuestUpload {
        vm: "live".into(),
        source: src,
        dest: "x".into(),
        exclude: Vec::new(),
        timeout_secs: None,
    };
    let err = env
        .ctl
        .upload_to_guest(CLI, &up, &mut |_| true)
        .unwrap_err()
        .to_string();
    assert!(err.contains(want), "{err}");
    let req = RunSuite {
        vm: Some("live".into()),
        ..suite_req(&login_suite("  - run: ['true']\n"), false)
    };
    let err = env.ctl.submit_run(CLI, &req, None).unwrap_err().to_string();
    assert!(err.contains(want), "{err}");
    env.ctl.force_stop_vm(CLI, "live").unwrap();
}

// ---- `boot: disk` ----------------------------------------------------------

/// An ISO target whose disk prints `INSTALLED up` once it is started, and
/// whose live system turns itself off if `obeys`.
fn boot_disk_env(tag: &str, obeys: bool) -> Env {
    let (env, _) = iso_run_env(tag, Vec::new());
    *env.backend.disk_serial.lock().unwrap() = Some("INSTALLED up\n".into());
    *env.backend.obeys_powerdown.lock().unwrap() = obeys;
    *env.backend.powers_off.lock().unwrap() = obeys;
    env
}

fn boot_suite(after: &str) -> String {
    format!(
        "schema: 3\nname: i\ntargets: [{{template: simple-os, name: os}}]\nsteps:\n  \
         - {{name: restart, boot: disk}}\n{after}"
    )
}

fn step_output(run: &RunView, needle: &str) -> bool {
    let logs = run.dir.join("logs");
    logs.read_dir()
        .unwrap()
        .flatten()
        .flat_map(|t| t.path().read_dir().unwrap().flatten())
        .any(|f| {
            std::fs::read_to_string(f.path())
                .unwrap_or_default()
                .contains(needle)
        })
}

/// Whether any VM was started from its disk.
fn started_from_disk(env: &Env) -> bool {
    env.backend
        .requests
        .lock()
        .unwrap()
        .iter()
        .any(|r| r.config.live_iso.is_none())
}

#[test]
fn an_iso_target_restarts_from_its_disk() {
    let env = boot_disk_env("bdk1", true);
    let (run, _) = run_suite(
        &env,
        &boot_suite("  - {serial: INSTALLED up, timeout_secs: 20}\n  - {screenshot: end}\n"),
        false,
    );
    assert_eq!(run.state, RunState::Passed, "{run:#?}");
    assert!(step_output(&run, "the live system turned itself off"));
    let requests = env.backend.requests.lock().unwrap();
    let [.., live, disk] = requests.as_slice() else {
        panic!("two starts")
    };
    assert_eq!(live.vm_id, disk.vm_id);
    assert_eq!(disk.config.boot, avm_domain::BootDevice::Disk);
    assert!(disk.config.cdroms.is_empty() && disk.config.live_iso.is_none());
    assert_eq!(disk.config.system_disk, live.config.system_disk);
    assert!(!disk.boot_menu_enter && !disk.shell_serial && !disk.append_serial);
    let artifacts = first_artifacts(&run);
    let read = |f: &str| std::fs::read_to_string(artifacts.join(f)).unwrap();
    assert!(read("serial-live.log").contains("done failed=0"));
    assert_eq!(read("serial.log"), "INSTALLED up\n");
    assert_eq!(read("screenshot-end.png"), "installed screen");
    let report = std::fs::read_to_string(run.dir.join("report.json")).unwrap();
    assert!(report.contains("iso_sha256"), "{report}");
}

#[test]
fn text_of_the_live_system_does_not_count_after_the_restart() {
    let env = boot_disk_env("bdk2", true);
    let (run, _) = run_suite(
        &env,
        &boot_suite("  - {serial: done failed=0, timeout_secs: 2}\n"),
        false,
    );
    assert_eq!(run.state, RunState::Failed, "{run:#?}");
}

#[test]
fn a_live_system_that_stays_on_is_cut_off() {
    let env = boot_disk_env("bdk3", false);
    let (run, _) = run_suite(
        &env,
        &boot_suite("  - {serial: INSTALLED, timeout_secs: 20}\n"),
        false,
    );
    assert_eq!(run.state, RunState::Passed, "{run:#?}");
    assert!(step_output(&run, "its power was cut"));
}

#[test]
fn a_live_system_that_reboots_instead_is_cut_off() {
    let env = boot_disk_env("bdk4", false);
    let (_, run) = time_after_start(&env, &boot_suite(""), reset_the_guest);
    assert_eq!(run.state, RunState::Passed, "{run:#?}");
    assert!(step_output(&run, "rebooted instead of turning itself off"));
    assert!(started_from_disk(&env));
}

#[test]
fn a_cancel_during_the_power_off_starts_nothing() {
    let env = boot_disk_env("bdk5", false);
    let (took, run) = time_after_start(&env, &boot_suite(""), |env| {
        let id = env.ctl.list_runs(None).unwrap()[0].id.clone();
        env.ctl.cancel_run(CLI, &id).unwrap();
    });
    assert_eq!(run.state, RunState::Cancelled, "{run:#?}");
    assert!(took < AT_ONCE, "{took:?}");
    assert!(!started_from_disk(&env));
}

#[test]
fn a_failed_start_from_the_disk_is_an_error() {
    let env = boot_disk_env("bdk6", false);
    let (_, run) = time_after_start(&env, &boot_suite(""), |env| {
        *env.backend.fail.lock().unwrap() = Some("no such luck".into());
    });
    assert_eq!(run.state, RunState::Error, "{run:#?}");
    assert!(format!("{run:?}").contains("no such luck"), "{run:#?}");
    // Nothing passes for the output of the system that never ran.
    let artifacts = first_artifacts(&run);
    assert!(artifacts.join("serial-live.log").is_file());
    assert!(!artifacts.join("serial.log").exists());
}

#[test]
fn the_installed_system_may_reboot() {
    let env = boot_disk_env("bdk7", true);
    let (tx, rx) = std::sync::mpsc::channel();
    let yaml = boot_suite("  - {serial: second boot, timeout_secs: 30}\n");
    let run = env
        .ctl
        .submit_run(CLI, &suite_req(&yaml, false), Some(tx))
        .unwrap();
    let mut started = 0;
    while let Ok(e) = rx.recv_timeout(Duration::from_secs(60)) {
        if matches!(e, RunEvent::StepStarted { .. }) {
            started += 1;
            if started == 2 {
                reset_the_guest(&env);
                std::thread::sleep(Duration::from_millis(1500));
                let dir = env
                    .backend
                    .requests
                    .lock()
                    .unwrap()
                    .last()
                    .unwrap()
                    .vm_dir
                    .clone();
                std::fs::write(dir.join("serial.log"), "second boot\n").unwrap();
            }
        }
    }
    let run = env.ctl.show_run(&run.id).unwrap();
    assert_eq!(run.state, RunState::Passed, "{run:#?}");
}

#[test]
fn a_restart_syncs_and_keeps_the_console_log() {
    if !have_sh() {
        return;
    }
    let env = login_run_env("bdk8");
    *env.backend.disk_serial.lock().unwrap() = Some("INSTALLED up\n".into());
    let yaml = "schema: 3\nname: i\ntargets: [{template: debian-live, name: os}]\nsteps:\n  \
                - script: echo installing\n  - boot: disk\n  \
                - {serial: INSTALLED up, timeout_secs: 20}\n";
    let (run, _) = run_suite(&env, yaml, false);
    assert_eq!(run.state, RunState::Passed, "{run:#?}");
    let artifacts = first_artifacts(&run);
    let console = std::fs::read(artifacts.join("console-live.log")).unwrap();
    assert!(String::from_utf8_lossy(&console).contains("login:"));
    assert!(!artifacts.join("console.log").exists());
    let audit = format!("{:?}", env.ctl.audit(50).unwrap());
    assert!(audit.contains("program \\\"sync\\\""), "{audit}");
}

#[test]
fn only_iso_targets_restart_from_their_disk() {
    let env = run_env("bdk9", 0);
    let check = env
        .ctl
        .validate_suite(
            CLI,
            &ValidateSuite {
                yaml: Some(
                    "schema: 3\nname: b\ntargets: [{template: debian}]\nsteps: [{boot: disk}]\n"
                        .into(),
                ),
                ..ValidateSuite::default()
            },
        )
        .unwrap();
    assert!(!check.valid);
    assert_eq!(check.issues[0].path, "steps[0].boot");
    assert!(check.issues[0].message.contains("ISO template"));
}

// ---- Snapshots and clones (ADR-0035) ----------------------------------------

fn snap(vm: &str, name: &str) -> CreateSnapshot {
    CreateSnapshot {
        vm: vm.into(),
        name: name.into(),
    }
}

fn back(vm: &str, snapshot: &str, snapshot_first: bool) -> RestoreSnapshot {
    RestoreSnapshot {
        vm: vm.into(),
        snapshot: snapshot.into(),
        snapshot_first,
    }
}

fn snap_ref(vm: &str, snapshot: &str) -> SnapshotRef {
    SnapshotRef {
        vm: vm.into(),
        snapshot: snapshot.into(),
    }
}

fn clone_req(vm: &str, name: &str) -> CloneVm {
    CloneVm {
        vm: vm.into(),
        name: name.into(),
    }
}

impl Env {
    /// The disk file of a VM.
    fn disk_of(&self, vm: &str) -> PathBuf {
        self.ctl.show_vm(vm).unwrap().disks[0].path.clone()
    }

    fn dir_of(&self, vm: &str) -> PathBuf {
        let id = self.ctl.show_vm(vm).unwrap().id;
        self.ctl.layout().vm_dir(&id).unwrap()
    }

    /// Writes the firmware's variables and the TPM's state of a VM.
    fn write_state(&self, vm: &str, what: &str) {
        let dir = self.dir_of(vm);
        std::fs::create_dir_all(dir.join("tpm")).unwrap();
        std::fs::write(dir.join("uefi-vars.qcow2"), what).unwrap();
        std::fs::write(dir.join("tpm").join("state"), what).unwrap();
    }

    fn read_state(&self, vm: &str) -> (Option<String>, Option<String>) {
        let dir = self.dir_of(vm);
        (
            std::fs::read_to_string(dir.join("uefi-vars.qcow2")).ok(),
            std::fs::read_to_string(dir.join("tpm").join("state")).ok(),
        )
    }

    fn snapshot_names(&self, vm: &str) -> Vec<(String, &'static str)> {
        self.ctl
            .list_snapshots(vm)
            .unwrap()
            .into_iter()
            .map(|s| (s.name, s.state))
            .collect()
    }

    /// Ends the controller and opens the data directory again, as a new
    /// `avmd` does after the old one was killed.
    fn reopen(&self) -> Controller {
        let root = self.ctl.layout().root().to_path_buf();
        Controller::open(
            DataLayout::new(root).unwrap(),
            Box::new(Arc::clone(&self.images)),
            Arc::clone(&self.backend) as Arc<dyn avm_vm::Backend>,
            Box::new(Arc::clone(&self.runtimes)),
            self._dir.0.join("run"),
        )
        .unwrap()
        .0
    }

    fn no_disk_floor(&self) {
        self.ctl
            .set_setting(CLI, "min_free_disk", &0u64.into())
            .unwrap();
    }
}

#[test]
fn a_snapshot_saves_disk_firmware_and_tpm_and_goes_back() {
    let env = Env::new("sn1");
    env.ctl.create_vm(CLI, &create("t", Some(GIB))).unwrap();
    env.write_state("t", "old");
    std::fs::write(env.disk_of("t"), "old disk").unwrap();
    let vm = env.ctl.create_snapshot(CLI, &snap("t", "one")).unwrap();
    assert_eq!(vm.snapshots.len(), 1);
    assert_eq!(
        (vm.snapshots[0].name.as_str(), vm.snapshots[0].state),
        ("one", "ready")
    );
    let id = vm.snapshots[0].id.clone();
    assert!(env.dir_of("t").join("snapshots").join(&id).is_dir());

    env.write_state("t", "new");
    std::fs::write(env.dir_of("t").join("uefi-vars.raw"), "other format").unwrap();
    std::fs::write(env.disk_of("t"), "new disk").unwrap();
    // By id as well as by name.
    let vm = env
        .ctl
        .restore_snapshot(CLI, &back("t", &id, false))
        .unwrap();
    assert_eq!(vm.restoring, None);
    assert_eq!(
        env.read_state("t"),
        (Some("old".into()), Some("old".into()))
    );
    assert!(!env.dir_of("t").join("uefi-vars.raw").exists());
    assert_eq!(
        std::fs::read_to_string(env.disk_of("t")).unwrap(),
        "old disk"
    );

    // The snapshot is still there; deleting it leaves the state alone.
    let vm = env.ctl.delete_snapshot(CLI, &snap_ref("t", "one")).unwrap();
    assert!(vm.snapshots.is_empty());
    assert!(!env.dir_of("t").join("snapshots").join(&id).exists());
    assert!(env.images.tags.lock().unwrap().is_empty());
    assert_eq!(env.read_state("t").0.unwrap(), "old");
    let actions: Vec<_> = env.audit().into_iter().skip(1).collect();
    assert_eq!(
        actions,
        [
            ("snapshot.create".to_owned(), true),
            ("snapshot.restore".to_owned(), true),
            ("snapshot.delete".to_owned(), true)
        ]
    );
}

#[test]
fn going_back_before_the_first_start_removes_the_variables() {
    let env = Env::new("sn2");
    env.ctl.create_vm(CLI, &create("t", Some(GIB))).unwrap();
    env.ctl.create_snapshot(CLI, &snap("t", "fresh")).unwrap();
    env.write_state("t", "started");
    env.ctl
        .restore_snapshot(CLI, &back("t", "fresh", false))
        .unwrap();
    assert_eq!(env.read_state("t"), (None, None));
}

#[test]
fn going_back_restores_the_old_disk_size() {
    let env = Env::new("sn3");
    let vm = env.ctl.create_vm(CLI, &create("t", Some(GIB))).unwrap();
    env.ctl.create_snapshot(CLI, &snap("t", "small")).unwrap();
    env.ctl.resize_disk(CLI, &vm.disks[0].id, 3 * GIB).unwrap();
    let vm = env
        .ctl
        .restore_snapshot(CLI, &back("t", "small", false))
        .unwrap();
    assert_eq!(vm.disks[0].size_bytes, GIB);
    // And it can grow again.
    env.ctl.resize_disk(CLI, &vm.disks[0].id, 2 * GIB).unwrap();
}

#[test]
fn snapshots_need_a_stopped_vm_with_a_disk_and_a_name() {
    let env = Env::new("sn4");
    env.ctl.create_vm(CLI, &create("bare", None)).unwrap();
    env.ctl.create_vm(CLI, &create("t", Some(GIB))).unwrap();
    let e = env
        .ctl
        .create_snapshot(CLI, &snap("bare", "a"))
        .unwrap_err();
    assert!(e.to_string().contains("no system disk"), "{e}");
    for bad in ["", "a b", "../x", "-x"] {
        let e = env.ctl.create_snapshot(CLI, &snap("t", bad)).unwrap_err();
        assert!(
            matches!(&e, ControllerError::Invalid { .. }),
            "{bad:?}: {e}"
        );
    }
    env.ctl.create_snapshot(CLI, &snap("t", "a")).unwrap();
    let e = env.ctl.create_snapshot(CLI, &snap("t", "a")).unwrap_err();
    assert!(e.to_string().contains("already has a snapshot"), "{e}");
    env.set_state("t", VmState::Running);
    for e in [
        env.ctl.create_snapshot(CLI, &snap("t", "b")).unwrap_err(),
        env.ctl
            .restore_snapshot(CLI, &back("t", "a", false))
            .unwrap_err(),
        env.ctl
            .delete_snapshot(CLI, &snap_ref("t", "a"))
            .unwrap_err(),
        env.ctl
            .clone_vm(CLI, &clone_req("t", "c"), &mut |_| true)
            .unwrap_err(),
    ] {
        assert!(e.to_string().contains("is running; stop it"), "{e}");
    }
    // After a crash it is as good as after a stop.
    env.set_state("t", VmState::Crashed);
    env.ctl.create_snapshot(CLI, &snap("t", "b")).unwrap();
    let e = env
        .ctl
        .restore_snapshot(CLI, &back("t", "none", false))
        .unwrap_err();
    assert!(matches!(e, ControllerError::NotFound(_)), "{e}");
}

#[test]
fn a_vm_with_snapshots_keeps_its_disk_and_firmware() {
    let env = Env::new("sn5");
    let vm = env.ctl.create_vm(CLI, &create("t", Some(GIB))).unwrap();
    env.ctl.create_snapshot(CLI, &snap("t", "a")).unwrap();
    let firmware = VmChanges {
        firmware: Some(Firmware::Bios),
        ..Default::default()
    };
    let disk = vm.disks[0].id.clone();
    for e in [
        env.ctl.detach_disk(CLI, &disk).unwrap_err(),
        env.ctl.edit_vm(CLI, "t", &firmware).unwrap_err(),
        env.ctl.delete_vm(CLI, "t", true).unwrap_err(),
    ] {
        assert!(e.to_string().contains("has 1 snapshot; delete it"), "{e}");
    }
    // Everything else may change.
    let cpus = VmChanges {
        vcpus: Some(1),
        ..Default::default()
    };
    env.ctl.edit_vm(CLI, "t", &cpus).unwrap();
    env.ctl.delete_snapshot(CLI, &snap_ref("t", "a")).unwrap();
    env.ctl.edit_vm(CLI, "t", &firmware).unwrap();
    env.ctl.detach_disk(CLI, &disk).unwrap();
}

#[test]
fn deleting_a_vm_deletes_its_snapshots() {
    let env = Env::new("sn6");
    env.ctl.create_vm(CLI, &create("t", Some(GIB))).unwrap();
    env.ctl.create_snapshot(CLI, &snap("t", "a")).unwrap();
    let dir = env.dir_of("t");
    let gone = env.ctl.delete_vm(CLI, "t", false).unwrap();
    assert!(gone.leftover_files.is_empty());
    assert!(!dir.exists());
}

#[test]
fn an_interrupted_return_blocks_everything_but_going_back_and_deleting() {
    let env = Env::new("sn7");
    let vm = env.ctl.create_vm(CLI, &create("t", Some(GIB))).unwrap();
    env.ctl.create_snapshot(CLI, &snap("t", "a")).unwrap();
    env.ctl.create_snapshot(CLI, &snap("t", "b")).unwrap();
    *env.images.fail_call.lock().unwrap() = Some("snap-apply");
    let e = env
        .ctl
        .restore_snapshot(CLI, &back("t", "a", false))
        .unwrap_err();
    assert!(e.to_string().contains("go back to it again"), "{e}");
    let shown = env.ctl.show_vm("t").unwrap();
    assert_eq!(shown.restoring.as_deref(), Some("a"));
    assert!(shown.not_ready.iter().any(|i| i.field == "snapshot"));
    let cpus = VmChanges {
        vcpus: Some(1),
        ..Default::default()
    };
    for e in [
        env.ctl.start_vm(CLI, "t").unwrap_err(),
        env.ctl.edit_vm(CLI, "t", &cpus).unwrap_err(),
        env.ctl
            .resize_disk(CLI, &vm.disks[0].id, 2 * GIB)
            .unwrap_err(),
        env.ctl.create_snapshot(CLI, &snap("t", "c")).unwrap_err(),
        env.ctl
            .delete_snapshot(CLI, &snap_ref("t", "a"))
            .unwrap_err(),
        env.ctl
            .clone_vm(CLI, &clone_req("t", "c"), &mut |_| true)
            .unwrap_err(),
    ] {
        assert!(e.to_string().contains("was interrupted"), "{e}");
    }
    // The mixed state is not worth saving.
    let e = env
        .ctl
        .restore_snapshot(CLI, &back("t", "a", true))
        .unwrap_err();
    assert!(e.to_string().contains("incomplete"), "{e}");
    // It outlives the controller, and any snapshot helps.
    let next = env.reopen();
    assert!(next.start_vm(CLI, "t").is_err());
    let vm = next.restore_snapshot(CLI, &back("t", "b", false)).unwrap();
    assert_eq!((vm.restoring, vm.not_ready.len()), (None, 0));

    *env.images.fail_call.lock().unwrap() = Some("snap-apply");
    assert!(next.restore_snapshot(CLI, &back("t", "a", false)).is_err());
    next.delete_vm(CLI, "t", false).unwrap();
}

/// Going back stops between the firmware and the TPM: the VM is a mixture,
/// says so, and is whole after the next try.
#[test]
fn a_return_that_stops_halfway_is_finished_by_the_next() {
    let env = Env::new("sng");
    env.ctl.create_vm(CLI, &create("t", Some(GIB))).unwrap();
    env.write_state("t", "old");
    env.ctl.create_snapshot(CLI, &snap("t", "a")).unwrap();
    env.write_state("t", "new");
    let id = env.ctl.list_snapshots("t").unwrap()[0].id.clone();
    let blocked = env.dir_of("t").join("snapshots").join(id).join("tpm/zzz");
    // A file that cannot be read.
    #[cfg(unix)]
    std::os::unix::fs::symlink("/does/not/exist", &blocked).unwrap();
    #[cfg(windows)]
    let held = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .share_mode(0)
            .open(&blocked)
            .unwrap()
    };
    let e = env
        .ctl
        .restore_snapshot(CLI, &back("t", "a", true))
        .unwrap_err()
        .to_string();
    assert!(e.contains("restoring the firmware's state"), "{e}");
    assert!(e.contains("saved as \"before-going-back\""), "{e}");
    assert_eq!(
        env.ctl.show_vm("t").unwrap().restoring.as_deref(),
        Some("a")
    );
    assert!(env.ctl.start_vm(CLI, "t").is_err());

    #[cfg(windows)]
    drop(held);
    std::fs::remove_file(&blocked).unwrap();
    // To the saved state, then to the older one: both are whole.
    let old = || Some("old".to_owned());
    let new = || Some("new".to_owned());
    env.ctl
        .restore_snapshot(CLI, &back("t", "before-going-back", false))
        .unwrap();
    assert_eq!(env.read_state("t"), (new(), new()));
    let vm = env
        .ctl
        .restore_snapshot(CLI, &back("t", "a", false))
        .unwrap();
    assert_eq!(vm.restoring, None);
    assert_eq!(env.read_state("t"), (old(), old()));
}

#[test]
fn unfinished_snapshots_are_cleaned_up_at_the_next_start() {
    let env = Env::new("sn8");
    let vm = env.ctl.create_vm(CLI, &create("t", Some(GIB))).unwrap();
    // Killed after the qcow2 snapshot, and before it.
    for name in ["late", "early"] {
        let s = env
            .ctl
            .store()
            .insert_snapshot(&vm.id, &vm.disks[0].id, name, GIB)
            .unwrap();
        if name == "late" {
            (&env.images as &dyn DiskImages)
                .snapshot_create(&vm.disks[0].path, &s.id)
                .unwrap();
        }
    }
    let e = env
        .ctl
        .restore_snapshot(CLI, &back("t", "nothing", false))
        .unwrap_err();
    assert!(matches!(e, ControllerError::NotFound(_)));
    // Any snapshot operation has removed them already.
    assert!(env.ctl.list_snapshots("t").unwrap().is_empty());
    assert!(env.images.tags.lock().unwrap().is_empty());

    let s = env
        .ctl
        .store()
        .insert_snapshot(&vm.id, &vm.disks[0].id, "stuck", GIB)
        .unwrap();
    let next = env.reopen();
    assert_eq!(next.list_snapshots("t").unwrap()[0].state, "creating");
    // One that cannot be removed stays, with Delete as the way out.
    *env.images.fail_call.lock().unwrap() = Some("tags");
    next.tidy_vm("t");
    assert_eq!(next.list_snapshots("t").unwrap()[0].id, s.id);
    next.delete_snapshot(CLI, &snap_ref("t", "stuck")).unwrap();
    assert!(next.list_snapshots("t").unwrap().is_empty());

    // The start tries again: the killed `qemu-img` may still hold the disk.
    env.ctl
        .store()
        .insert_snapshot(&vm.id, &vm.disks[0].id, "held", GIB)
        .unwrap();
    *env.images.fail_call.lock().unwrap() = Some("tags");
    next.tidy_unfinished();
    assert!(next.list_snapshots("t").unwrap().is_empty());

    env.ctl
        .store()
        .insert_snapshot(&vm.id, &vm.disks[0].id, "again", GIB)
        .unwrap();
    // An operation it would block removes it, too.
    next.detach_disk(CLI, &vm.disks[0].id).unwrap();
}

/// Nothing may end `avmd` in the middle of it, and no list shows it yet.
#[test]
fn an_import_counts_as_work() {
    let env = Env::new("imw");
    env.no_disk_floor();
    let image = write_image(
        &env.user_dir(),
        "debian.qcow2",
        r#"{"format": "qcow2", "virtual-size": 3221225472}"#,
    );
    let ctl = Arc::clone(&env.ctl);
    let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let seen = Arc::clone(&ran);
    *env.images.during.lock().unwrap() = Some(Box::new(move || {
        assert_eq!(ctl.active_operations(), 1);
        assert!(ctl.list_vms(true).unwrap().is_empty());
        seen.store(true, std::sync::atomic::Ordering::SeqCst);
    }));
    env.ctl
        .import_vm(CLI, &import("big", &image, None))
        .unwrap();
    assert!(ran.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(env.ctl.active_operations(), 0);
}

#[test]
fn a_busy_vm_refuses_other_operations() {
    let env = Env::new("sn9");
    let vm = env.ctl.create_vm(CLI, &create("t", Some(GIB))).unwrap();
    env.no_disk_floor();
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let (ctl, out) = (Arc::clone(&env.ctl), Arc::clone(&seen));
    let disk = vm.disks[0].id.clone();
    *env.images.during.lock().unwrap() = Some(Box::new(move || {
        assert_eq!(ctl.active_operations(), 1);
        let mut out = out.lock().unwrap();
        out.push(ctl.start_vm(CLI, "t").unwrap_err().to_string());
        out.push(ctl.delete_vm(CLI, "t", false).unwrap_err().to_string());
        out.push(ctl.detach_disk(CLI, &disk).unwrap_err().to_string());
        out.push(
            ctl.create_snapshot(CLI, &snap("t", "b"))
                .unwrap_err()
                .to_string(),
        );
        out.push(
            ctl.clone_vm(CLI, &clone_req("t", "c"), &mut |_| true)
                .unwrap_err()
                .to_string(),
        );
        // Looking is fine.
        assert_eq!(ctl.show_vm("t").unwrap().snapshots[0].state, "creating");
    }));
    env.ctl.create_snapshot(CLI, &snap("t", "a")).unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 5);
    for e in seen.iter() {
        assert!(e.contains("busy: a snapshot is being taken"), "{e}");
    }
    assert_eq!(env.ctl.active_operations(), 0);
}

#[test]
fn the_current_state_is_saved_first_when_asked() {
    let env = Env::new("sna");
    env.ctl.create_vm(CLI, &create("t", Some(GIB))).unwrap();
    env.write_state("t", "old");
    env.ctl.create_snapshot(CLI, &snap("t", "a")).unwrap();
    env.write_state("t", "new");
    env.ctl
        .restore_snapshot(CLI, &back("t", "a", true))
        .unwrap();
    let names = env.snapshot_names("t");
    assert_eq!(names.len(), 2);
    let saved = &names[0].0;
    assert_eq!(saved, "before-going-back");
    assert_eq!(env.read_state("t").0.unwrap(), "old");
    env.ctl
        .restore_snapshot(CLI, &back("t", saved, false))
        .unwrap();
    assert_eq!(env.read_state("t").0.unwrap(), "new");
    // The next ones get a number.
    for _ in 0..2 {
        env.ctl
            .restore_snapshot(CLI, &back("t", "a", true))
            .unwrap();
    }
    let names: Vec<_> = env
        .snapshot_names("t")
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    assert_eq!(
        names,
        [
            "before-going-back-3",
            "before-going-back-2",
            "before-going-back",
            "a"
        ]
    );
}

#[test]
fn a_failed_snapshot_changes_nothing_and_stops_going_back() {
    let env = Env::new("snb");
    env.ctl.create_vm(CLI, &create("t", Some(GIB))).unwrap();
    env.write_state("t", "old");
    env.ctl.create_snapshot(CLI, &snap("t", "a")).unwrap();
    env.write_state("t", "new");
    *env.images.fail_call.lock().unwrap() = Some("snap-create");
    let e = env
        .ctl
        .restore_snapshot(CLI, &back("t", "a", true))
        .unwrap_err();
    assert!(e.to_string().contains("nothing was changed"), "{e}");
    assert_eq!(env.read_state("t").0.unwrap(), "new");
    assert_eq!(env.snapshot_names("t"), [("a".to_owned(), "ready")]);
    assert_eq!(env.ctl.show_vm("t").unwrap().restoring, None);
    // Files that went missing are noticed before anything changes.
    env.images.tags.lock().unwrap().clear();
    let e = env
        .ctl
        .restore_snapshot(CLI, &back("t", "a", false))
        .unwrap_err();
    assert!(e.to_string().contains("missing"), "{e}");
    assert_eq!(env.ctl.show_vm("t").unwrap().restoring, None);
    env.ctl.delete_snapshot(CLI, &snap_ref("t", "a")).unwrap();
}

#[test]
fn a_clone_of_a_template_vm_is_an_overlay_with_its_own_files() {
    let env = Env::new("cl1");
    let t = env.build_template("deb", true);
    env.no_disk_floor();
    let source = env
        .ctl
        .create_vm_from_template(CLI, &from_template("src", "deb", Some(5 * GIB)))
        .unwrap();
    env.write_state("src", "vars");
    env.ctl.create_snapshot(CLI, &snap("src", "a")).unwrap();
    std::fs::write(env.dir_of("src").join("serial.log"), "log").unwrap();
    std::fs::write(env.disk_of("src"), "changed").unwrap();
    env.images.calls.lock().unwrap().clear();
    let mut percent = Vec::new();
    let c = env
        .ctl
        .clone_vm(CLI, &clone_req("src", "copy"), &mut |p| {
            percent.push(p);
            true
        })
        .unwrap();
    assert_eq!(percent, [0.0, 50.0, 100.0, 100.0]);
    assert_eq!(
        *env.images.calls.lock().unwrap(),
        [format!("copy on {}", t.disk_path.display())]
    );
    assert_ne!(c.id, source.id);
    assert_eq!(c.config.name, "copy");
    assert_eq!(c.disks[0].size_bytes, 5 * GIB);
    assert_ne!(c.disks[0].path, source.disks[0].path);
    assert_eq!(
        std::fs::read_to_string(&c.disks[0].path).unwrap(),
        "changed"
    );
    assert_eq!(c.config.system_disk.as_ref().unwrap().path, c.disks[0].path);
    let dir = env.dir_of("copy");
    let seed = c.config.guest.as_ref().unwrap().seed_dir.clone().unwrap();
    assert_eq!(seed, dir.join("seed"));
    assert_eq!(
        std::fs::read(seed.join("meta-data")).unwrap(),
        std::fs::read(env.dir_of("src").join("seed").join("meta-data")).unwrap()
    );
    let access = env.ctl.store().guest_access(&c.id).unwrap().unwrap();
    assert_eq!(access.key_path, dir.join("guest_key"));
    assert!(access.key_path.is_file());
    assert_eq!(
        env.read_state("copy"),
        (Some("vars".into()), Some("vars".into()))
    );
    // Not its snapshots, nor its logs.
    assert!(c.snapshots.is_empty());
    assert!(!dir.join("snapshots").exists() && !dir.join("serial.log").exists());
    assert_eq!(c.guest.unwrap().template.as_deref(), Some("deb"));
    // The template stays while the clone needs it.
    env.ctl.delete_vm(CLI, "src", false).unwrap();
    assert!(env.ctl.delete_template(CLI, "deb").is_err());
    env.ctl.delete_vm(CLI, "copy", false).unwrap();
}

#[test]
fn a_clone_of_a_vm_without_template_stands_alone() {
    let env = Env::new("cl2");
    env.no_disk_floor();
    env.ctl.create_vm(CLI, &create("t", Some(GIB))).unwrap();
    env.ctl.create_vm(CLI, &create("bare", None)).unwrap();
    env.images.calls.lock().unwrap().clear();
    let c = env
        .ctl
        .clone_vm(CLI, &clone_req("t", "c"), &mut |_| true)
        .unwrap();
    assert_eq!(*env.images.calls.lock().unwrap(), ["copy on nothing"]);
    assert_eq!(c.not_ready, []);
    for (vm, name, why) in [
        ("t", "c", "already exists"),
        ("t", "a b", "name"),
        ("bare", "d", "no system disk"),
        ("none", "d", "none"),
    ] {
        let e = env
            .ctl
            .clone_vm(CLI, &clone_req(vm, name), &mut |_| true)
            .unwrap_err();
        assert!(e.to_string().contains(why), "{e}");
    }
    assert!(env.ctl.store().pending_clones().unwrap().is_empty());
}

#[test]
fn a_cancelled_or_failed_clone_leaves_nothing_behind() {
    let env = Env::new("cl3");
    env.no_disk_floor();
    env.ctl.create_vm(CLI, &create("t", Some(GIB))).unwrap();
    let files = || {
        let list = |d: PathBuf| std::fs::read_dir(d).unwrap().count();
        (
            list(env.ctl.layout().disks_dir()),
            list(env.ctl.layout().vms_dir()),
        )
    };
    let before = files();
    let e = env
        .ctl
        .clone_vm(CLI, &clone_req("t", "c"), &mut |p| p < 50.0)
        .unwrap_err();
    assert!(e.to_string().contains("cancelled"), "{e}");
    assert_eq!(files(), before);
    // Also when the copy is done, but not yet recorded.
    assert!(
        env.ctl
            .clone_vm(CLI, &clone_req("t", "c"), &mut |p| p < 100.0)
            .is_err()
    );
    assert_eq!(files(), before);
    *env.images.fail_call.lock().unwrap() = Some("copy");
    assert!(
        env.ctl
            .clone_vm(CLI, &clone_req("t", "c"), &mut |_| true)
            .is_err()
    );
    assert_eq!(files(), before);
    assert_eq!(env.audit().last().unwrap(), &("vm.clone".to_owned(), false));
    env.ctl
        .clone_vm(CLI, &clone_req("t", "c"), &mut |_| true)
        .unwrap();
}

#[test]
fn a_half_clone_is_removed_at_the_next_start() {
    let env = Env::new("cl4");
    let half = env.ctl.store().begin_clone("c").unwrap();
    let layout = env.ctl.layout();
    let disk = layout.disk_path(&half.disk_id).unwrap();
    let dir = layout.vm_dir(&half.vm_id).unwrap();
    std::fs::write(&disk, "half").unwrap();
    std::fs::create_dir_all(dir.join("seed")).unwrap();
    // Unknown files are never touched.
    let unknown = layout.disks_dir().join(format!("{}.qcow2", "a".repeat(32)));
    std::fs::write(&unknown, "?").unwrap();
    assert!(env.ctl.create_vm(CLI, &create("c", None)).is_err());
    let next = env.reopen();
    assert!(!disk.exists() && !dir.exists() && unknown.is_file());
    next.create_vm(CLI, &create("c", None)).unwrap();
}

#[test]
fn the_source_is_locked_while_it_is_copied() {
    let env = Env::new("cl5");
    env.no_disk_floor();
    env.ctl.create_vm(CLI, &create("t", Some(GIB))).unwrap();
    let ctl = Arc::clone(&env.ctl);
    *env.images.during.lock().unwrap() = Some(Box::new(move || {
        let e = ctl.start_vm(CLI, "t").unwrap_err();
        assert!(e.to_string().contains("being copied"), "{e}");
        let e = ctl.create_vm(CLI, &create("c", None)).unwrap_err();
        assert!(matches!(e, ControllerError::Conflict(_)), "{e}");
        // Another copy does not take this one for a half one.
        ctl.create_vm(CLI, &create("u", Some(GIB))).unwrap();
        ctl.clone_vm(CLI, &clone_req("u", "v"), &mut |_| true)
            .unwrap();
        assert!(ctl.show_vm("c").is_err(), "not before it is whole");
    }));
    env.ctl
        .clone_vm(CLI, &clone_req("t", "c"), &mut |_| true)
        .unwrap();
    env.ctl.show_vm("c").unwrap();
}

#[test]
fn a_clone_needs_room() {
    let env = Env::new("cl6");
    env.ctl.create_vm(CLI, &create("t", Some(GIB))).unwrap();
    env.ctl
        .set_setting(CLI, "min_free_disk", &(1u64 << 50).into())
        .unwrap();
    let e = env
        .ctl
        .clone_vm(CLI, &clone_req("t", "c"), &mut |_| true)
        .unwrap_err();
    assert!(e.to_string().contains("not enough disk space"), "{e}");
    assert!(env.ctl.store().pending_clones().unwrap().is_empty());
}

// ---- Problem reports (ADR-0036) --------------------------------------------

/// What stands in every planted place and must not be in a report.
const PLANTED: [&str; 11] = [
    "customer_token",
    "deb",
    "Shop-Server",
    "shop-server",
    "gone-customer",
    "customer-tool",
    LOGIN_PASSWORD,
    "debian-live",
    "failed-tpl",
    "maxmuster",
    "OFFICE-PC",
];

fn report_host() -> ReportHost {
    let mut redactor = avm_domain::report::Redactor::default();
    redactor.home("/home/maxmuster");
    redactor.user("maxmuster");
    redactor.computer("OFFICE-PC");
    let token = "0123456789abcdef".repeat(4);
    ReportHost {
        facts: vec!["Fake OS 1".into()],
        log: vec![
            "avmd[1]: listening on /home/maxmuster/run/avmd.sock".into(),
            format!("avmd[1]: console at http://127.0.0.1:4711/{token}/ of VM \"deb\""),
            "avmd[1]: console session of VM gone-customer ended after 1 s".into(),
            "avmd[1]: no VM named \"gone-customer\" on office-pc.local".into(),
        ],
        crash: vec!["panicked at /home/maxmuster/src/app.rs:1".into()],
        redactor,
    }
}

/// Whether `text` has `word` with nothing alphanumeric around it.
fn has_word(text: &str, word: &str) -> bool {
    text.match_indices(word).any(|(i, _)| {
        let before = text[..i].chars().next_back();
        let after = text[i + word.len()..].chars().next();
        let part = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
        !part(before) && !part(after)
    })
}

#[test]
fn a_report_has_no_names_and_no_secrets() {
    let env = login_run_env("pbr");
    let ctl = &env.ctl;
    ctl.create_vm(CLI, &create("deb", Some(GIB))).unwrap();
    ctl.create_vm_from_template(CLI, &from_template("Shop-Server", "debian-live", None))
        .unwrap();
    // Failures that name what exists, what is gone, and a guest's program.
    for name in ["gone-customer", "deb"] {
        let _ = ctl.create_vm(CLI, &create(name, None));
    }
    ctl.edit_vm(
        CLI,
        "gone-customer",
        &VmChanges {
            name: Some("deb".into()),
            ..Default::default()
        },
    )
    .unwrap_err();
    ctl.delete_vm(CLI, "gone-customer", false).unwrap();
    ctl.start_vm(CLI, "gone-customer").unwrap_err();
    let id = ctl.show_vm("Shop-Server").unwrap().id;
    for (action, detail) in [
        (
            "guest.exec",
            "program \"customer-tool\", 2 argument(s): the guest is gone",
        ),
        (
            "guest.download",
            "/home/avm/Contract.pdf: No such file or directory",
        ),
        (
            "guest.upload",
            "the guest's tar failed (exit code 2): tar: Contract.pdf: no room",
        ),
        (
            "test.run",
            "the suite is not valid: unknown field `customer_token`",
        ),
        ("vm.logs", "see `avm vm logs gone-customer --log serial`"),
    ] {
        ctl.store()
            .append_audit(&avm_storage::AuditEvent {
                client: ClientKind::Cli,
                client_detail: None,
                action: action.into(),
                target: Some(format!("vm:{id}")),
                ok: false,
                detail: Some(detail.into()),
            })
            .unwrap();
    }
    let failed = env.build_template("failed-tpl", false);
    let printed = failed.error.expect("the build failed");
    let (_, printed) = printed.split_once("Serial log:\n").expect("guest output");
    assert!(!printed.trim().is_empty());
    let dir = ctl.layout().vm_dir(&id).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("qemu.log"),
        "qemu: /home/maxmuster/x: cannot open\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("serial.log"),
        format!("shop-server login: {LOGIN_PASSWORD} {printed}\n"),
    )
    .unwrap();

    let about = |vm: Option<&str>, template: Option<&str>, guest_output| {
        let req = ReportRequest {
            vm: vm.map(Into::into),
            template: template.map(Into::into),
            guest_output,
        };
        let text = ctl.problem_report(CLI, &req, report_host()).unwrap().text;
        for word in PLANTED {
            assert!(!has_word(&text, word), "{word} in:\n{text}");
        }
        assert!(!text.contains("0123456789abcdef0123"), "{text}");
        assert_eq!(text.contains(printed.trim()), guest_output, "{text}");
        // A file in the guest, named by the guest's `tar`.
        assert_eq!(text.contains("Contract"), guest_output, "{text}");
        text
    };
    let text = about(None, None, false);
    for part in [
        "System\n  Fake OS 1\n",
        "Checks\n  host: ok:",
        "VMs: 2 (2 stopped)",
        "changed settings: min_free_disk = 0",
        "templates: 2 (1 failed, 1 ready)",
        " UTC vm.start (cli): no VM named \"<name>\"",
        "guest.exec vm-1 (cli): program \"<name>\", 2 argument(s): the guest is gone",
        "Last crash of the window\n  panicked at ~/src/app.rs:1\n",
        "avmd[1]: console at http://127.0.0.1:4711/<key>/ of VM \"vm-",
        "avmd[1]: no VM named \"<name>\" on <computer>.local\n",
    ] {
        assert!(text.contains(part), "{part:?} is not in:\n{text}");
    }
    let text = about(Some("Shop-Server"), None, false);
    assert!(text.contains("About vm-"), "{text}");
    assert!(
        text.contains("from an ISO template: Enter at the boot menu yes"),
        "{text}"
    );
    assert!(
        text.contains("Log of the VM: qemu\n  qemu: ~/x: cannot open\n"),
        "{text}"
    );
    assert!(!text.contains("Log of the VM: serial"));
    let text = about(Some("Shop-Server"), None, true);
    assert!(text.contains("Log of the VM: serial\n  vm-"), "{text}");
    let text = about(None, Some("failed-tpl"), false);
    assert!(text.contains("About template-2\n  state: failed"), "{text}");
    assert!(
        text.contains("Serial log: (what the guest printed is left out)"),
        "{text}"
    );
    about(None, Some("failed-tpl"), true);
}

#[test]
fn a_report_names_the_failed_start_and_the_crash() {
    let env = Env::new("pbr2");
    let ctl = &env.ctl;
    ctl.create_vm(CLI, &create("c", Some(GIB))).unwrap();
    *env.backend.fail.lock().unwrap() = Some("QEMU: out of memory".into());
    ctl.start_vm(CLI, "c").unwrap_err();
    let req = ReportRequest {
        vm: Some("c".into()),
        ..ReportRequest::default()
    };
    let report = || {
        ctl.problem_report(CLI, &req, ReportHost::default())
            .unwrap()
            .text
    };
    let text = report();
    assert!(text.contains("last error, 2"), "{text}");
    assert_eq!(text.matches("QEMU: out of memory").count(), 2, "{text}");
    *env.backend.fail.lock().unwrap() = None;
    ctl.start_vm(CLI, "c").unwrap();
    env.backend.last_machine().lock().unwrap().exited = Some("exit code: 1".into());
    wait_state(&env, "c", VmState::Crashed);
    let text = report();
    assert!(text.contains("vm.crashed vm-1 (avmd): "), "{text}");
    assert!(text.contains("state: crashed"), "{text}");
}

#[test]
fn a_report_is_for_the_user_and_about_one_thing() {
    let env = Env::new("pbr3");
    let project = env.user_dir();
    env.ctl.set_mcp_enabled(CLI, true).unwrap();
    let agent = agent_in(&env, &project);
    let before = env.audit().len();
    let ask = |caller: &Caller, vm: Option<&str>, template: Option<&str>| {
        let req = ReportRequest {
            vm: vm.map(Into::into),
            template: template.map(Into::into),
            guest_output: false,
        };
        env.ctl.problem_report(caller, &req, ReportHost::default())
    };
    let e = ask(&agent, None, None).unwrap_err();
    assert!(matches!(e, ControllerError::NotAllowed(_)), "{e}");
    let e = ask(CLI, Some("a"), Some("b")).unwrap_err();
    assert!(matches!(e, ControllerError::Invalid { .. }), "{e}");
    for (vm, template) in [(Some("nope"), None), (None, Some("nope"))] {
        let e = ask(CLI, vm, template).unwrap_err();
        assert!(matches!(e, ControllerError::NotFound(_)), "{e}");
    }
    ask(CLI, None, None).unwrap();
    // Reading is not audited.
    assert_eq!(env.audit().len(), before);
}

#[test]
fn a_very_long_log_keeps_its_end() {
    let env = Env::new("pbr4");
    let host = ReportHost {
        log: (0..5000)
            .map(|i| format!("line {i} {}", "x".repeat(80)))
            .collect(),
        ..ReportHost::default()
    };
    let text = env
        .ctl
        .problem_report(CLI, &ReportRequest::default(), host)
        .unwrap()
        .text;
    assert!(text.chars().count() < avm_domain::report::MAX_REPORT_CHARS);
    assert!(text.contains("older lines left out"));
    assert!(text.ends_with(&format!("line 4999 {}\n", "x".repeat(80))));
}
