// SPDX-License-Identifier: Apache-2.0

//! Helpers shared by the bridge and events tests.
#![allow(dead_code)]

use std::net::Shutdown;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use avm_ipc::server::{Handler, Notifier, ServerIdentity, Session, serve_connection};
use avm_ipc::transport::{Listener, Stream};
use avm_ipc::{RpcError, RunDir, StartOptions, Token};
use serde_json::{Value, json};

/// A scratch directory under the temp dir, short because AF_UNIX socket
/// paths below it are limited to 100 bytes.
/// It is removed when the returned guard is dropped (at the end of the
/// test, also when it fails).
pub fn scratch(tag: &str) -> Scratch {
    let root = std::env::temp_dir().join(format!("adb{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    Scratch(root)
}

/// A scratch directory that removes itself; derefs to its path.
pub struct Scratch(PathBuf);

impl std::ops::Deref for Scratch {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // Best effort: a socket a test server still holds may keep a file.
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Start options that can never start anything: the tests start their
/// servers themselves.
pub fn no_start(root: &Path) -> StartOptions {
    StartOptions {
        avmd: root.join("missing").join("avmd"),
        args: Vec::new(),
        timeout: Duration::from_secs(2),
    }
}

/// A stand-in `avmd` that answers `version` with its own pid and lets the
/// test cut its connections, as if the process had died.
pub struct FakeAvmd {
    streams: Arc<Mutex<Vec<Stream>>>,
    queued: Arc<Mutex<Vec<Value>>>,
    alive: Arc<AtomicBool>,
}

struct FakeHandler {
    pid: u32,
    queued: Arc<Mutex<Vec<Value>>>,
}

impl Handler for FakeHandler {
    fn handle(
        &self,
        _session: &Session,
        notifier: &Notifier,
        method: &str,
        _params: Value,
    ) -> Result<Value, RpcError> {
        match method {
            "version" => Ok(json!({"server": "avmd", "protocol": "1.28", "pid": self.pid})),
            // A long call, like hashing a large ISO.
            "media.add" => {
                std::thread::sleep(Duration::from_millis(1500));
                Ok(json!({"id": "m1"}))
            }
            // A run with three events, 100 ms apart, then its final view.
            "test.watch" => {
                for i in 0..3 {
                    std::thread::sleep(Duration::from_millis(100));
                    let _ = notifier.notify("test.event", json!({"event": "output", "n": i}));
                }
                Ok(json!({"id": "r1", "state": "passed"}))
            }
            "events.subscribe" => {
                // After the response, as avmd's own events thread does.
                let notifier = notifier.clone();
                let queued = self.queued.lock().unwrap().clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(50));
                    for params in queued {
                        let _ = notifier.notify("vm.state_changed", params);
                    }
                });
                Ok(json!({"subscribed": true}))
            }
            _ => Err(RpcError::new(-32601, "unknown method")),
        }
    }
}

impl FakeAvmd {
    pub fn start(run_dir: &RunDir, pid: u32) -> FakeAvmd {
        run_dir.prepare().unwrap();
        let _ = std::fs::remove_file(run_dir.socket());
        let token = Token::generate().unwrap();
        token.write_file(&run_dir.token()).unwrap();
        let listener = Listener::bind(&run_dir.socket()).unwrap();
        let streams = Arc::new(Mutex::new(Vec::new()));
        let kept = streams.clone();
        let alive = Arc::new(AtomicBool::new(true));
        let accepting = alive.clone();
        let queued = Arc::new(Mutex::new(Vec::new()));
        let shared = queued.clone();
        std::thread::spawn(move || {
            let identity = ServerIdentity {
                server_version: env!("CARGO_PKG_VERSION").into(),
                pid,
            };
            for id in 1.. {
                let Ok(stream) = listener.accept() else {
                    return;
                };
                // A killed avmd accepts nothing: a client that reached its
                // old socket must not count as connected.
                if !accepting.load(Ordering::SeqCst) {
                    return;
                }
                kept.lock().unwrap().push(stream.try_clone().unwrap());
                let (token, identity) = (token.clone(), identity.clone());
                let handler = FakeHandler {
                    pid,
                    queued: shared.clone(),
                };
                std::thread::spawn(move || {
                    serve_connection(stream, &token, &identity, id, &handler)
                });
            }
        });
        FakeAvmd {
            streams,
            queued,
            alive,
        }
    }

    /// Queues a `vm.state_changed` notification that every later
    /// `events.subscribe` receives right after its response.
    pub fn notify_after_subscribe(&self, params: Value) {
        self.queued.lock().unwrap().push(params);
    }

    /// Ends every connection, as a killed `avmd` would.
    pub fn kill(&self) {
        self.alive.store(false, Ordering::SeqCst);
        for s in self.streams.lock().unwrap().drain(..) {
            let _ = s.shutdown(Shutdown::Both);
        }
    }
}
