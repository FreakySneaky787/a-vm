// SPDX-License-Identifier: Apache-2.0

//! The bridge between the window and `avmd` (`PHASE5_PLAN.md` D2).
//!
//! The window sends a method name and its params; the bridge checks the
//! method against [`ALLOWED_METHODS`], connects to `avmd` as a `Desktop`
//! client (starting it on demand, like `avm`), forwards the request and
//! hands back `avmd`'s result or error unchanged. It never retries a
//! request: requests are not idempotent.

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use avm_domain::ClientKind;
use avm_ipc::{Client, ClientError, RunDir, StartOptions, call_timeout, connect_or_start};
use serde::Serialize;
use serde_json::Value;

/// The `avmd` methods the window may call. Each view adds the methods it
/// uses, and nothing generic.
pub const ALLOWED_METHODS: &[&str] = &[
    // Overview and dashboard.
    "version",
    "doctor",
    "vm.list",
    "test.runs",
    // VM manager (slice 3).
    "vm.show",
    "vm.edit",
    "vm.delete",
    "vm.start",
    "vm.pause",
    "vm.resume",
    "vm.shutdown",
    "vm.force_stop",
    "vm.logs",
    "disk.list",
    "disk.create",
    "disk.attach",
    "disk.detach",
    "disk.resize",
    "media.list",
    "vm.attach_media",
    "vm.detach_media",
    // Wizard and templates (slice 4).
    "vm.create",
    "vm.create_from_template",
    "vm.import",
    "media.add",
    "template.list",
    "template.show",
    "template.create",
    "template.delete",
    // Console (slice 5).
    "console.open",
    // Runs (slice 6).
    "test.validate",
    // Suite editor (slice 7).
    "test.parse",
    "test.render",
    "test.schema",
    // Simpler suites: "From project…".
    "project.detect",
    "test.starter",
    // Cutting an excerpt of the screen for a suite.
    "vm.screen",
    "test.picture",
    "picture.cut",
    "test.run",
    "test.runs",
    "test.show",
    "test.history",
    "test.cancel",
    "test.delete_run",
    // Agents and audit (slice 8).
    "mcp.status",
    "mcp.enable",
    "mcp.disable",
    "mcp.allow",
    "mcp.disallow",
    "audit.list",
    // Settings, storage, runtimes (slice 9).
    "settings.list",
    "settings.set",
    "settings.reset",
    "storage.usage",
    "disk.delete",
    "media.remove",
    "runtime.list",
    "runtime.verify",
    "runtime.select",
    "runtime.rollback",
    // Snapshots of a VM (`vm.show` lists them).
    "snapshot.create",
    "snapshot.restore",
    "snapshot.delete",
    // Guest passwords: the wizard and "Set password…".
    "guest.set_password",
    // The problem report.
    "support.report",
];

/// The methods whose notifications the window follows (`PHASE5_PLAN.md`
/// D2), each on a connection of its own: `test.watch` streams a run's
/// events until it ends. Closing the connection cancels `runtime.install`
/// and `vm.clone`.
pub const STREAM_METHODS: &[&str] = &["test.watch", "runtime.install", "vm.clone", "vm.export"];

/// How long a stream may be quiet: a step can run for hours without
/// output (a run's timeout is at most 24 h).
const STREAM_QUIET: Duration = Duration::from_secs(25 * 3600);

/// Methods that can take long: minutes (copying an image, hashing an ISO)
/// or, on a cold runtime, over 30 s (`vm.start`, `doctor` with the WHPX
/// probe). Each gets a connection of its own, so the window's other calls
/// do not wait behind it on the shared one.
pub const LONG_METHODS: &[&str] = &[
    "vm.import",
    "media.add",
    "vm.start",
    "doctor",
    // These wait for `qemu-img`, which verifies the runtime on first use
    // (avm-ipc `call_timeout`: up to 300 s on a cold start).
    "vm.create",
    "vm.create_from_template",
    "template.create",
    "disk.create",
    "disk.resize",
    // A managed runtime is hashed and its binaries run before it is
    // accepted; cold, that took over 30 s.
    "runtime.verify",
    "runtime.select",
    "runtime.rollback",
    // Walks the whole data directory, which can take seconds.
    "storage.usage",
    // `qemu-img` again, and a large disk takes it longer.
    "snapshot.create",
    "snapshot.restore",
    "snapshot.delete",
    // Waits for a just-started guest first (`wait_secs`).
    "guest.set_password",
    "support.report",
    // Waits for the VM's supervisor, and searches a picture for seconds.
    "vm.screen",
    "picture.cut",
];

/// How long a new `avmd` may take to accept connections (as `avm`).
const START_TIMEOUT: Duration = Duration::from_secs(10);

pub fn is_allowed(method: &str) -> bool {
    ALLOWED_METHODS.contains(&method)
}

/// Why a call failed, as the window sees it (serialized with a `kind`).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BridgeError {
    /// The method is not on [`ALLOWED_METHODS`]; `avmd` was not contacted.
    NotAllowed { method: String },
    /// `avmd` answered with an error.
    Rpc {
        code: i64,
        message: String,
        data: Option<Value>,
    },
    /// The connection to `avmd` failed or broke.
    Connection { message: String },
    /// `avmd` was not running and could not be started.
    Start { message: String },
}

impl From<ClientError> for BridgeError {
    fn from(e: ClientError) -> Self {
        match e {
            ClientError::Rpc(e) => BridgeError::Rpc {
                code: e.code,
                message: e.message,
                data: e.data,
            },
            e @ ClientError::Start(_) => BridgeError::Start {
                message: e.to_string(),
            },
            e => BridgeError::Connection {
                message: e.to_string(),
            },
        }
    }
}

/// One connection to `avmd`, made when first needed and made again after
/// it broke.
pub struct Bridge {
    run_dir: RunDir,
    start: StartOptions,
    client: Mutex<Option<Client>>,
}

impl Bridge {
    pub fn new(run_dir: RunDir, start: StartOptions) -> Bridge {
        Bridge {
            run_dir,
            start,
            client: Mutex::new(None),
        }
    }

    /// The runtime directory of the `avmd` this bridge talks to.
    pub fn run_dir(&self) -> &RunDir {
        &self.run_dir
    }

    /// The runtime directory from the environment (`AVM_RUNTIME_DIR`, else
    /// per user) and the `avmd` from `AVM_AVMD`, else next to this
    /// executable.
    pub fn from_env() -> Result<Bridge, BridgeError> {
        let start_error = |message: String| BridgeError::Start { message };
        let run_dir = RunDir::from_env().map_err(|e| start_error(e.to_string()))?;
        let avmd = match std::env::var_os("AVM_AVMD") {
            Some(path) => PathBuf::from(path),
            None => {
                let exe = std::env::current_exe()
                    .map_err(|e| start_error(format!("cannot locate the application: {e}")))?;
                let dir = exe.parent().ok_or_else(|| {
                    start_error(format!("{} has no parent directory", exe.display()))
                })?;
                dir.join(format!("avmd{}", std::env::consts::EXE_SUFFIX))
            }
        };
        Ok(Bridge::new(
            run_dir,
            StartOptions {
                avmd,
                args: Vec::new(),
                timeout: START_TIMEOUT,
            },
        ))
    }

    /// Forwards one request to `avmd`, starting `avmd` first if it is not
    /// running: for what the user asked for (opening the window, a button).
    pub fn call(&self, method: &str, params: Value) -> Result<Value, BridgeError> {
        self.forward(method, params, true)
    }

    /// Forwards one request to a running `avmd` and never starts one: for
    /// refreshes the window makes on its own. Without `avmd` it fails with
    /// [`BridgeError::Connection`].
    pub fn call_existing(&self, method: &str, params: Value) -> Result<Value, BridgeError> {
        self.forward(method, params, false)
    }

    fn forward(&self, method: &str, params: Value, start: bool) -> Result<Value, BridgeError> {
        if !is_allowed(method) {
            return Err(BridgeError::NotAllowed {
                method: method.to_string(),
            });
        }
        if LONG_METHODS.contains(&method) {
            let mut client = self.connect(start)?;
            return Self::call_on(&mut client, method, params).map_err(Into::into);
        }
        // A poisoned lock only means an earlier call panicked; the cached
        // connection is dropped below if it was the cause.
        let mut slot = self.client.lock().unwrap_or_else(|e| e.into_inner());
        if !slot.as_mut().is_some_and(Client::is_alive) {
            *slot = Some(self.connect(start)?);
        }
        let client = slot.as_mut().expect("connected above");
        match Self::call_on(client, method, params) {
            Ok(value) => Ok(value),
            Err(e @ ClientError::Rpc(_)) => Err(e.into()),
            Err(e) => {
                // The connection is unusable; the next call connects again.
                *slot = None;
                Err(e.into())
            }
        }
    }

    /// Forwards a streaming request on a connection of its own and hands
    /// each notification's method and params to `on`, until `avmd` answers.
    /// Once `cancelled` is set nothing more is handed on, and the connection
    /// is closed at the next notification: that ends a `test.watch` (the
    /// run goes on) and cancels a `runtime.install`, which sends progress
    /// at least twice a second.
    pub fn stream(
        &self,
        method: &str,
        params: Value,
        cancelled: &AtomicBool,
        on: &mut dyn FnMut(&str, Value),
    ) -> Result<Value, BridgeError> {
        if !STREAM_METHODS.contains(&method) {
            return Err(BridgeError::NotAllowed {
                method: method.to_string(),
            });
        }
        let mut client = self.connect(true)?;
        client
            .call_streaming_while(method, params, STREAM_QUIET, &mut |n| {
                if cancelled.load(Ordering::SeqCst) {
                    return false;
                }
                on(&n.method, n.params);
                true
            })
            .map_err(Into::into)
    }

    /// A new connection to an `avmd` that is started on `data_dir` if none
    /// is running: the one the user has worked with may not be where this
    /// window's environment points.
    pub(crate) fn connect_on(&self, data_dir: Option<&str>) -> Result<Client, BridgeError> {
        let mut start = self.start.clone();
        if let Some(dir) = data_dir {
            start.args.extend(["--data-dir".into(), dir.into()]);
        }
        Ok(connect_or_start(&self.run_dir, ClientKind::Desktop, &start)?.0)
    }

    /// A new connection; with `start`, `avmd` is started if it is not
    /// running.
    fn connect(&self, start: bool) -> Result<Client, BridgeError> {
        Ok(if start {
            connect_or_start(&self.run_dir, ClientKind::Desktop, &self.start)?.0
        } else {
            Client::connect(&self.run_dir, ClientKind::Desktop)?
        })
    }

    fn call_on(client: &mut Client, method: &str, params: Value) -> Result<Value, ClientError> {
        match timeout_of(method) {
            Some(timeout) => client.call_with_timeout(method, params, timeout),
            None => client.call(method, params),
        }
    }
}

/// How long the bridge waits for `method`: what `avm` waits, so a slow
/// operation (`doctor` on a cold runtime) does not fail only in the window.
fn timeout_of(method: &str) -> Option<Duration> {
    call_timeout(method)
}

#[cfg(test)]
mod tests {
    use super::*;
    use avm_ipc::{ClientError, RpcError};
    use serde_json::json;
    use std::io;

    #[test]
    fn dashboard_and_vm_manager_methods_are_allowed() {
        for m in [
            "vm.list",
            "test.runs",
            "vm.show",
            "vm.edit",
            "vm.delete",
            "vm.start",
            "vm.pause",
            "vm.resume",
            "vm.shutdown",
            "vm.force_stop",
            "vm.logs",
            "disk.list",
            "disk.create",
            "disk.attach",
            "disk.detach",
            "disk.resize",
            "media.list",
            "vm.attach_media",
            "vm.detach_media",
            "vm.create",
            "vm.create_from_template",
            "vm.import",
            "media.add",
            "template.list",
            "template.show",
            "template.create",
            "template.delete",
            "mcp.status",
            "mcp.enable",
            "mcp.disable",
            "mcp.allow",
            "mcp.disallow",
            "audit.list",
            "settings.list",
            "settings.set",
            "settings.reset",
            "storage.usage",
            "disk.delete",
            "media.remove",
            "runtime.list",
            "runtime.verify",
            "runtime.select",
            "runtime.rollback",
            "guest.set_password",
            "support.report",
        ] {
            assert!(is_allowed(m), "{m}");
        }
        // Not used by any view: `vm.wait_ready` would hold a connection for
        // minutes; guest commands and transfers are for the CLI and agents.
        for m in ["vm.wait_ready", "guest.exec", "guest.upload", "test.report"] {
            assert!(!is_allowed(m), "{m}");
        }
    }

    #[test]
    fn doctor_waits_as_long_as_in_the_cli() {
        // A cold runtime: verification and the WHPX probe took over 30 s on
        // a Windows laptop right after boot (avm-ipc `call_timeout`).
        assert_eq!(timeout_of("doctor"), Some(Duration::from_secs(300)));
        assert_eq!(timeout_of("version"), None);
    }

    #[test]
    fn allowlist_matches_names_exactly() {
        assert!(is_allowed("version") && is_allowed("doctor"));
        for m in ["guest.exec", "", "version ", "Doctor", "vm.*", "vm."] {
            assert!(!is_allowed(m), "{m:?}");
        }
    }

    #[test]
    fn rpc_errors_keep_code_message_and_data() {
        let e: BridgeError = ClientError::Rpc(RpcError {
            code: -32014,
            message: "no".into(),
            data: Some(json!({"x": 1})),
        })
        .into();
        assert_eq!(
            e,
            BridgeError::Rpc {
                code: -32014,
                message: "no".into(),
                data: Some(json!({"x": 1}))
            }
        );
        assert_eq!(serde_json::to_value(&e).unwrap()["kind"], "rpc");
    }

    #[test]
    fn transport_errors_become_connection_errors() {
        let e: BridgeError = ClientError::NotRunning(io::ErrorKind::NotFound.into()).into();
        assert!(matches!(e, BridgeError::Connection { .. }), "{e:?}");
        let e: BridgeError = ClientError::Start("/x/avmd: not found".into()).into();
        assert_eq!(
            e,
            BridgeError::Start {
                message: "cannot start avmd: /x/avmd: not found".into()
            }
        );
    }
}
