// SPDX-License-Identifier: Apache-2.0

//! Opening a run's directory in the system's file manager (`PHASE5_PLAN.md`
//! slice 6). The window names a run, not a path: the directory comes from
//! `avmd`'s own `test.show`, so the command cannot open anything else. No
//! opener plugin: one file-manager process with the path as its argument.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::json;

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

/// Opens the directory of `run` (its logs, artifacts and reports).
#[tauri::command]
pub(crate) async fn open_run_folder(
    bridge: tauri::State<'_, BridgeState>,
    run: String,
) -> Result<(), BridgeError> {
    let bridge = bridge.0.clone()?;
    let view = tauri::async_runtime::spawn_blocking(move || {
        bridge.call("test.show", json!({ "run": run }))
    })
    .await
    .map_err(|e| BridgeError::Connection {
        message: format!("the call to avmd ended unexpectedly: {e}"),
    })??;
    let dir = view["dir"]
        .as_str()
        .map(PathBuf::from)
        .filter(|d| d.is_dir())
        .ok_or_else(|| BridgeError::Connection {
            message: "the run's directory does not exist (any more)".into(),
        })?;
    // Explorer exits with 1 even when it opened the folder: only a failure
    // to start counts.
    let mut child = file_manager(&dir)
        .spawn()
        .map_err(|e| BridgeError::Connection {
            message: format!("cannot start the file manager for {}: {e}", dir.display()),
        })?;
    // Reap it, so no zombie stays behind on Linux.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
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
}
