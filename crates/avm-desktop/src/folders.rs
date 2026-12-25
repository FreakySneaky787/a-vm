// SPDX-License-Identifier: Apache-2.0

//! Opening a run's directory in the system's file manager (`PHASE5_PLAN.md`
//! slice 6), and its HTML report in the browser (ADR-0040). The window
//! names a run, not a path: the directory comes from
//! `avmd`'s own `test.show`, so the command cannot open anything else. No
//! opener plugin: one file-manager process with the path as its argument.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

use crate::app::BridgeState;
use crate::bridge::BridgeError;

/// The file manager command for `dir` on this host.
pub fn file_manager(dir: &Path) -> Command {
    let program = if cfg!(windows) {
        "explorer.exe"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let mut cmd = Command::new(program);
    cmd.arg(dir);
    cmd
}

/// The HTML report (ADR-0040) in a run as `test.show` gave it: only the
/// file of that name in the run's own directory.
fn report_of(view: &Value) -> Option<PathBuf> {
    let report = Path::new(view["dir"].as_str()?).join("report.html");
    (view["html"].as_str().map(Path::new) == Some(&report) && report.is_file()).then_some(report)
}

/// Asks `avmd` for `run`.
async fn show_run(
    bridge: tauri::State<'_, BridgeState>,
    run: String,
) -> Result<Value, BridgeError> {
    let bridge = bridge.0.clone()?;
    tauri::async_runtime::spawn_blocking(move || bridge.call("test.show", json!({ "run": run })))
        .await
        .map_err(|e| BridgeError::Connection {
            message: format!("the call to avmd ended unexpectedly: {e}"),
        })?
}

/// Opens `path` as a double click in the file manager would.
fn open(path: &Path) -> Result<(), BridgeError> {
    // Explorer exits with 1 even when it opened the path: only a failure
    // to start counts.
    let mut child = file_manager(path)
        .spawn()
        .map_err(|e| BridgeError::Connection {
            message: format!("cannot open {}: {e}", path.display()),
        })?;
    // Reap it, so no zombie stays behind on Linux.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Opens the directory of `run` (its logs, artifacts and reports).
#[tauri::command]
pub(crate) async fn open_run_folder(
    bridge: tauri::State<'_, BridgeState>,
    run: String,
) -> Result<(), BridgeError> {
    let view = show_run(bridge, run).await?;
    let dir = view["dir"]
        .as_str()
        .map(PathBuf::from)
        .filter(|d| d.is_dir())
        .ok_or_else(|| BridgeError::Connection {
            message: "the run's directory does not exist (any more)".into(),
        })?;
    open(&dir)
}

/// Opens the HTML report of `run` in the browser.
#[tauri::command]
pub(crate) async fn open_run_report(
    bridge: tauri::State<'_, BridgeState>,
    run: String,
) -> Result<(), BridgeError> {
    let view = show_run(bridge, run).await?;
    let report = report_of(&view).ok_or_else(|| BridgeError::Connection {
        message: "the run's report does not exist (any more)".into(),
    })?;
    open(&report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_directory_is_one_argument() {
        let dir = Path::new("C:/data/runs/ab cd; rm -rf ~");
        let cmd = file_manager(dir);
        let args: Vec<_> = cmd.get_args().collect();
        assert_eq!(args, vec![dir.as_os_str()]);
    }

    #[test]
    fn only_a_run_s_own_report_is_opened() {
        let dir = std::env::temp_dir().join(format!("avm-dsk-rep-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let view = |html: &Path| json!({ "dir": dir, "html": html });
        let report = dir.join("report.html");
        // Not there yet, or a run of an older avmd.
        assert_eq!(report_of(&view(&report)), None);
        assert_eq!(report_of(&json!({ "dir": dir })), None);
        std::fs::write(&report, "<html>").unwrap();
        assert_eq!(report_of(&view(&report)), Some(report.clone()));
        // Whatever else an answer names is not started.
        let other = dir.join("report.exe");
        std::fs::write(&other, "MZ").unwrap();
        assert_eq!(report_of(&view(&other)), None);
        assert_eq!(
            report_of(&json!({ "dir": dir.join("x"), "html": report })),
            None
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
