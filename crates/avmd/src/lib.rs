// SPDX-License-Identifier: Apache-2.0

//! `avmd`, the A-VM controller (ADR-0001, ADR-0011, ADR-0014).
//!
//! Single instance per user, IPC server with handshake, exit after an idle
//! period (slice 1); VM definitions, disks and the audit log through
//! [`avm_controller::Controller`] (slice 4, methods in `methods.rs`); VM
//! lifecycle with one supervisor per running VM and state notifications
//! (slice 5, ADR-0016); media and import (slice 6); the runtime manager and
//! `doctor` (slice 7, ADR-0018); console sessions (slice 8, ADR-0013, `avm-console`). `avmd` does not exit for idleness while a
//! VM runs, and its VMs end with it (ADR-0011 D4).

mod methods;

use std::fmt;
use std::fs::{File, TryLockError};
use std::io::{self, Write};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime};

use avm_controller::{Controller, QemuImg, QemuRuntimes};
use avm_ipc::protocol::protocol_version;
use avm_ipc::server::{Outcome, ServerIdentity, serve_connection};
use avm_ipc::transport::Listener;
use avm_ipc::{RunDir, Token};
use avm_qemu::{RuntimeCache, RuntimeSearch};
use avm_storage::DataLayout;
use avm_vm::QemuBackend;

use methods::AvmdHandler;

pub use avm_ipc::client::EXIT_ALREADY_RUNNING;

/// Default idle period before `avmd` exits when no client is connected.
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(300);

/// How often the accept loop checks for idleness.
const POLL: Duration = Duration::from_millis(100);

#[derive(Debug, Clone)]
pub struct Config {
    pub run_dir: RunDir,
    pub idle_timeout: Duration,
    /// The persistent data directory (database, disks).
    pub data: DataLayout,
    /// Where to find the QEMU runtime (`qemu-img`, `qemu-system-x86_64`).
    pub runtime: RuntimeSearch,
    /// The pinned noVNC release for console sessions (ADR-0013), if known.
    pub novnc_dir: Option<std::path::PathBuf>,
    /// Guest tools fetched by A-VM's scripts (the Win32-OpenSSH MSI for
    /// Windows template builds), if known.
    pub guest_tools_dir: Option<std::path::PathBuf>,
}

#[derive(Debug)]
pub enum RunError {
    /// Another `avmd` holds the lock of this runtime directory.
    AlreadyRunning(RunDir),
    Io(String),
}

impl RunError {
    /// Process exit code for this error.
    pub fn exit_code(&self) -> i32 {
        match self {
            RunError::AlreadyRunning(_) => EXIT_ALREADY_RUNNING,
            RunError::Io(_) => 1,
        }
    }
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RunError::AlreadyRunning(dir) => write!(
                f,
                "another avmd is already running for {} (lock {})",
                dir.root().display(),
                dir.lock().display()
            ),
            RunError::Io(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for RunError {}

fn io_err(what: &str, path: &std::path::Path) -> impl FnOnce(io::Error) -> RunError {
    let ctx = format!("{what} {}", path.display());
    move |e| RunError::Io(format!("{ctx}: {e}"))
}

/// Logs one line to stderr. Never pass secrets.
pub(crate) fn log(msg: &str) {
    eprintln!("avmd[{}]: {msg}", std::process::id());
}

/// Runs the controller until it has been idle for `config.idle_timeout`.
pub fn run(config: &Config) -> Result<(), RunError> {
    let dir = &config.run_dir;
    dir.prepare()
        .map_err(|e| RunError::Io(format!("runtime directory: {e}")))?;
    let lock = acquire_lock(dir)?;

    // Open the data directory before listening, so that a client never
    // reaches an avmd that cannot serve it. Only the lock holder may open it.
    let runtime = Arc::new(RuntimeCache::new(config.runtime.clone()));
    let images = QemuImg::new(Arc::clone(&runtime));
    let runtimes = QemuRuntimes::new(Arc::clone(&runtime));
    let backend = Arc::new(QemuBackend::new(runtime, config.runtime.path_var.clone()));
    let (controller, crashed) = Controller::open(
        config.data.clone(),
        Box::new(images),
        backend,
        Box::new(runtimes),
        dir.root().to_path_buf(),
    )
    .map(|(c, crashed)| (c.with_guest_tools(config.guest_tools_dir.clone()), crashed))
    .map_err(|e| {
        RunError::Io(format!(
            "data directory {}: {e}",
            config.data.root().display()
        ))
    })?;
    for id in &crashed {
        log(&format!(
            "VM {id} was active when the last avmd ended; marked crashed"
        ));
    }

    // We hold the lock, so a socket or token left here belongs to a dead
    // instance. Order matters for clients: token first, then the socket.
    remove_if_exists(&dir.socket())?;
    let token = Token::generate().map_err(|e| RunError::Io(e.to_string()))?;
    token
        .write_file(&dir.token())
        .map_err(io_err("cannot write token", &dir.token()))?;
    let listener = Listener::bind(&dir.socket()).map_err(io_err("cannot bind", &dir.socket()))?;
    listener
        .set_nonblocking(true)
        .map_err(io_err("cannot configure", &dir.socket()))?;
    log(&format!(
        "{} listening on {} (protocol {}, idle timeout {:?}, data {})",
        env!("CARGO_PKG_VERSION"),
        dir.socket().display(),
        protocol_version(),
        config.idle_timeout,
        config.data.root().display()
    ));

    let result = serve(
        &listener,
        token,
        config.idle_timeout,
        controller,
        config.novnc_dir.clone(),
        dir.clone(),
    );

    drop(listener);
    let _ = std::fs::remove_file(dir.socket());
    let _ = std::fs::remove_file(dir.token());
    drop(lock);
    log("stopped");
    result
}

fn acquire_lock(dir: &RunDir) -> Result<File, RunError> {
    let path = dir.lock();
    let mut file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(io_err("cannot open lock", &path))?;
    match file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Err(RunError::AlreadyRunning(dir.clone())),
        Err(TryLockError::Error(e)) => return Err(io_err("cannot lock", &path)(e)),
    }
    // The PID is informational only; the lock is what counts.
    file.set_len(0)
        .and_then(|()| writeln!(file, "{}", std::process::id()))
        .map_err(io_err("cannot write lock", &path))?;
    Ok(file)
}

fn remove_if_exists(path: &std::path::Path) -> Result<(), RunError> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_err("cannot remove stale", path)(e)),
    }
}

struct Shared {
    token: Token,
    identity: ServerIdentity,
    handler: AvmdHandler,
    active: AtomicUsize,
    next_connection: AtomicU64,
    last_activity: Mutex<Instant>,
}

fn serve(
    listener: &Listener,
    token: Token,
    idle_timeout: Duration,
    controller: Controller,
    novnc_dir: Option<std::path::PathBuf>,
    run_dir: RunDir,
) -> Result<(), RunError> {
    let pid = std::process::id();
    let shared = Arc::new(Shared {
        token,
        identity: ServerIdentity {
            server_version: env!("CARGO_PKG_VERSION").to_owned(),
            pid,
        },
        handler: AvmdHandler {
            pid,
            started: SystemTime::now(),
            controller: Arc::new(controller),
            run_dir,
            subscribed: Arc::default(),
            novnc_dir,
        },
        active: AtomicUsize::new(0),
        next_connection: AtomicU64::new(1),
        last_activity: Mutex::new(Instant::now()),
    });
    // What the previous avmd left of snapshots and copies. It needs the
    // runtime, whose first use can take a while, so clients are not kept
    // waiting for it.
    let controller = Arc::clone(&shared.handler.controller);
    if let Err(e) = std::thread::Builder::new()
        .name("tidy".into())
        .spawn(move || controller.tidy_unfinished())
    {
        log(&format!("cannot clean up unfinished operations: {e}"));
    }
    loop {
        match listener.accept() {
            Ok(stream) => {
                let conn = Arc::clone(&shared);
                shared.active.fetch_add(1, Ordering::SeqCst);
                let id = shared.next_connection.fetch_add(1, Ordering::SeqCst);
                let spawned =
                    std::thread::Builder::new()
                        .name(format!("ipc-{id}"))
                        .spawn(move || {
                            let outcome = serve_connection(
                                stream,
                                &conn.token,
                                &conn.identity,
                                id,
                                &conn.handler,
                            );
                            log_outcome(id, &outcome);
                            *conn.last_activity.lock().unwrap_or_else(|p| p.into_inner()) =
                                Instant::now();
                            conn.active.fetch_sub(1, Ordering::SeqCst);
                        });
                if let Err(e) = spawned {
                    // The connection never ran: it must not keep `avmd`
                    // from its idle exit.
                    shared.active.fetch_sub(1, Ordering::SeqCst);
                    log(&format!("cannot start a connection thread: {e}"));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                let idle_since = *shared
                    .last_activity
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                let controller = &shared.handler.controller;
                let running = controller.active_vms()
                    + controller.active_builds()
                    + controller.active_runs()
                    + controller.active_operations();
                if running > 0 {
                    // A running VM, template build, test run, snapshot, clone or copy keeps
                    // avmd alive; the idle period starts when the last one ends.
                    *shared
                        .last_activity
                        .lock()
                        .unwrap_or_else(|p| p.into_inner()) = Instant::now();
                } else if shared.active.load(Ordering::SeqCst) == 0
                    && idle_since.elapsed() >= idle_timeout
                {
                    log(&format!("idle for {idle_timeout:?}, exiting"));
                    return Ok(());
                }
                std::thread::sleep(POLL);
            }
            Err(e) => {
                log(&format!("accept failed: {e}"));
                std::thread::sleep(POLL);
            }
        }
    }
}

fn log_outcome(id: u64, outcome: &Outcome) {
    match outcome {
        Outcome::Closed(s) => log(&format!(
            "connection {id} ({} {}) closed",
            s.client.as_str(),
            s.client_version
        )),
        Outcome::Rejected(why) => log(&format!("connection {id} rejected: {why}")),
        Outcome::Aborted(s, why) => log(&format!(
            "connection {id} ({}) aborted: {why}",
            s.client.as_str()
        )),
    }
}
