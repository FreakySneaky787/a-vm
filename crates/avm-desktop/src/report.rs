// SPDX-License-Identifier: Apache-2.0

//! The problem report in the window (ADR-0036): the text from `avmd`, or
//! the reduced one when `avmd` gives no answer; saving it; opening the bug
//! form in the browser; and the window's last crash, which it keeps for the
//! next report because its own output goes nowhere.

use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use avm_domain::report::{MAX_REPORT_CHARS, utc};
use avm_ipc::{RunDir, report as parts};
use serde::Serialize;
use serde_json::json;

use crate::app::{BridgeState, describe};
use crate::bridge::{Bridge, BridgeError};

/// The bug form of the public repository. The address is fixed: nothing of
/// the report goes into it.
pub const BUG_FORM: &str =
    "https://github.com/FreakySneaky787/a-vm/issues/new?template=bug_report.yml";
/// Most characters kept of a crash.
const MAX_CRASH_CHARS: usize = 8_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReportView {
    pub text: String,
    /// `false`: `avmd` gave no answer, and the text has the reason.
    pub complete: bool,
}

/// Whether the window makes the report itself after this error (the
/// bridge's side of [`parts::without_answer`]).
fn without_answer(e: &BridgeError) -> bool {
    match e {
        BridgeError::Rpc { code, .. } => !parts::is_for_the_user(*code),
        BridgeError::Connection { .. } | BridgeError::Start { .. } => true,
        BridgeError::NotAllowed { .. } => false,
    }
}

/// The report from `avmd` through `bridge`, or the reduced one.
pub fn make(
    bridge: Result<&Bridge, &BridgeError>,
    params: serde_json::Value,
    versions: &[String],
) -> Result<ReportView, BridgeError> {
    let answer = match bridge {
        Ok(bridge) => bridge.call(parts::METHOD, params),
        Err(e) => Err(e.clone()),
    };
    let (text, complete) = match answer {
        Ok(result) => (result["text"].as_str().unwrap_or_default().to_owned(), true),
        Err(e) if without_answer(&e) => {
            let run_dir = bridge.ok().map(Bridge::run_dir);
            (parts::reduced(run_dir, &describe(&e)), false)
        }
        Err(e) => return Err(e),
    };
    Ok(ReportView {
        text: parts::with_versions(versions, &text),
        complete,
    })
}

#[tauri::command]
pub(crate) async fn problem_report(
    bridge: tauri::State<'_, BridgeState>,
    vm: Option<String>,
    template: Option<String>,
    guest_output: bool,
) -> Result<ReportView, BridgeError> {
    let bridge = bridge.0.clone();
    let web_view = tauri::webview_version().unwrap_or_else(|e| format!("unknown ({e})"));
    let versions = [
        format!("avm-desktop {}", env!("CARGO_PKG_VERSION")),
        format!("web view {web_view}"),
    ];
    tauri::async_runtime::spawn_blocking(move || {
        make(
            bridge.as_deref(),
            json!({ "vm": vm, "template": template, "guest_output": guest_output }),
            &versions,
        )
    })
    .await
    .map_err(|e| BridgeError::Connection {
        message: format!("the report ended unexpectedly: {e}"),
    })?
}

/// Writes the report to a `.txt` file the user picked in the save dialog,
/// which asked before replacing one.
pub fn save(path: &Path, text: &str) -> Result<(), String> {
    let is_txt = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("txt"));
    if !is_txt {
        return Err("a report is saved as a .txt file".into());
    }
    if text.chars().count() > 2 * MAX_REPORT_CHARS {
        return Err("the text is longer than a report can be".into());
    }
    std::fs::write(path, text).map_err(|e| format!("{}: {e}", path.display()))
}

#[tauri::command]
pub(crate) async fn save_report(path: String, text: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || save(Path::new(&path), &text))
        .await
        .map_err(|e| e.to_string())?
}

/// The command that opens `url` in the user's browser.
fn browser(url: &str) -> std::io::Result<Command> {
    #[cfg(windows)]
    {
        let system = avm_domain::host_resources::system_dir()?;
        let mut cmd = Command::new(system.join("rundll32.exe"));
        cmd.args(["url.dll,FileProtocolHandler", url]);
        Ok(cmd)
    }
    #[cfg(not(windows))]
    {
        let mut cmd = Command::new("xdg-open");
        cmd.arg(url);
        Ok(cmd)
    }
}

#[tauri::command]
pub(crate) fn open_bug_form() -> Result<(), String> {
    open_in_browser(BUG_FORM)
}

/// Opens one of A-VM's own addresses, never one that came from outside.
pub(crate) fn open_in_browser(url: &str) -> Result<(), String> {
    let mut child = browser(url)
        .and_then(|mut cmd| cmd.spawn())
        .map_err(|e| format!("cannot open the browser: {e}; the page is {url}"))?;
    // Reap it, so no zombie stays behind on Linux.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Keeps `what` as the window's last crash, in place of an older one.
pub fn write_crash(run_dir: &RunDir, what: &str) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(0));
    let what: String = what.chars().take(MAX_CRASH_CHARS).collect();
    let text = format!(
        "avm-desktop {}, {} UTC\n{what}\n",
        env!("CARGO_PKG_VERSION"),
        utc(now)
    );
    // There is nobody to tell when this fails.
    let _ = run_dir
        .prepare()
        .and_then(|()| std::fs::write(run_dir.root().join(parts::CRASH_LOG), text));
}

/// Writes every panic of this process to the crash file as well.
pub fn keep_panics() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        previous(info);
        if let Ok(run_dir) = RunDir::from_env() {
            write_crash(&run_dir, &info.to_string());
        }
    }));
}

/// The page failed to draw and is blank: React's error and where it was.
#[tauri::command]
pub(crate) fn note_crash(message: String) {
    if let Ok(run_dir) = RunDir::from_env() {
        write_crash(&run_dir, &message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use avm_ipc::StartOptions;
    use avm_ipc::protocol::codes;
    use std::time::Duration;

    struct Scratch(std::path::PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Scratch {
            let dir = std::env::temp_dir().join(format!("avm-dr-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Scratch(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn without_avmd_there_is_a_reduced_report_with_the_last_crash() {
        let dir = Scratch::new("red");
        let run_dir = RunDir::new(dir.0.join("run")).unwrap();
        write_crash(&run_dir, "an older one");
        write_crash(&run_dir, "panicked at view.rs:7");
        let bridge = Bridge::new(
            run_dir,
            StartOptions {
                avmd: dir.0.join("no-avmd"),
                args: Vec::new(),
                timeout: Duration::from_secs(1),
            },
        );
        let versions = ["avm-desktop 1".to_owned()];
        let report = make(Ok(&bridge), json!({}), &versions).unwrap();
        assert!(!report.complete);
        let text = report.text;
        assert!(
            text.starts_with("A-VM problem report\n  avm-desktop 1\n"),
            "{text}"
        );
        assert!(text.contains("no-avmd"), "{text}");
        assert!(text.contains("panicked at view.rs:7"), "{text}");
        assert!(!text.contains("an older one"), "{text}");

        let e = BridgeError::Start {
            message: "no runtime directory".into(),
        };
        let report = make(Err(&e), json!({}), &versions).unwrap();
        assert!(!report.complete && report.text.contains("no runtime directory"));
    }

    #[test]
    fn what_avmd_refuses_is_for_the_user() {
        let rpc = |code| BridgeError::Rpc {
            code,
            message: "x".into(),
            data: None,
        };
        assert!(without_answer(&rpc(codes::METHOD_NOT_FOUND)));
        assert!(!without_answer(&rpc(codes::NOT_FOUND)));
    }

    #[test]
    fn a_report_is_saved_as_text_only() {
        let dir = Scratch::new("save");
        let file = dir.0.join("a.TXT");
        save(&file, "report").unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "report");
        for name in ["a.bat", "a"] {
            assert!(save(&dir.0.join(name), "report").is_err(), "{name}");
            assert!(!dir.0.join(name).exists());
        }
        assert!(save(&file, &"x".repeat(2 * MAX_REPORT_CHARS + 1)).is_err());
    }

    #[test]
    fn the_browser_gets_the_fixed_address() {
        let cmd = browser(BUG_FORM).unwrap();
        assert_eq!(cmd.get_args().last().unwrap(), BUG_FORM);
        // A shell would read these; none is involved, and none is needed.
        assert!(!BUG_FORM.contains(['&', ' ', '"', '\'']));
    }
}
