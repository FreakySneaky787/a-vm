// SPDX-License-Identifier: Apache-2.0

//! Helpers shared by the `avmd` end-to-end tests.

#![allow(dead_code)] // each test binary uses a different subset

pub mod rfb;
// Also used by the desktop end-to-end tests (`#[path]`).
mod boot_iso;
#[allow(unused_imports)]
pub use boot_iso::{
    BOOT_DISK_MESSAGE, BOOT_ISO_MESSAGE, boot_iso, disk_boot_sector, installer_iso, typing_iso,
};

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use avm_domain::ClientKind;
use avm_ipc::{Client, ClientError, RunDir};
use serde_json::{Value, json};

pub const AVMD: &str = env!("CARGO_BIN_EXE_avmd");
pub const GIB: u64 = 1 << 30;

/// How the test `avmd` finds QEMU.
#[derive(Clone)]
enum QemuMode {
    /// `AVM_QEMU_DIR`; `None`: a directory that does not exist.
    Explicit(Option<PathBuf>),
    /// No `AVM_QEMU_DIR`: the managed root `AVM_RUNTIME_ROOT` and `PATH`,
    /// as for a user, so that the runtime manager decides.
    Search {
        root: PathBuf,
        path: Option<PathBuf>,
    },
}

/// A private runtime directory with the data directory inside it; the
/// `avmd` is killed and everything removed on drop.
pub struct TestAvmd {
    pub dir: RunDir,
    qemu: QemuMode,
    /// The data directory, `<runtime dir>/data` unless given.
    data: PathBuf,
    /// `AVM_GUEST_TOOLS_DIR`; an empty directory unless given, so a
    /// fetched guest tool in the user's cache never changes what a test
    /// builds.
    guest_tools: Option<PathBuf>,
    /// The `avmd` program: this build's, or an older release's.
    program: PathBuf,
    pub child: Child,
}

impl TestAvmd {
    pub fn start(tag: &str, qemu_dir: Option<&Path>) -> TestAvmd {
        Self::start_mode(tag, QemuMode::Explicit(qemu_dir.map(Path::to_path_buf)))
    }

    /// Without `AVM_QEMU_DIR`: the managed runtime root is `runtime_root`,
    /// and `PATH` is `path` only (or unset).
    pub fn start_searching(tag: &str, runtime_root: &Path, path: Option<&Path>) -> TestAvmd {
        Self::start_mode(
            tag,
            QemuMode::Search {
                root: runtime_root.to_path_buf(),
                path: path.map(Path::to_path_buf),
            },
        )
    }

    /// On an existing data directory, which outlives the test (for data
    /// that takes long to build, like a Windows template).
    pub fn start_with_data(tag: &str, qemu_dir: &Path, data: &Path) -> TestAvmd {
        Self::start_in(
            tag,
            QemuMode::Explicit(Some(qemu_dir.to_path_buf())),
            Some(data),
        )
    }

    /// With the guest tools (the pinned agent package, the OpenSSH MSI) in
    /// `guest_tools`.
    pub fn start_with_guest_tools(tag: &str, qemu_dir: &Path, guest_tools: &Path) -> TestAvmd {
        Self::start_full(
            tag,
            QemuMode::Explicit(Some(qemu_dir.to_path_buf())),
            None,
            Some(guest_tools),
        )
    }

    /// The `avmd` of another release, for upgrade tests; [`Self::upgrade`]
    /// puts this build's in its place.
    pub fn start_release(
        tag: &str,
        program: &Path,
        qemu_dir: Option<&Path>,
        guest_tools: Option<&Path>,
    ) -> TestAvmd {
        Self::start_program(
            tag,
            QemuMode::Explicit(qemu_dir.map(Path::to_path_buf)),
            None,
            guest_tools,
            program,
        )
    }

    fn start_mode(tag: &str, qemu: QemuMode) -> TestAvmd {
        Self::start_in(tag, qemu, None)
    }

    fn start_in(tag: &str, qemu: QemuMode, data: Option<&Path>) -> TestAvmd {
        Self::start_full(tag, qemu, data, None)
    }

    fn start_full(
        tag: &str,
        qemu: QemuMode,
        data: Option<&Path>,
        guest_tools: Option<&Path>,
    ) -> TestAvmd {
        Self::start_program(tag, qemu, data, guest_tools, Path::new(AVMD))
    }

    fn start_program(
        tag: &str,
        qemu: QemuMode,
        data: Option<&Path>,
        guest_tools: Option<&Path>,
        program: &Path,
    ) -> TestAvmd {
        let root = std::env::temp_dir().join(format!("avmd-v-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = RunDir::new(root).unwrap();
        let data = data.map_or_else(|| dir.root().join("data"), Path::to_path_buf);
        let guest_tools = guest_tools.map(Path::to_path_buf);
        let child = Self::spawn(program, &dir, &qemu, &data, guest_tools.as_deref());
        TestAvmd {
            dir,
            qemu,
            data,
            guest_tools,
            program: program.to_path_buf(),
            child,
        }
    }

    fn spawn(
        program: &Path,
        dir: &RunDir,
        qemu: &QemuMode,
        data: &Path,
        guest_tools: Option<&Path>,
    ) -> Child {
        let mut command = Command::new(program);
        command
            .arg("--runtime-dir")
            .arg(dir.root())
            .arg("--data-dir")
            .arg(data)
            .arg("--idle-timeout")
            .arg("60")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Self::log_file(dir))
            .env(
                "AVM_GUEST_TOOLS_DIR",
                guest_tools.map_or_else(|| dir.root().join("no-guest-tools"), Path::to_path_buf),
            );
        match qemu {
            QemuMode::Explicit(Some(q)) => command.env("AVM_QEMU_DIR", q),
            // Make sure a test without QEMU cannot find one by accident.
            QemuMode::Explicit(None) => command
                .env("AVM_QEMU_DIR", dir.root().join("no-qemu"))
                .env_remove("PATH"),
            QemuMode::Search { root, path } => {
                command
                    .env_remove("AVM_QEMU_DIR")
                    .env("AVM_RUNTIME_ROOT", root);
                match path {
                    Some(p) => command.env("PATH", p),
                    None => command.env_remove("PATH"),
                }
            }
        };
        let child = command.spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while Client::connect(dir, ClientKind::Cli).is_err() {
            assert!(Instant::now() < deadline, "avmd did not come up");
            std::thread::sleep(Duration::from_millis(50));
        }
        child
    }

    /// avmd's stderr goes next to (not into) the runtime directory, so it
    /// survives the cleanup for a failing test.
    fn log_file(dir: &RunDir) -> Stdio {
        let mut name = dir.root().as_os_str().to_owned();
        name.push(".log");
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(PathBuf::from(name))
            .map(Stdio::from)
            .unwrap_or_else(|_| Stdio::null())
    }

    /// Kills avmd (as a crash would) and starts a new one on the same
    /// runtime and data directories.
    pub fn restart(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.child = Self::spawn(
            &self.program,
            &self.dir,
            &self.qemu,
            &self.data,
            self.guest_tools.as_deref(),
        );
    }

    /// Like [`Self::restart`], but with this build's `avmd`.
    pub fn upgrade(&mut self) {
        self.program = AVMD.into();
        self.restart();
    }

    pub fn client(&self, kind: ClientKind) -> Client {
        if kind == ClientKind::Mcp {
            // MCP clients are refused until the user enables MCP.
            self.client(ClientKind::Cli)
                .call("mcp.enable", Value::Null)
                .unwrap();
        }
        Client::connect(&self.dir, kind).unwrap()
    }

    /// Lets test runs start whatever the temp dir's volume has free. The
    /// data directory sits in the host's temp dir, which can be smaller than
    /// the 10 GiB `min_free_disk` default (a 7.7 GiB `/tmp` tmpfs under
    /// WSL), and the scheduler then waits for space forever.
    pub fn without_disk_floor(&self) {
        self.client(ClientKind::Cli)
            .call("settings.set", json!({"key": "min_free_disk", "value": 0}))
            .unwrap();
    }

    pub fn disks_dir(&self) -> PathBuf {
        self.data.join("disks")
    }

    pub fn data_dir(&self) -> &Path {
        &self.data
    }
}

/// A directory beside the test's runtime directory, removed on drop. That
/// one is A-VM's own, so agents and excerpts have to stay out of it.
#[allow(dead_code)]
pub struct Beside(pub PathBuf);

#[allow(dead_code)]
impl Beside {
    pub fn new(avmd: &TestAvmd, suffix: &str) -> Beside {
        let mut name = avmd.dir.root().as_os_str().to_owned();
        name.push(suffix);
        let dir = PathBuf::from(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Beside(dir)
    }
}

impl Drop for Beside {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Drop for TestAvmd {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        // Windows refuses to delete files that the just-killed avmd or its
        // QEMU still hold for a moment; retry briefly.
        for _ in 0..50 {
            if std::fs::remove_dir_all(self.dir.root()).is_ok() || !self.dir.root().exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let mut log = self.dir.root().as_os_str().to_owned();
        log.push(".log");
        if !std::thread::panicking() {
            let _ = std::fs::remove_file(PathBuf::from(log));
        }
    }
}

pub fn rpc_code(result: Result<Value, ClientError>) -> i64 {
    match result {
        Err(ClientError::Rpc(e)) => e.code,
        other => panic!("expected an RPC error, got {other:?}"),
    }
}

/// Waits until the VM's serial log contains `text`; panics with the log
/// after `wait`.
pub fn wait_for_serial(avmd: &TestAvmd, vm_id: &str, text: &str, wait: Duration) {
    let serial = avmd
        .dir
        .root()
        .join("data")
        .join("vms")
        .join(vm_id)
        .join("serial.log");
    let deadline = Instant::now() + wait;
    loop {
        let log = String::from_utf8_lossy(&std::fs::read(&serial).unwrap_or_default()).into_owned();
        if log.contains(text) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "no {text:?} on the serial console; log:\n{log}"
        );
        std::thread::sleep(Duration::from_millis(250));
    }
}
