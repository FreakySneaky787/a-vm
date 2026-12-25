// SPDX-License-Identifier: Apache-2.0

//! The Tauri application: one window, the `avmd_call` and `avmd_link`
//! commands, and the events connection (`PHASE5_PLAN.md` D2). The commands
//! only forward to the [`Bridge`] and report the [`Link`].

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, RunEvent};

use crate::bridge::{Bridge, BridgeError};
use crate::events::{EventSink, Link, Timing, pump};

/// Tauri event with the [`Link`] whenever it changes.
const LINK_EVENT: &str = "avmd-link";
/// Tauri event with avmd's `VmEvent`, unchanged.
const VM_EVENT: &str = "vm-state-changed";
/// How the events connection retries: a lost link every 2 s; at the start,
/// quietly for up to 10 s while the window starts `avmd` (`Timing::grace`).
const TIMING: Timing = Timing {
    retry: Duration::from_secs(2),
    grace: Duration::from_secs(10),
};

/// The last link state, for a window that starts listening late.
#[derive(Default)]
struct LinkState(Arc<Mutex<Option<Link>>>);

/// Hands the pump's reports to the window.
struct WindowSink {
    app: AppHandle,
    last: Arc<Mutex<Option<Link>>>,
}

impl EventSink for WindowSink {
    fn link(&self, link: &Link) {
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Some(link.clone());
        let _ = self.app.emit(LINK_EVENT, link);
    }

    fn vm_event(&self, params: Value) {
        let _ = self.app.emit(VM_EVENT, params);
    }
}

/// The last known link to `avmd`; `None` before the first attempt ended.
#[tauri::command]
fn avmd_link(state: tauri::State<'_, LinkState>) -> Option<Link> {
    state.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The bridge, or why it could not be set up (for example no runtime
/// directory). The window opens either way; every call then reports that
/// error, so the window can show it.
pub(crate) struct BridgeState(pub(crate) Result<Arc<Bridge>, BridgeError>);

/// Forwards one request to `avmd`, off the main thread: a call can take
/// seconds (`doctor` on a cold runtime), and the window must stay live.
#[tauri::command]
async fn avmd_call(
    state: tauri::State<'_, BridgeState>,
    method: String,
    params: Value,
    start: Option<bool>,
) -> Result<Value, BridgeError> {
    let bridge = state.0.clone()?;
    tauri::async_runtime::spawn_blocking(move || {
        if start.unwrap_or(true) {
            bridge.call(&method, params)
        } else {
            bridge.call_existing(&method, params)
        }
    })
    .await
    .map_err(|e| BridgeError::Connection {
        message: format!("the call to avmd ended unexpectedly: {e}"),
    })?
}

/// Tauri event of every stream: `{id, kind: "notification", method,
/// params}` for each notification, then `{id, kind: "done", result}` or
/// `{id, kind: "error", error}`.
const STREAM_EVENT: &str = "avmd-stream";

/// The streams that are still forwarding, by id, with their stop flag.
#[derive(Default)]
struct Streams {
    next: AtomicU64,
    running: Mutex<HashMap<u64, Arc<AtomicBool>>>,
}

/// Starts a stream (`PHASE5_PLAN.md` D2) and returns its id at once; its
/// notifications and its end arrive as [`STREAM_EVENT`]s.
#[tauri::command]
fn avmd_stream(
    app: AppHandle,
    bridge: tauri::State<'_, BridgeState>,
    streams: tauri::State<'_, Arc<Streams>>,
    method: String,
    params: Value,
) -> Result<u64, BridgeError> {
    let bridge = bridge.0.clone()?;
    if !crate::bridge::STREAM_METHODS.contains(&method.as_str()) {
        return Err(BridgeError::NotAllowed { method });
    }
    let streams = Arc::clone(&streams);
    let id = streams.next.fetch_add(1, Ordering::SeqCst) + 1;
    let stop = Arc::new(AtomicBool::new(false));
    streams
        .running
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id, stop.clone());
    let spawned = std::thread::Builder::new()
        .name(format!("avmd-stream-{id}"))
        .spawn(move || {
            let outcome = bridge.stream(&method, params, &stop, &mut |m, p| {
                let _ = app.emit(
                    STREAM_EVENT,
                    json!({"id": id, "kind": "notification", "method": m, "params": p}),
                );
            });
            streams
                .running
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            if stop.load(Ordering::SeqCst) {
                return;
            }
            let end = match outcome {
                Ok(result) => json!({"id": id, "kind": "done", "result": result}),
                Err(error) => json!({"id": id, "kind": "error", "error": error}),
            };
            let _ = app.emit(STREAM_EVENT, end);
        });
    if let Err(e) = spawned {
        return Err(BridgeError::Connection {
            message: format!("cannot start the stream: {e}"),
        });
    }
    Ok(id)
}

/// Stops a stream: nothing more arrives for it, not even its end, and its
/// connection closes at `avmd`'s next notification (which cancels a
/// `runtime.install`). Unknown ids (already ended) are fine.
#[tauri::command]
fn avmd_cancel_stream(streams: tauri::State<'_, Arc<Streams>>, id: u64) {
    if let Some(stop) = streams
        .running
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&id)
    {
        stop.store(true, Ordering::SeqCst);
    }
}

/// A bridge error as one line of text, for the link state.
pub(crate) fn describe(e: &BridgeError) -> String {
    match e {
        BridgeError::NotAllowed { method } => format!("method {method} is not allowed"),
        BridgeError::Rpc { message, .. }
        | BridgeError::Connection { message }
        | BridgeError::Start { message } => message.clone(),
    }
}

/// Whether the real frontend (`desktop/dist`) is embedded, rather than the
/// "frontend not built" placeholder.
pub fn frontend_built() -> bool {
    cfg!(frontend_built)
}

/// Runs the application until its window closes.
pub fn run() {
    // build.rs points the context at the placeholder page when the
    // frontend was not built.
    let context = tauri::generate_context!();

    let bridge = Bridge::from_env().map(Arc::new);
    let stop = Arc::new(AtomicBool::new(false));
    let link = LinkState::default();
    let last = link.0.clone();
    let pump_stop = stop.clone();
    let run_dir = bridge
        .as_ref()
        .map(|b| b.run_dir().clone())
        .map_err(describe);

    let app = tauri::Builder::default()
        // The open-file dialog only (capabilities/default.json): the window
        // picks ISOs and images, and hands their paths to avmd.
        .plugin(tauri_plugin_dialog::init())
        .manage(BridgeState(bridge))
        .manage(link)
        .manage(Arc::new(Streams::default()))
        .manage(Arc::new(crate::agents::Plans::default()))
        .invoke_handler(tauri::generate_handler![
            avmd_call,
            avmd_link,
            avmd_stream,
            avmd_cancel_stream,
            crate::console::open_console_window,
            crate::folders::open_run_folder,
            crate::folders::open_run_report,
            crate::older::replace_older_avmd,
            crate::updates::check_for_update,
            crate::updates::open_release_page,
            crate::report::problem_report,
            crate::report::save_report,
            crate::report::open_bug_form,
            crate::report::note_crash,
            crate::suites::read_suite_file,
            crate::suites::write_suite_file,
            crate::agents::agent_setups,
            crate::agents::plan_agent_setup,
            crate::agents::apply_agent_setup
        ])
        .setup(move |app| {
            let sink = WindowSink {
                app: app.handle().clone(),
                last,
            };
            match run_dir {
                Ok(run_dir) => {
                    std::thread::Builder::new()
                        .name("avmd-events".into())
                        .spawn(move || pump(run_dir, sink, pump_stop, TIMING))?;
                }
                // No runtime directory: there is nothing to connect to, and
                // every bridge call reports the same error.
                Err(message) => sink.link(&Link::Disconnected { message }),
            }
            Ok(())
        })
        .build(context)
        .expect("the A-VM window failed");
    app.run(move |_, event| {
        if let RunEvent::Exit = event {
            stop.store(true, Ordering::SeqCst);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn frontend_presence_matches_the_build() {
        let dist = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../desktop/dist/index.html");
        assert_eq!(frontend_built(), dist.exists());
    }
}
