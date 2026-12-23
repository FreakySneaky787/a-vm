// SPDX-License-Identifier: Apache-2.0

//! The notice of a new A-VM (ADR-0037): asks GitHub for the public
//! releases and names the newest one if it is newer than this build. The
//! window calls it only after the user agreed, or on "Check now". Nothing
//! about the user, this computer or this build goes into the request.

use std::cmp::Ordering;
use std::path::Path;
use std::process::{Command, Stdio};

use avm_ipc::release_order;
use serde::{Deserialize, Serialize};

/// The public releases, newest first. Not `releases/latest`: that leaves out
/// pre-releases, and every alpha is one.
const RELEASES: &str = "https://api.github.com/repos/FreakySneaky787/a-vm/releases?per_page=20";
/// The page of one release; its version follows.
const RELEASE_PAGE: &str = "https://github.com/FreakySneaky787/a-vm/releases/tag/v";
/// Tests: read the releases from this file and ask nobody.
const RELEASES_FILE_ENV: &str = "AVM_RELEASES_FILE";
const MAX_VERSION_CHARS: usize = 40;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpdateCheck {
    /// This build's version.
    pub current: String,
    /// The newest release, if it is newer.
    pub newest: Option<String>,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
}

/// Whether `v` is `1.2.3` or `1.2.3-alpha.4`: the only text of the answer
/// that is shown, and that becomes part of an address.
fn is_version(v: &str) -> bool {
    let (core, pre) = match v.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (v, None),
    };
    let word = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric());
    v.len() <= MAX_VERSION_CHARS
        && core.split('.').count() == 3
        && core
            .split('.')
            .all(|n| n.parse::<u64>().is_ok() && n.bytes().all(|b| b.is_ascii_digit()))
        && pre.is_none_or(|p| p.split('.').all(word))
}

/// The newest release in GitHub's answer that is newer than `current`.
/// Pre-releases count only for someone who runs one. An answer without any
/// release of A-VM's says nothing, so it is an error and not "up to date".
fn newest(answer: &[u8], current: &str) -> Result<Option<String>, String> {
    let releases: Vec<Release> = serde_json::from_slice(answer)
        .map_err(|e| format!("GitHub's answer was not understood: {e}"))?;
    let known: Vec<(&str, bool)> = releases
        .iter()
        .filter(|r| !r.draft)
        .filter_map(|r| Some((r.tag_name.strip_prefix('v')?, r.prerelease)))
        .filter(|(v, _)| is_version(v))
        .collect();
    if known.is_empty() {
        return Err("GitHub's answer names no version of A-VM".into());
    }
    let on_pre_release = current.contains('-');
    Ok(known
        .iter()
        .filter(|(v, pre)| on_pre_release || !(*pre || v.contains('-')))
        .map(|(v, _)| *v)
        .filter(|v| release_order(v, current) == Ordering::Greater)
        .max_by(|a, b| release_order(a, b))
        .map(str::to_owned))
}

/// Asks GitHub with the system's `curl`, which honours the user's proxy
/// variables: no `.curlrc` (`-q` must come first), HTTPS only, no redirects.
fn ask_github() -> Result<Vec<u8>, String> {
    #[cfg(windows)]
    let mut command = {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let system = avm_domain::host_resources::system_dir().map_err(|e| e.to_string())?;
        let mut c = Command::new(system.join("curl.exe"));
        c.creation_flags(CREATE_NO_WINDOW);
        c
    };
    #[cfg(not(windows))]
    let mut command = Command::new("curl");
    let out = command
        .args(["-q", "--silent", "--show-error", "--fail"])
        .args(["--proto", "=https", "--tlsv1.2"])
        .args(["--connect-timeout", "10", "--max-time", "20"])
        .args(["--max-filesize", "4194304"])
        .args(["--user-agent", "A-VM"])
        .args(["--header", "Accept: application/vnd.github+json"])
        .arg(RELEASES)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot start curl: {e}"))?;
    if out.status.success() {
        return Ok(out.stdout);
    }
    let said = String::from_utf8_lossy(&out.stderr);
    Err(format!("GitHub gave no answer: {}", said.trim()))
}

fn check(releases_file: Option<&Path>, current: &str) -> Result<UpdateCheck, String> {
    let answer = match releases_file {
        Some(file) => std::fs::read(file).map_err(|e| format!("{}: {e}", file.display()))?,
        None => ask_github()?,
    };
    Ok(UpdateCheck {
        current: current.to_owned(),
        newest: newest(&answer, current)?,
    })
}

#[tauri::command]
pub(crate) async fn check_for_update() -> Result<UpdateCheck, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let file = std::env::var_os(RELEASES_FILE_ENV);
        check(file.as_ref().map(Path::new), env!("CARGO_PKG_VERSION"))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The address of a release's page.
fn page(version: &str) -> Result<String, String> {
    if !is_version(version) {
        return Err(format!("{version:?} is not a version"));
    }
    Ok(format!("{RELEASE_PAGE}{version}"))
}

/// Opens the page of a release in the user's browser.
#[tauri::command]
pub(crate) fn open_release_page(version: &str) -> Result<(), String> {
    crate::report::open_in_browser(&page(version)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(releases: &[(&str, bool, bool)]) -> Vec<u8> {
        let list: Vec<_> = releases
            .iter()
            .map(|(tag, draft, prerelease)| {
                serde_json::json!({"tag_name": tag, "draft": draft, "prerelease": prerelease,
                                   "body": "notes", "assets": []})
            })
            .collect();
        serde_json::to_vec(&list).unwrap()
    }

    #[test]
    fn the_newest_release_is_named_only_when_it_is_newer() {
        let releases = answer(&[
            ("v0.1.0-alpha.9", false, true),
            ("v0.1.0-alpha.10", false, true),
            ("v0.2.0", true, false),
            ("v0.1.0-alpha.1", false, true),
        ]);
        let of = |own| newest(&releases, own).unwrap();
        assert_eq!(of("0.1.0-alpha.1").as_deref(), Some("0.1.0-alpha.10"));
        assert_eq!(of("0.1.0-alpha.10"), None);
        // This build is ahead of every release.
        assert_eq!(of("0.1.0-alpha.11"), None);
        // Whoever runs a finished version is not offered an alpha.
        assert_eq!(of("0.0.9"), None);
    }

    #[test]
    fn a_finished_version_follows_its_alphas() {
        // A pre-release is one by its version, too, whatever its mark says.
        let releases = answer(&[("v0.1.0", false, false), ("v0.2.0-beta.1", false, false)]);
        assert_eq!(
            newest(&releases, "0.0.9").unwrap().as_deref(),
            Some("0.1.0")
        );
        assert_eq!(
            newest(&releases, "0.1.0-alpha.3").unwrap().as_deref(),
            Some("0.2.0-beta.1")
        );
    }

    #[test]
    fn only_versions_are_shown_and_opened() {
        let odd = [
            "9.9.9/../../../evil",
            "9.9.9-a b",
            "9.9.9-",
            "9.9.9-<b>",
            "+9.9.9",
            "9.9",
            "",
            "9.9.9&calc",
        ];
        for v in odd {
            assert!(!is_version(v), "{v}");
            assert!(page(v).is_err(), "{v}");
            let tag = format!("v{v}");
            let releases = answer(&[(&tag, false, true), ("v0.1.0-alpha.1", false, true)]);
            assert_eq!(newest(&releases, "0.1.0-alpha.1").unwrap(), None, "{v}");
        }
        assert_eq!(
            page("0.1.0-alpha.2").unwrap(),
            "https://github.com/FreakySneaky787/a-vm/releases/tag/v0.1.0-alpha.2"
        );
    }

    #[test]
    fn an_answer_without_a_version_is_an_error() {
        for nothing in [
            answer(&[]),
            answer(&[("nightly", false, true)]),
            answer(&[("v9.0.0", true, false)]),
        ] {
            let e = newest(&nothing, "0.1.0").unwrap_err();
            assert!(e.contains("names no version"), "{e}");
        }
        let e = newest(br#"{"message": "rate limit"}"#, "0.1.0").unwrap_err();
        assert!(e.contains("not understood"), "{e}");
    }

    #[test]
    #[ignore = "asks GitHub"]
    fn github_s_real_answer_is_understood() {
        let found = check(None, "0.0.1-alpha.1").unwrap().newest.unwrap();
        assert_ne!(release_order(&found, "0.1.0-alpha.1"), Ordering::Less);
    }
}
