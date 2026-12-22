// SPDX-License-Identifier: Apache-2.0

//! The system steps of installing a pinned QEMU runtime on Windows
//! (ADR-0032): the download with the system `curl.exe`, and the NSIS
//! installer run as the user, without elevation.
//!
//! Both children get a cleared environment and programs found through the
//! system directory, because a client that starts `avmd` on demand chooses
//! `avmd`'s environment. The controller checks the downloaded file's hash
//! before [`run_installer`] runs it, and the installed tree after.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Why the installer did not finish.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallerError {
    /// The caller went away, or the installer reported a user cancel.
    Cancelled(String),
    Failed(String),
}

impl std::fmt::Display for InstallerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            InstallerError::Cancelled(why) | InstallerError::Failed(why) => f.write_str(why),
        }
    }
}

/// How often a running child is looked at.
const POLL: Duration = Duration::from_millis(500);

/// `curl.exe`'s arguments: no `.curlrc` (`-q` must come first), HTTPS only,
/// also after redirects, limits for size and stalls, errors but no meter.
pub fn curl_args(url: &str, max_bytes: u64, out: &Path) -> Vec<OsString> {
    let mut args: Vec<OsString> = [
        "-q",
        "--silent",
        "--show-error",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--tlsv1.2",
        "--fail",
        "--location",
        "--max-redirs",
        "5",
        "--connect-timeout",
        "30",
        "--speed-limit",
        "1024",
        "--speed-time",
        "60",
        "--max-filesize",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    args.push(max_bytes.to_string().into());
    args.push("--output".into());
    args.push(out.as_os_str().to_owned());
    args.push(url.into());
    args
}

/// NSIS's install directory argument. NSIS takes `/D=` as the rest of the
/// command line, unquoted even with spaces, so it is passed raw; the path
/// must therefore be absolute and free of quotes and control characters.
pub fn nsis_dir_arg(target: &Path) -> Result<String, String> {
    let text = target
        .to_str()
        .ok_or_else(|| format!("{} is not valid Unicode", target.display()))?;
    let plain = !text.is_empty()
        && !text.chars().any(|c| c == '"' || c.is_control())
        && !text.ends_with(['\\', '/'])
        && target.is_absolute();
    if !plain {
        return Err(format!(
            "{text:?} cannot be an install directory: it must be absolute, without quotes, \
             control characters or a trailing separator"
        ));
    }
    Ok(format!("/D={text}"))
}

/// The variables a child keeps from `avmd`'s environment.
fn kept_env(names: &[&str]) -> Vec<(String, OsString)> {
    names
        .iter()
        .filter_map(|n| std::env::var_os(n).map(|v| ((*n).to_owned(), v)))
        .collect()
}

#[cfg(windows)]
fn system_dir() -> Result<PathBuf, String> {
    avm_domain::host_resources::system_dir()
        .map_err(|e| format!("cannot find the Windows system directory: {e}"))
}

#[cfg(not(windows))]
fn system_dir() -> Result<PathBuf, String> {
    Err("A-VM installs QEMU only on Windows hosts".into())
}

#[cfg(windows)]
fn hide_window(command: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn hide_window(_command: &mut std::process::Command) {}

/// Puts a child into a kill-on-close job on Windows: when the returned
/// value drops (on every return, or when `avmd` dies), the child and
/// everything it started end with it.
#[cfg(windows)]
fn contain(child: &mut std::process::Child) -> Result<crate::job::KillOnCloseJob, String> {
    crate::job::contain_or_kill(child)
}

/// Elsewhere nothing to hold (and nothing installs there).
#[cfg(not(windows))]
struct NoJob;

#[cfg(not(windows))]
fn contain(_child: &mut std::process::Child) -> Result<NoJob, String> {
    Ok(NoJob)
}

/// Downloads `url` to `dest` with the system `curl.exe`. Calls `progress`
/// with the bytes so far about twice a second; stops when it returns
/// `false` or the file grows past `max_bytes`.
pub fn download(
    url: &str,
    max_bytes: u64,
    dest: &Path,
    progress: &mut dyn FnMut(u64) -> bool,
) -> Result<(), String> {
    use std::io::Read;
    use std::process::{Command, Stdio};

    let system = system_dir()?;
    let mut command = Command::new(system.join("curl.exe"));
    command
        .args(curl_args(url, max_bytes, dest))
        .env_clear()
        .envs(kept_env(&[
            "SystemRoot",
            "TEMP",
            "TMP",
            "HTTPS_PROXY",
            "https_proxy",
            "NO_PROXY",
            "no_proxy",
        ]))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    hide_window(&mut command);
    let mut child = command
        .spawn()
        .map_err(|e| format!("cannot start {}: {e}", system.join("curl.exe").display()))?;
    let _job = contain(&mut child)?;
    // Read errors on a thread, so a chatty curl never blocks on the pipe.
    let mut stderr = child.stderr.take().expect("piped");
    let errors = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        text
    });
    let stop = |child: &mut std::process::Child| {
        let _ = child.kill();
        let _ = child.wait();
    };
    loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            let text = errors.join().unwrap_or_default();
            if status.success() {
                return Ok(());
            }
            let last = text
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("");
            return Err(format!(
                "curl failed ({}){}",
                status
                    .code()
                    .map_or_else(|| "killed".to_owned(), |c| format!("exit code {c}")),
                if last.is_empty() {
                    String::new()
                } else {
                    format!(": {}", last.trim())
                }
            ));
        }
        let bytes = std::fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
        if bytes > max_bytes {
            stop(&mut child);
            return Err(format!(
                "the server sent more than the pinned {max_bytes} bytes; stopped"
            ));
        }
        if !progress(bytes) {
            stop(&mut child);
            return Err("cancelled".into());
        }
        std::thread::sleep(POLL);
    }
}

/// Windows' error when a program's manifest asks for administrator rights.
#[cfg(windows)]
const ERROR_ELEVATION_REQUIRED: i32 = 740;

/// Runs the NSIS installer `installer` silently into `target` as the user,
/// without elevation (`RunAsInvoker`), and waits at most `timeout`.
/// `alive` is asked before the start and about twice a second after; when
/// it returns `false` the installer is ended. The installer and whatever it
/// starts are in a kill-on-close job, so they end with it and with `avmd`.
pub fn run_installer(
    installer: &Path,
    target: &Path,
    timeout: Duration,
    alive: &mut dyn FnMut() -> bool,
) -> Result<(), InstallerError> {
    run_installer_impl(installer, target, timeout, alive)
}

#[cfg(windows)]
fn run_installer_impl(
    installer: &Path,
    target: &Path,
    timeout: Duration,
    alive: &mut dyn FnMut() -> bool,
) -> Result<(), InstallerError> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::Instant;

    if !alive() {
        return Err(InstallerError::Cancelled("the caller went away".into()));
    }
    let dir_arg = nsis_dir_arg(target).map_err(InstallerError::Failed)?;
    let system = system_dir().map_err(InstallerError::Failed)?;
    let windows = system.parent().map(Path::to_path_buf).unwrap_or_default();
    let mut path = OsString::from(system.as_os_str());
    path.push(";");
    path.push(windows.as_os_str());
    let mut command = Command::new(installer);
    command
        .env_clear()
        .envs(kept_env(&[
            "SystemRoot",
            "SystemDrive",
            "windir",
            "TEMP",
            "TMP",
            "USERPROFILE",
            "LOCALAPPDATA",
            "APPDATA",
        ]))
        .env("PATH", path)
        .env("__COMPAT_LAYER", "RunAsInvoker")
        .arg("/S")
        .raw_arg(&dir_arg)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    hide_window(&mut command);
    let mut child = command.spawn().map_err(|e| {
        if e.raw_os_error() == Some(ERROR_ELEVATION_REQUIRED) {
            InstallerError::Failed(
                "the installer insists on administrator rights; install QEMU with \
                 scripts/install-qemu-windows.ps1 instead"
                    .into(),
            )
        } else {
            InstallerError::Failed(format!("cannot start {}: {e}", installer.display()))
        }
    })?;
    let _job = contain(&mut child).map_err(InstallerError::Failed)?;
    let started = Instant::now();
    loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|e| InstallerError::Failed(e.to_string()))?
        {
            return match status.code() {
                Some(0) => Ok(()),
                // NSIS: 1 is a cancel by the user, 2 an abort by the script.
                Some(1) => Err(InstallerError::Cancelled(
                    "the installer was cancelled (exit code 1)".into(),
                )),
                Some(code) => Err(InstallerError::Failed(format!(
                    "the installer exited with code {code}"
                ))),
                None => Err(InstallerError::Failed("the installer was killed".into())),
            };
        }
        if started.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(InstallerError::Failed(format!(
                "the installer did not finish within {} s and was ended",
                timeout.as_secs()
            )));
        }
        if !alive() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(InstallerError::Cancelled("the caller went away".into()));
        }
        std::thread::sleep(POLL);
    }
}

#[cfg(not(windows))]
fn run_installer_impl(
    _installer: &Path,
    _target: &Path,
    _timeout: Duration,
    _alive: &mut dyn FnMut() -> bool,
) -> Result<(), InstallerError> {
    Err(InstallerError::Failed(
        "A-VM installs QEMU only on Windows hosts".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curl_reads_no_config_and_keeps_to_https() {
        let args = curl_args("https://x.test/a.exe", 42, Path::new("out.part"));
        let args: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args[0], "-q", "-q only works as the first argument");
        let after = |flag: &str| {
            let i = args.iter().position(|a| a == flag).unwrap();
            args[i + 1].clone()
        };
        assert_eq!(after("--proto"), "=https");
        assert_eq!(after("--proto-redir"), "=https");
        assert_eq!(after("--max-filesize"), "42");
        assert_eq!(after("--output"), "out.part");
        assert_eq!(args.last().unwrap(), "https://x.test/a.exe");
        assert!(args.contains(&"--fail".to_owned()));
    }

    #[test]
    fn the_install_directory_is_plain_and_absolute() {
        let root = if cfg!(windows) {
            "C:\\Users\\Some One\\AppData\\Local\\a-vm\\runtime\\qemu-11.1.0"
        } else {
            "/home/some one/.local/share/a-vm/runtime/qemu-11.1.0"
        };
        assert_eq!(nsis_dir_arg(Path::new(root)).unwrap(), format!("/D={root}"));
        for bad in ["relative\\dir", "C:\\a\"b", "C:\\a\nb", "C:\\dir\\", ""] {
            assert!(nsis_dir_arg(Path::new(bad)).is_err(), "{bad:?}");
        }
    }
}
