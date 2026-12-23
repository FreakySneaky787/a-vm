// SPDX-License-Identifier: Apache-2.0

//! "End the old avmd": after an upgrade, the `avmd` of the older A-VM runs
//! on while anything uses it, and this window's own connection does. On the
//! user's click it is ended and this build's takes its place. Never while
//! it works on something, and never when it is not older.

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use avm_domain::ClientKind;
use avm_ipc::Client;
use serde_json::{Value, json};

use crate::app::BridgeState;
use crate::bridge::{Bridge, BridgeError};

/// How long an ended process may take to close its connections.
const END_WITHIN: Duration = Duration::from_secs(10);

/// What `avmd` works on, in words; empty when it may end. `version` counts
/// all of it since protocol 1.41, also what the lists do not show:
/// snapshots, clones, imports and other copies. An older one does not tell
/// (the window's question names them).
fn work(version: &Value, vms: &Value, runs: &Value, templates: &Value) -> Vec<String> {
    let in_state = |list: &Value, states: &[&str]| {
        list.as_array().map_or(0, |l| {
            l.iter()
                .filter(|x| x["state"].as_str().is_some_and(|s| states.contains(&s)))
                .count()
        })
    };
    let active = ["starting", "running", "paused", "shutting_down"];
    let mut work = Vec::new();
    let mut add = |n: usize, one: &str, many: &str| match n {
        0 => {}
        1 => work.push(format!("1 {one}")),
        n => work.push(format!("{n} {many}")),
    };
    add(
        in_state(vms, &active),
        "virtual machine",
        "virtual machines",
    );
    add(
        in_state(runs, &["queued", "running"]),
        "test run",
        "test runs",
    );
    add(
        in_state(templates, &["building"]),
        "template build",
        "template builds",
    );
    if work.is_empty() && version["active"].as_u64().is_some_and(|n| n > 0) {
        work.push("a snapshot, a clone, an import or another copy".into());
    }
    work
}

/// Ends the process `pid`, without the processes it started.
fn end_process(pid: u32) -> std::io::Result<()> {
    #[cfg(windows)]
    let mut command = {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut c = Command::new(avm_domain::host_resources::system_dir()?.join("taskkill.exe"));
        c.args(["/F", "/PID", &pid.to_string()])
            .creation_flags(CREATE_NO_WINDOW);
        c
    };
    #[cfg(not(windows))]
    let mut command = {
        let mut c = Command::new("kill");
        c.args(["-TERM", &pid.to_string()]);
        c
    };
    let out = command.stdin(Stdio::null()).output()?;
    if out.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&out.stderr).trim().to_owned();
    Err(std::io::Error::other(said))
}

impl Bridge {
    /// Ends an older `avmd` and starts this build's. An `avmd` that is not
    /// older, or none at all, is no failure: then this build's is there
    /// afterwards, too.
    pub fn replace_older_avmd(&self) -> Result<(), BridgeError> {
        let mut data_dir = None;
        if let Ok(mut old) = Client::connect(self.run_dir(), ClientKind::Desktop)
            && let Some(version) = old.older_avmd().map(str::to_owned)
        {
            data_dir = Some(self.end(&mut old, &version)?);
        }
        // The ended process may hold its lock a moment longer than its
        // connections; the new one then gives up, and the next try is it.
        let new = self
            .connect_on(data_dir.as_deref())
            .or_else(|_| self.connect_on(data_dir.as_deref()))?;
        match new.older_avmd() {
            None => Ok(()),
            Some(version) => Err(BridgeError::Start {
                message: format!(
                    "avmd {version} was started again, probably by a coding agent or a window of \
                     the older A-VM; close it and try again"
                ),
            }),
        }
    }

    /// Ends `old` and returns the data directory it worked on.
    fn end(&self, old: &mut Client, version: &str) -> Result<String, BridgeError> {
        let refused = |message: String| BridgeError::Start { message };
        let about = old.call("version", json!({}))?;
        let Some(data_dir) = about["data_dir"].as_str().map(str::to_owned) else {
            return Err(refused(format!(
                "avmd {version} does not say where its data is"
            )));
        };
        // Twice: an agent may have started something while the first round
        // read the lists.
        for _ in 0..2 {
            let about = old.call("version", json!({}))?;
            let vms = old.call("vm.list", json!({"all": true}))?;
            let runs = old.call("test.runs", json!({"limit": 1000}))?;
            let templates = old.call("template.list", json!({}))?;
            let work = work(&about, &vms, &runs, &templates);
            if !work.is_empty() {
                return Err(refused(format!(
                    "avmd {version} is still busy: {}. Stop it or let it end, then try again.",
                    work.join(", ")
                )));
            }
        }
        // The process that answers on this connection, which only the
        // user's own avmd can (its token). It still stands, so the id
        // cannot belong to another process yet.
        let pid = old.server().pid;
        if pid == 0 || pid == std::process::id() || !old.is_alive() {
            return Err(refused(format!("avmd {version} cannot be identified")));
        }
        end_process(pid)
            .map_err(|e| refused(format!("cannot end avmd {version} (process {pid}): {e}")))?;
        let deadline = Instant::now() + END_WITHIN;
        while old.is_alive() {
            if Instant::now() >= deadline {
                return Err(refused(format!(
                    "avmd {version} (process {pid}) did not end"
                )));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(data_dir)
    }
}

/// Ends the older `avmd` and starts this build's (the banner's button).
#[tauri::command]
pub(crate) async fn replace_older_avmd(
    state: tauri::State<'_, BridgeState>,
) -> Result<(), BridgeError> {
    let bridge = state.0.clone()?;
    tauri::async_runtime::spawn_blocking(move || bridge.replace_older_avmd())
        .await
        .map_err(|e| BridgeError::Start {
            message: e.to_string(),
        })?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_idle_avmd_has_no_work() {
        let done = json!([{"state": "stopped"}, {"state": "crashed"}, {"state": "passed"},
                          {"state": "ready"}, {"state": "failed"}]);
        for version in [json!({}), json!({"active": 0})] {
            assert_eq!(work(&version, &done, &done, &done), Vec::<String>::new());
        }
    }

    #[test]
    fn all_kinds_of_work_are_named() {
        let vms = json!([{"state": "running"}, {"state": "paused"}, {"state": "stopped"}]);
        let runs = json!([{"state": "queued"}, {"state": "error"}]);
        let templates = json!([{"state": "building"}]);
        assert_eq!(
            work(&json!({"active": 4}), &vms, &runs, &templates),
            ["2 virtual machines", "1 test run", "1 template build"]
        );
        let none = json!([]);
        assert_eq!(
            work(&json!({"active": 1}), &none, &none, &none),
            ["a snapshot, a clone, an import or another copy"]
        );
    }
}
