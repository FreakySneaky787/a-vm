// SPDX-License-Identifier: Apache-2.0

//! The host's side of a problem report (ADR-0036), shared by `avmd`, `avm`
//! and the desktop application: the operating system, the account and the
//! computer to replace, and the logs in the runtime directory. The clients
//! make a reduced report with it when `avmd` does not answer.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use avm_domain::HostInfo;
use avm_domain::report::{MAX_REPORT_CHARS, Redactor, Report};

use crate::client::ClientError;
use crate::protocol::codes;
use crate::rundir::RunDir;

/// The method that makes the full report.
pub const METHOD: &str = "support.report";
/// The window's last crash, in the runtime directory.
pub const CRASH_LOG: &str = "avm-desktop.log";
/// How much of the end of a log is read.
const TAIL_WINDOW: u64 = 256 * 1024;
const MAX_LINES: usize = 400;

/// The operating system and the processors, one line each.
pub fn host_facts() -> Vec<String> {
    let arch = HostInfo::detect().map_or(std::env::consts::ARCH, |h| h.arch.as_str());
    vec![
        format!("{} ({arch})", system_version()),
        format!(
            "{} logical CPUs, {} memory",
            std::thread::available_parallelism().map_or(0, |n| n.get()),
            avm_domain::host_resources::host_memory_bytes()
                .map_or_else(|_| "unknown".into(), avm_domain::report::about_size)
        ),
    ]
}

/// `Windows 10.0.26300.1000`, from `ver`: its text is translated, the
/// number is not.
#[cfg(windows)]
fn system_version() -> String {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let output = avm_domain::host_resources::system_dir().and_then(|dir| {
        Command::new(dir.join("cmd.exe"))
            .args(["/d", "/c", "ver"])
            .stdin(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .output()
    });
    let text = output.map_or(String::new(), |o| {
        String::from_utf8_lossy(&o.stdout).into_owned()
    });
    format!(
        "Windows {}",
        build_number(&text).unwrap_or("(version unknown)")
    )
}

/// The number in `Microsoft Windows [Version 10.0.26300.1000]`.
#[cfg(any(windows, test))]
fn build_number(ver: &str) -> Option<&str> {
    ver.split(|c: char| !c.is_ascii_digit() && c != '.')
        .find(|s| s.matches('.').count() >= 2)
}

#[cfg(not(windows))]
fn system_version() -> String {
    let release = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    let name = release
        .lines()
        .find_map(|l| l.strip_prefix("PRETTY_NAME="))
        .map_or(std::env::consts::OS, |v| v.trim_matches('"'));
    let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
    format!("{name}, kernel {}", kernel.trim())
}

/// A redactor that knows the account, the computer and the home directory.
pub fn redactor() -> Redactor {
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
    let mut r = Redactor::default();
    for name in ["HOME", "USERPROFILE"] {
        if let Some(home) = var(name) {
            r.home(&home);
        }
    }
    let mut users: Vec<String> = ["USERNAME", "USER", "LOGNAME"]
        .into_iter()
        .filter_map(var)
        .collect();
    users.sort();
    users.dedup();
    for user in users {
        r.user(&user);
    }
    let host = std::fs::read_to_string("/proc/sys/kernel/hostname").ok();
    if let Some(name) = var("COMPUTERNAME").or(host) {
        let name = name.trim();
        r.computer(name);
        if let Some((short, _)) = name.split_once('.') {
            r.computer(short);
        }
    }
    r
}

/// The last lines of a file, without control characters.
fn tail(path: &Path) -> std::io::Result<Vec<String>> {
    let mut file = File::open(path)?;
    let start = file.metadata()?.len().saturating_sub(TAIL_WINDOW);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(TAIL_WINDOW).read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    Ok(text
        .lines()
        // The first line is probably cut.
        .skip(usize::from(start > 0))
        .map(|l| {
            l.chars()
                .filter(|c| !c.is_control() || *c == '\t')
                .collect()
        })
        .collect())
}

/// A line that only says that a client came or went. An agent's line has
/// its project directory.
fn is_routine(line: &str) -> bool {
    let Some((_, message)) = line.split_once("]: connection ") else {
        return false;
    };
    line.starts_with("avmd[")
        && (message.ends_with(") closed") || message.contains(": MCP client ("))
}

/// The end of `avmd.log`, without the lines that only say that a client
/// came or went. Not yet replaced.
pub fn log_lines(run_dir: &RunDir) -> Vec<String> {
    let mut lines = match tail(&run_dir.log()) {
        Ok(lines) => lines,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return vec!["(there is none: avmd was not started by A-VM's programs)".into()];
        }
        Err(e) => return vec![format!("(cannot be read: {e})")],
    };
    lines.retain(|l| !is_routine(l));
    lines.drain(..lines.len().saturating_sub(MAX_LINES));
    lines
}

/// The window's last crash; empty if there was none. Not yet replaced.
pub fn crash_lines(run_dir: &RunDir) -> Vec<String> {
    let mut lines = match tail(&run_dir.root().join(CRASH_LOG)) {
        Ok(lines) => lines,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => return vec![format!("(cannot be read: {e})")],
    };
    lines.truncate(MAX_LINES);
    lines
}

/// Whether the clients make the report themselves after this error: `avmd`
/// did not start, did not answer, is another version, or failed inside.
/// What the user can put right, for example an unknown VM, is for them.
pub fn without_answer(e: &ClientError) -> bool {
    match e {
        ClientError::Rpc(e) => !is_for_the_user(e.code),
        _ => true,
    }
}

/// Whether `avmd`'s error is about what was asked for.
pub fn is_for_the_user(code: i64) -> bool {
    matches!(
        code,
        codes::NOT_FOUND | codes::CONFLICT | codes::INVALID_PARAMS | codes::NOT_ALLOWED
    )
}

/// The report without `avmd`: why there is no answer, the system, the
/// window's last crash and the end of `avmd`'s log.
pub fn reduced(run_dir: Option<&RunDir>, reason: &str) -> String {
    let r = redactor();
    let all = |lines: Vec<String>| lines.iter().map(|l| r.message(l)).collect::<Vec<_>>();
    let mut report = Report::new();
    report.facts(
        "A-VM's controller gave no answer",
        vec![
            r.message(reason),
            "So the checks, the VMs and the templates are missing here.".into(),
        ],
    );
    report.facts("System", host_facts());
    if let Some(run_dir) = run_dir {
        let crash = crash_lines(run_dir);
        if !crash.is_empty() {
            report.log("Last crash of the window", all(crash));
        }
        report.log("A-VM's own log", all(log_lines(run_dir)));
    }
    report.render(MAX_REPORT_CHARS - 1_000)
}

/// The whole report: a title and the client's versions in front.
pub fn with_versions(versions: &[String], text: &str) -> String {
    format!("A-VM problem report\n  {}\n\n{text}", versions.join("\n  "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_build_number_is_read_in_any_language() {
        for text in [
            "\r\nMicrosoft Windows [Version 10.0.26300.1000]\r\n",
            "\r\nMicrosoft Windows [version 10.0.26300.1000]",
            "Microsoft Windows [\u{fffd}\u{fffd} 10.0.26300.1000]",
        ] {
            assert_eq!(build_number(text), Some("10.0.26300.1000"));
        }
        assert_eq!(build_number("no version"), None);
    }

    #[test]
    fn the_host_names_its_system() {
        let facts = host_facts();
        assert_eq!(facts.len(), 2);
        assert!(!facts[0].contains("unknown"), "{facts:?}");
        assert!(facts[0].chars().any(|c| c.is_ascii_digit()), "{facts:?}");
    }

    fn scratch(tag: &str) -> RunDir {
        let dir = std::env::temp_dir().join(format!("avm-rep-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let run_dir = RunDir::new(&dir).unwrap();
        run_dir.prepare().unwrap();
        run_dir
    }

    #[test]
    fn routine_lines_of_the_log_are_left_out() {
        let run_dir = scratch("log");
        assert_eq!(log_lines(&run_dir).len(), 1);
        std::fs::write(
            run_dir.log(),
            "avmd[1]: 0.1.0 listening\n\
             avmd[1]: connection 1 (cli 0.1.0) closed\n\
             avmd[1]: connection 2: MCP client (x 1), project E:\\Customer\n\
             avmd[1]: connection 3 (cli) aborted: broken\u{1b}[0m\n\
             avm-controller: something\n",
        )
        .unwrap();
        assert_eq!(
            log_lines(&run_dir),
            [
                "avmd[1]: 0.1.0 listening",
                "avmd[1]: connection 3 (cli) aborted: broken[0m",
                "avm-controller: something"
            ]
        );
        assert!(crash_lines(&run_dir).is_empty());
        let _ = std::fs::remove_dir_all(run_dir.root());
    }

    #[test]
    fn the_reduced_report_has_the_reason_and_no_names() {
        let run_dir = scratch("red");
        std::fs::write(
            run_dir.log(),
            "avm-controller: old\n".repeat(30_000) + "avmd[1]: no VM named \"Customer\"\n",
        )
        .unwrap();
        std::fs::write(run_dir.root().join(CRASH_LOG), "panicked at app.rs\n").unwrap();
        let home = std::env::var("USERPROFILE")
            .or(std::env::var("HOME"))
            .unwrap();
        let text = with_versions(
            &["avm 1".into()],
            &reduced(
                Some(&run_dir),
                &format!("cannot start avmd: {home}/avmd.exe: gone"),
            ),
        );
        assert!(text.starts_with("A-VM problem report\n  avm 1\n\nA-VM's controller gave no answer\n  cannot start avmd: ~/avmd.exe: gone\n"), "{text}");
        assert!(text.contains("panicked at app.rs"));
        assert!(
            text.ends_with("avmd[1]: no VM named \"<name>\"\n"),
            "{text}"
        );
        assert!(!text.contains("Customer"));
        assert!(text.chars().count() <= MAX_REPORT_CHARS);
        assert!(reduced(None, "no directory").contains("no directory"));
        let _ = std::fs::remove_dir_all(run_dir.root());
    }

    #[test]
    fn only_a_missing_answer_makes_a_reduced_report() {
        use crate::protocol::RpcError;
        let rpc = |code| ClientError::Rpc(RpcError::new(code, "x"));
        assert!(without_answer(&ClientError::Start("x".into())));
        assert!(without_answer(&ClientError::Io(
            std::io::ErrorKind::TimedOut.into()
        )));
        for code in [
            codes::METHOD_NOT_FOUND,
            codes::UNSUPPORTED_PROTOCOL,
            codes::UNAUTHORIZED,
            codes::INTERNAL_ERROR,
        ] {
            assert!(without_answer(&rpc(code)), "{code}");
        }
        assert!(!without_answer(&rpc(codes::NOT_FOUND)));
        assert!(!without_answer(&rpc(codes::INVALID_PARAMS)));
    }
}
