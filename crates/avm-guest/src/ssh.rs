// SPDX-License-Identifier: Apache-2.0

//! SSH guest command channel using the host's OpenSSH client.
//!
//! Security model for disposable POC guests:
//! - per-run ed25519 client key and per-run ed25519 *host* key, both generated
//!   on the host and injected through cloud-init;
//! - the host key is pinned in a per-run `known_hosts` file and checked with
//!   `StrictHostKeyChecking=yes`;
//! - the forward listens on `127.0.0.1` only;
//! - user configuration (`~/.ssh/config`, agent, other identities) is ignored.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::exec::{GuestCommand, GuestCommandResult, run_tool};

/// An ed25519 key pair generated with `ssh-keygen`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshKeyPair {
    pub private_key_path: PathBuf,
    /// OpenSSH private key text (only used to provision guest host keys).
    pub private_key: String,
    /// `ssh-ed25519 <base64> <comment>`
    pub public_key: String,
}

/// Finds an OpenSSH client tool (`ssh`, `ssh-keygen`, `scp`) for A-VM.
///
/// Order: the directory in `AVM_OPENSSH_DIR`; on Windows the system's
/// OpenSSH (`%SystemRoot%\System32\OpenSSH`), never an MSYS `ssh` that
/// happens to be on `PATH` first (ADR-0019); then `PATH`. `get` reads an
/// environment variable.
pub fn find_openssh_tool(
    stem: &str,
    get: &dyn Fn(&str) -> Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    let name = avm_qemu::executable_name(stem);
    if let Some(dir) = get("AVM_OPENSSH_DIR") {
        let candidate = PathBuf::from(dir).join(&name);
        return candidate.is_file().then_some(candidate);
    }
    if cfg!(windows)
        && let Some(root) = get("SystemRoot")
    {
        let candidate = PathBuf::from(root)
            .join("System32")
            .join("OpenSSH")
            .join(&name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    avm_qemu::find_in_path(stem, get("PATH"))
}

/// Generates an unencrypted ed25519 key pair at `path` / `path.pub`.
pub fn generate_ed25519(
    ssh_keygen: &Path,
    path: &Path,
    comment: &str,
) -> Result<SshKeyPair, String> {
    let out = run_tool(
        ssh_keygen,
        &[
            OsStr::new("-q"),
            OsStr::new("-t"),
            OsStr::new("ed25519"),
            OsStr::new("-N"),
            OsStr::new(""),
            OsStr::new("-C"),
            OsStr::new(comment),
            OsStr::new("-f"),
            path.as_os_str(),
        ],
        Duration::from_secs(30),
    )?;
    if out.code != Some(0) {
        return Err(format!("ssh-keygen failed: {}", out.stderr.trim()));
    }
    let private_key = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let mut pub_path = path.as_os_str().to_owned();
    pub_path.push(".pub");
    let public_key = std::fs::read_to_string(PathBuf::from(pub_path))
        .map_err(|e| e.to_string())?
        .trim()
        .to_owned();
    Ok(SshKeyPair {
        private_key_path: path.to_path_buf(),
        private_key,
        public_key,
    })
}

/// Quotes one word for a POSIX shell (the remote login shell).
pub fn sh_quote(word: &str) -> String {
    if !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./=:@%+,".contains(c))
    {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

/// Builds the remote command line. OpenSSH always passes a single string to
/// the remote shell, so every word is quoted individually.
pub fn remote_command_line(cmd: &GuestCommand) -> String {
    std::iter::once(cmd.program.as_str())
        .chain(cmd.args.iter().map(String::as_str))
        .map(sh_quote)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Runs a `bash` script in a Linux guest: `sh -c LINUX_BASH_WRAPPER avm-bash
/// <text>`, inside [`LINUX_EXEC_WRAPPER`]. The text arrives as one argument,
/// unchanged. Without bash the step fails with code 127 and a clear message;
/// there is no fallback to `sh`.
pub const LINUX_BASH_WRAPPER: &str = r#"command -v bash >/dev/null 2>&1 || { echo 'this step needs bash; the guest has none' >&2; exit 127; }
exec bash -c "$1""#;

/// The program and arguments that make a Linux guest forget a template build
/// (ADR-0038): the account may use `sudo` without a password. The guest
/// prints `marker` when it is done. `public_key` is the build's client key.
pub fn linux_seal_command(marker: &str, account: &str, public_key: &str) -> (String, Vec<String>) {
    // Type and body: what stands around them in the file differs.
    let key: Vec<&str> = public_key.split_whitespace().take(2).collect();
    let script = include_str!("../assets/linux-layer-seal.sh").replace('\r', "");
    let args = [
        "-n",
        "/bin/sh",
        "-c",
        &script,
        "avm-seal",
        marker,
        account,
        &key.join(" "),
    ];
    ("sudo".to_owned(), args.map(str::to_owned).to_vec())
}

/// The `sh` script that runs a command for `avmd` in a Linux guest
/// (ADR-0021). Arguments: a working directory (empty: the account's home),
/// then the program and its arguments. The command runs in its own session
/// and process group (`setsid`, util-linux; `sh -c` has no job control
/// without a terminal) with `/dev/null` as stdin. A watcher, in a group of
/// its own, reads the SSH session's stdin, which the host keeps open (fd 3:
/// a background job would otherwise get `/dev/null`); when the session ends
/// (cancel, timeout, a dead client), it kills the command's whole process
/// group, so nothing keeps running in the guest. The script exits with the
/// command's code, 128 + n after signal n, 127 if the program does not
/// exist, or 126 if the directory does not exist. `kill -s KILL -- -PGID`
/// is the form dash accepts (`kill -KILL -- -PGID` is an error there).
pub const LINUX_EXEC_WRAPPER: &str = r#"d=$1; shift
if [ -n "$d" ]; then cd -- "$d" || exit 126; fi
exec 3<&0
setsid "$@" </dev/null 3<&- &
p=$!
setsid sh -c 'cat >/dev/null; kill -s KILL -- -"$1" 2>/dev/null || kill -s KILL "$1" 2>/dev/null' avm-watch "$p" <&3 >/dev/null 2>&1 &
w=$!
exec 3<&-
wait "$p" 2>/dev/null
r=$?
kill -s KILL -- -"$w" 2>/dev/null
exit $r"#;

/// Splits a guest path for a transfer into its parent directory and last
/// component (relative paths are relative to the account's home). Refuses
/// empty paths, NUL, paths over 4096 bytes and a last component of `.` or
/// `..`. The parts reach the guest as separate quoted words, so no other
/// character needs refusing.
pub fn split_guest_path(path: &str) -> Result<(String, String), String> {
    let trimmed = path.trim_end_matches('/');
    let bad = |why: &str| Err(format!("guest path {path:?}: {why}"));
    if path.is_empty() {
        return bad("empty");
    }
    if path.len() > 4096 {
        return bad("longer than 4096 bytes");
    }
    if path.contains('\0') {
        return bad("contains NUL");
    }
    if trimmed.is_empty() {
        return bad("names the root directory");
    }
    let (parent, name) = match trimmed.rsplit_once('/') {
        None => (".", trimmed),
        Some(("", name)) => ("/", name),
        Some((parent, name)) => (parent, name),
    };
    if name == "." || name == ".." {
        return bad("must end in a file or directory name");
    }
    Ok((parent.to_owned(), name.to_owned()))
}

/// The guest command that unpacks an upload's tar stream (its stdin) in
/// `parent`, creating it first. GNU tar; it runs as the guest account, so
/// owners are not restored and modes get the account's umask.
pub fn linux_upload_command(parent: &str) -> GuestCommand {
    GuestCommand {
        program: "/bin/sh".into(),
        args: vec![
            "-c".into(),
            r#"mkdir -p -- "$1" && cd -- "$1" && exec tar -x -f - --no-same-owner --no-overwrite-dir"#
                .into(),
            "avm-upload".into(),
            parent.into(),
        ],
    }
}

/// The guest command that packs `name` inside `parent` as a tar stream on
/// stdout. Symlinks are stored as such (the host skips them); hard links
/// are stored as files.
pub fn linux_download_command(parent: &str, name: &str) -> GuestCommand {
    GuestCommand {
        program: "/bin/sh".into(),
        args: vec![
            "-c".into(),
            concat!(
                r#"if [ ! -e "$1/$2" ] && [ ! -L "$1/$2" ]; then "#,
                r#"printf '%s: No such file or directory\n' "$1/$2" >&2; exit 2; fi; "#,
                r#"cd -- "$1" && exec tar -c -f - --hard-dereference -- "$2""#
            )
            .into(),
            "avm-download".into(),
            parent.into(),
            name.into(),
        ],
    }
}

/// Whether `name` can be an environment variable name for a guest command.
pub fn is_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        && name.len() <= 128
}

/// The command `ssh` runs in a Linux guest for `program args…`, wrapped by
/// [`LINUX_EXEC_WRAPPER`]; `env` entries are set with `env NAME=VALUE`.
/// Callers check names with [`is_env_name`] first.
pub fn linux_exec_command(
    program: &str,
    args: &[String],
    cwd: Option<&str>,
    env: &[(String, String)],
) -> GuestCommand {
    let mut words = vec![
        "-c".to_owned(),
        LINUX_EXEC_WRAPPER.to_owned(),
        "avm-exec".to_owned(),
        cwd.unwrap_or_default().to_owned(),
    ];
    if !env.is_empty() {
        words.push("env".to_owned());
        words.extend(env.iter().map(|(k, v)| format!("{k}={v}")));
    }
    words.push(program.to_owned());
    words.extend(args.iter().cloned());
    GuestCommand {
        program: "/bin/sh".to_owned(),
        args: words,
    }
}

/// Connection parameters for a guest reachable through a loopback forward.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshTarget {
    pub ssh: PathBuf,
    pub user: String,
    pub port: u16,
    pub identity: PathBuf,
    pub known_hosts: PathBuf,
}

/// Writes a `known_hosts` file that pins `host_public_key` for the forward.
pub fn write_known_hosts(path: &Path, port: u16, host_public_key: &str) -> Result<(), String> {
    let mut parts = host_public_key.split_whitespace();
    let (Some(kind), Some(key)) = (parts.next(), parts.next()) else {
        return Err("malformed host public key".into());
    };
    std::fs::write(path, format!("[127.0.0.1]:{port} {kind} {key}\n")).map_err(|e| e.to_string())
}

impl SshTarget {
    /// OpenSSH options: no config files, no agent, only
    /// the per-run key, strict checking against the pinned host key.
    fn common_args(&self, connect_secs: u32) -> Vec<std::ffi::OsString> {
        let connect = format!("ConnectTimeout={connect_secs}");
        let known_hosts = format!("UserKnownHostsFile=\"{}\"", self.known_hosts.display());
        let user = format!("User={}", self.user);
        let mut args: Vec<std::ffi::OsString> = vec![
            "-F".into(),
            "none".into(),
            "-i".into(),
            self.identity.clone().into_os_string(),
        ];
        for opt in [
            "BatchMode=yes",
            "IdentitiesOnly=yes",
            "IdentityAgent=none",
            "StrictHostKeyChecking=yes",
            "GlobalKnownHostsFile=none",
            known_hosts.as_str(),
            user.as_str(),
            connect.as_str(),
            "LogLevel=ERROR",
        ] {
            args.push("-o".into());
            args.push(opt.into());
        }
        args
    }

    /// The full OpenSSH argument vector for `cmd`, as [`SshTarget::spawn`]
    /// uses it. A guest that is busy may need some time to answer.
    pub fn args(&self, cmd: &GuestCommand) -> Vec<std::ffi::OsString> {
        self.args_within(20, cmd)
    }

    fn args_within(&self, connect_secs: u32, cmd: &GuestCommand) -> Vec<std::ffi::OsString> {
        let mut args = self.common_args(connect_secs);
        args.push("-p".into());
        args.push(self.port.to_string().into());
        args.push("127.0.0.1".into());
        args.push("--".into());
        args.push(remote_command_line(cmd).into());
        args
    }

    /// Starts `cmd` in the guest and returns the `ssh` process with piped
    /// stdin, stdout and stderr. The caller keeps stdin open for as long as
    /// the command may run (see [`LINUX_EXEC_WRAPPER`]).
    pub fn spawn(&self, cmd: &GuestCommand) -> Result<std::process::Child, String> {
        std::process::Command::new(&self.ssh)
            .args(self.args(cmd))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot start {}: {e}", self.ssh.display()))
    }

    /// Runs `cmd` in the guest, to see whether it answers: it gives up on
    /// the connection after 5 s, and the caller tries again. `Err` means SSH itself failed (exit 255 or a
    /// timeout); a non-zero exit code of the guest command is `Ok`.
    pub fn exec(
        &self,
        cmd: &GuestCommand,
        timeout: Duration,
    ) -> Result<GuestCommandResult, String> {
        let args = self.args_within(5, cmd);
        let args: Vec<&OsStr> = args.iter().map(|a| a.as_os_str()).collect();
        let out = run_tool(&self.ssh, &args, timeout)?;
        if out.code == Some(255) {
            return Err(format!("ssh connection failed: {}", out.stderr.trim()));
        }
        Ok(GuestCommandResult {
            channel: "ssh",
            exit_code: out.code.map(i64::from),
            stdout: out.stdout,
            stderr: out.stderr,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guest_paths_split_for_transfers() {
        let ok = |p: &str| split_guest_path(p).unwrap();
        assert_eq!(ok("proj"), (".".into(), "proj".into()));
        assert_eq!(ok("work/proj/"), ("work".into(), "proj".into()));
        assert_eq!(ok("/srv"), ("/".into(), "srv".into()));
        assert_eq!(ok("/a b/ü $x"), ("/a b".into(), "ü $x".into()));
        for bad in ["", "/", "//", "a/..", ".", "a/.", "a\0b"] {
            assert!(split_guest_path(bad).is_err(), "{bad:?}");
        }
        assert!(split_guest_path(&"x".repeat(4097)).is_err());
        assert_eq!(linux_upload_command("/a b").args.last().unwrap(), "/a b");
        assert!(linux_download_command(".", "-rf").args[1].ends_with(r#"-- "$2""#));
    }

    #[test]
    fn quotes_shell_words() {
        assert_eq!(sh_quote("uname"), "uname");
        assert_eq!(sh_quote("-a"), "-a");
        assert_eq!(sh_quote(""), "''");
        assert_eq!(sh_quote("a b"), "'a b'");
        assert_eq!(sh_quote("$(reboot)"), "'$(reboot)'");
        assert_eq!(sh_quote("it's"), r"'it'\''s'");
    }

    #[test]
    fn builds_remote_command_line() {
        let cmd = GuestCommand::new("/usr/bin/printf", &["%s\n", "a;b"]);
        assert_eq!(remote_command_line(&cmd), "/usr/bin/printf '%s\n' 'a;b'");
    }

    #[test]
    fn ssh_args_are_locked_down() {
        let target = SshTarget {
            ssh: "/usr/bin/ssh".into(),
            user: "avm".into(),
            port: 40022,
            identity: "/run/avm/id".into(),
            known_hosts: "/run/avm/known_hosts".into(),
        };
        let args: Vec<String> = target
            .args(&GuestCommand::new("uname", &["-a"]))
            .into_iter()
            .map(|a| a.into_string().unwrap())
            .collect();
        assert_eq!(&args[..2], ["-F", "none"]);
        assert!(args.contains(&"StrictHostKeyChecking=yes".to_string()));
        // A guest that is busy, right after a login for example, takes more
        // than a few seconds to answer.
        assert!(args.contains(&"ConnectTimeout=20".to_string()));
        assert!(args.contains(&"UserKnownHostsFile=\"/run/avm/known_hosts\"".to_string()));
        assert_eq!(&args[args.len() - 3..], ["127.0.0.1", "--", "uname -a"]);
    }

    #[test]
    fn known_hosts_pins_loopback_port() {
        let path = std::env::temp_dir().join(format!("avm-kh-{}", std::process::id()));
        write_known_hosts(&path, 40022, "ssh-ed25519 AAAAC3Nza host@avm").unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(text, "[127.0.0.1]:40022 ssh-ed25519 AAAAC3Nza\n");
    }

    #[test]
    fn openssh_dir_override_wins_and_must_hold_the_tool() {
        let dir = std::env::temp_dir().join(format!("avm-openssh-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let tool = dir.join(avm_qemu::executable_name("ssh-keygen"));
        std::fs::write(&tool, b"").unwrap();
        let get = |k: &str| (k == "AVM_OPENSSH_DIR").then(|| dir.clone().into_os_string());
        assert_eq!(find_openssh_tool("ssh-keygen", &get), Some(tool));
        // An override without the tool finds nothing, rather than PATH.
        assert_eq!(find_openssh_tool("scp", &get), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn linux_exec_commands_are_wrapped_and_quoted() {
        let cmd = linux_exec_command(
            "printf",
            &["%s|".into(), "a b".into(), "it's".into()],
            Some("/tmp/x y"),
            &[("A".into(), "1 2".into())],
        );
        assert_eq!(cmd.program, "/bin/sh");
        assert_eq!(cmd.args[0], "-c");
        assert_eq!(cmd.args[1], LINUX_EXEC_WRAPPER);
        assert_eq!(
            &cmd.args[2..],
            [
                "avm-exec", "/tmp/x y", "env", "A=1 2", "printf", "%s|", "a b", "it's"
            ]
        );
        let line = remote_command_line(&cmd);
        assert!(
            line.ends_with(r"avm-exec '/tmp/x y' env 'A=1 2' printf '%s|' 'a b' 'it'\''s'"),
            "{line}"
        );
        let plain = linux_exec_command("true", &[], None, &[]);
        assert_eq!(&plain.args[2..], ["avm-exec", "", "true"]);
    }

    #[test]
    fn env_names() {
        for ok in ["A", "_x", "PATH", "a1_B"] {
            assert!(is_env_name(ok), "{ok}");
        }
        for bad in ["", "1A", "A-B", "A=B", "A B", "é"] {
            assert!(!is_env_name(bad), "{bad}");
        }
    }
}
