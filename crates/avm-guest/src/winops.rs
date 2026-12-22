// SPDX-License-Identifier: Apache-2.0

//! Commands and file transfers in Windows guests over SSH (Phase 2 slice 7,
//! ADR-0021).
//!
//! Windows OpenSSH runs the remote command through `cmd.exe /c`, whose
//! command line is limited to 8191 characters and whose quoting rules differ
//! from every program's own. So the SSH command is always the same short
//! [`WINDOWS_BOOTSTRAP`], passed as `powershell.exe -EncodedCommand` (only
//! `[A-Za-z0-9+/=]`, nothing for `cmd.exe` to interpret). The bootstrap
//! reads one line from the session's stdin, byte by byte so that nothing
//! after it is consumed: the base64 of a UTF-8 PowerShell script, which it
//! runs. Every value in that script (program, arguments, paths, environment)
//! is embedded as base64 and decoded in the guest, so no value is ever
//! parsed as PowerShell.
//!
//! PowerShell itself never reads the rest of stdin. In Windows PowerShell
//! 5.1 under OpenSSH, fast reads of a redirected stdin stall after some tens
//! of KiB (found 2026-12-13); a child process that inherits stdin reads it
//! reliably. So:
//! - a command gets an empty stdin, and `find.exe` (which prints nothing
//!   we keep) inherits the session's stdin as a watcher. When the session
//!   ends (cancel, timeout, a dead client), the watcher exits and the
//!   wrapper stops the command's whole process tree with `taskkill /T /F`.
//! - an upload's tar stream goes straight to the guest's `tar.exe` (bsdtar,
//!   part of Windows 10 1803 and later), a download's straight from it.
//!
//! Guest paths may use `\` or `/`; relative paths are relative to the
//! account's profile directory, where OpenSSH starts the session.

use crate::encoding::{base64_encode, powershell_encoded_command};
use crate::exec::GuestCommand;

/// The PowerShell script the SSH session runs: reads the base64 of the real
/// script from the first stdin line and runs it. `$s` (the stdin stream)
/// stays available to it.
pub const WINDOWS_BOOTSTRAP: &str = concat!(
    "$ProgressPreference='SilentlyContinue';",
    "$s=[Console]::OpenStandardInput();$m=New-Object IO.MemoryStream;",
    "while(($c=$s.ReadByte()) -ge 0 -and $c -ne 10){$m.WriteByte($c)};",
    "iex ([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String(",
    "[Text.Encoding]::ASCII.GetString($m.ToArray()))))"
);

/// Decodes the embedded values; first line of every script.
const DECODE: &str =
    "function D([string]$b) { [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($b)) }\n";

/// Runs `$prog $cmdArgs` (or the PowerShell script `$script`) in `$cwd`
/// with `$envs`, as described in the module documentation. Exit codes: the
/// command's own; 125 if the wrapper failed, 126 for a missing directory,
/// 127 if the program cannot be started, 137 after the session ended.
/// The command runs with the console code page UTF-8 (65001), so programs
/// that write text through the console encoding write UTF-8.
pub const WINDOWS_EXEC_WRAPPER: &str = r#"$ErrorActionPreference = 'Stop'
$tmp = $null
try {
  # The session's console starts with the OEM code page (437), so text
  # output was not UTF-8. The command inherits the console's code page.
  try { [Console]::OutputEncoding = New-Object Text.UTF8Encoding $false } catch {}
  if ($cwd -ne '' -and -not [IO.Directory]::Exists($cwd)) {
    [Console]::Error.WriteLine("avm-exec: ${cwd}: no such directory"); exit 126
  }
  if ($null -ne $script) {
    $tmp = Join-Path ([IO.Path]::GetTempPath()) ('avm-exec-' + [guid]::NewGuid().ToString('N') + '.ps1')
    [IO.File]::WriteAllText($tmp, $script, (New-Object Text.UTF8Encoding $true))
    $prog = "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe"
    $cmdArgs = '-NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "' + $tmp + '"'
  }
  $i = New-Object Diagnostics.ProcessStartInfo
  $i.FileName = $prog
  $i.Arguments = $cmdArgs
  $i.UseShellExecute = $false
  $i.RedirectStandardInput = $true
  if ($cwd -ne '') { $i.WorkingDirectory = [IO.Path]::GetFullPath($cwd) }
  foreach ($k in $envs.Keys) { $i.EnvironmentVariables[$k] = $envs[$k] }
  try { $p = [Diagnostics.Process]::Start($i) } catch {
    $e = $_.Exception; if ($null -ne $e.InnerException) { $e = $e.InnerException }
    [Console]::Error.WriteLine("avm-exec: ${prog}: $($e.Message)"); exit 127
  }
  $p.StandardInput.Close()
  $w = New-Object Diagnostics.ProcessStartInfo "$env:SystemRoot\System32\find.exe"
  $w.Arguments = '/c /v ""'
  $w.UseShellExecute = $false
  $w.RedirectStandardOutput = $true
  $watch = [Diagnostics.Process]::Start($w)
  while (-not $p.WaitForExit(100)) {
    if ($watch.HasExited) {
      & "$env:SystemRoot\System32\taskkill.exe" /T /F /PID $p.Id *> $null
      exit 137
    }
  }
  $p.WaitForExit()
  try { $watch.Kill() } catch {}
  exit $p.ExitCode
} catch {
  [Console]::Error.WriteLine("avm-exec: $($_.Exception.Message)"); exit 125
} finally {
  if ($null -ne $tmp) { Remove-Item -LiteralPath $tmp -Force -ErrorAction SilentlyContinue }
}
"#;

/// Runs the guest's `tar.exe` with `$tarArgs`: an upload creates `$parent`
/// first, a download checks that `$path` exists. stdin or stdout is the
/// session's, inherited.
const WINDOWS_TAR_WRAPPER: &str = r#"$ErrorActionPreference = 'Stop'
try {
  if ($null -ne $parent) { [void][IO.Directory]::CreateDirectory($parent) }
  if ($null -ne $path -and -not ([IO.File]::Exists($path) -or [IO.Directory]::Exists($path))) {
    [Console]::Error.WriteLine("${path}: No such file or directory"); exit 2
  }
  $i = New-Object Diagnostics.ProcessStartInfo "$env:SystemRoot\System32\tar.exe"
  $i.Arguments = $tarArgs
  $i.UseShellExecute = $false
  $p = [Diagnostics.Process]::Start($i)
  $p.WaitForExit()
  exit $p.ExitCode
} catch {
  [Console]::Error.WriteLine("avm-tar: $($_.Exception.Message)"); exit 125
}
"#;

/// A Windows guest operation: the SSH command, and the line to write to
/// the session's stdin before anything else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsOp {
    pub command: GuestCommand,
    pub header: Vec<u8>,
}

/// How a Windows guest command is given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowsCommand<'a> {
    /// A program and its arguments, quoted for the program's command line
    /// (the MSVC rules, [`windows_command_line`]).
    Program {
        program: &'a str,
        args: &'a [String],
    },
    /// A PowerShell script, run from a temporary `.ps1` file.
    PowerShell { script: &'a str },
}

/// What a `bash` step prints in a Windows guest without Git Bash.
pub const WINDOWS_NO_GIT_BASH: &str = r"this step needs Git Bash in the guest (%ProgramFiles%\Git\bin\bash.exe); A-VM templates do not include it";

/// The PowerShell script that runs a `bash` script in a Windows guest, for
/// [`WindowsCommand::PowerShell`]. It uses Git for Windows' bash at
/// `%ProgramFiles%\Git\bin\bash.exe` only, never one on `PATH`
/// (`System32\bash.exe` is WSL's launcher). The text is written byte for
/// byte to a temporary `.sh` file that bash runs; without Git Bash the step
/// fails with code 127 and [`WINDOWS_NO_GIT_BASH`].
pub fn windows_bash_script(text: &str) -> String {
    format!(
        "$bash = Join-Path $env:ProgramFiles 'Git\\bin\\bash.exe'\n\
         if (-not (Test-Path -LiteralPath $bash -PathType Leaf)) {{\n\
         \x20 [Console]::Error.WriteLine('{msg}')\n\
         \x20 exit 127\n\
         }}\n\
         $file = Join-Path ([IO.Path]::GetTempPath()) ('avm-' + [guid]::NewGuid().ToString('N') + '.sh')\n\
         [IO.File]::WriteAllBytes($file, [Convert]::FromBase64String('{b64}'))\n\
         try {{\n\
         \x20 & $bash $file\n\
         \x20 $code = $LASTEXITCODE\n\
         }} finally {{\n\
         \x20 Remove-Item -LiteralPath $file -Force -ErrorAction SilentlyContinue\n\
         }}\n\
         exit $code\n",
        msg = WINDOWS_NO_GIT_BASH.replace('\'', "''"),
        b64 = base64_encode(text.as_bytes()),
    )
}

/// The PowerShell script for a `shell: powershell` step or command, for
/// [`WindowsCommand::PowerShell`]: the text with GitHub Actions' rules
/// around it. Errors stop the script (an unknown command is exit code 1,
/// not a silent pass), and a script that ends after a native program ends
/// with that program's exit code.
pub fn windows_powershell_script(text: &str) -> String {
    let newline = if text.ends_with('\n') { "" } else { "\n" };
    format!(
        "$ErrorActionPreference = 'Stop'\n{text}{newline}\
         if (Test-Path -LiteralPath variable:\\LASTEXITCODE) {{ exit $LASTEXITCODE }}\n"
    )
}

/// A value for a generated script: decoded in the guest, never parsed.
fn ps_value(value: &str) -> String {
    format!("(D '{}')", base64_encode(value.as_bytes()))
}

/// An operation that runs `body` after setting each `(name, value)` as the
/// PowerShell variable `$name`, the value embedded as base64. `name` must
/// be a plain identifier.
pub(crate) fn windows_script_op(vars: &[(&str, &str)], body: &str) -> WindowsOp {
    let mut script = String::from(DECODE);
    for (name, value) in vars {
        debug_assert!(name.chars().all(|c| c.is_ascii_alphanumeric()));
        script.push_str(&format!("${name} = {}\n", ps_value(value)));
    }
    script.push_str(body);
    op(script)
}

fn op(script: String) -> WindowsOp {
    let mut header = base64_encode(script.as_bytes()).into_bytes();
    header.push(b'\n');
    WindowsOp {
        command: GuestCommand {
            program: "powershell.exe".into(),
            args: [
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-EncodedCommand",
            ]
            .iter()
            .map(|a| (*a).to_owned())
            .chain(std::iter::once(powershell_encoded_command(
                WINDOWS_BOOTSTRAP,
            )))
            .collect(),
        },
        header,
    }
}

/// Quotes one argument for a Windows command line by the rules of
/// `CommandLineToArgvW` and the MSVC runtime. `cmd.exe` and batch files
/// parse their command line differently; arguments to them are passed
/// as is.
pub fn windows_quote_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\x0b', '"']) {
        return arg.to_owned();
    }
    let mut out = String::from("\"");
    let mut backslashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            _ => {
                out.extend(std::iter::repeat_n('\\', backslashes));
                out.push(c);
                backslashes = 0;
            }
        }
    }
    out.extend(std::iter::repeat_n('\\', backslashes * 2));
    out.push('"');
    out
}

/// The arguments as one Windows command line ([`windows_quote_arg`]).
pub fn windows_command_line(args: &[String]) -> String {
    args.iter()
        .map(|a| windows_quote_arg(a))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Runs a command in a Windows guest ([`WINDOWS_EXEC_WRAPPER`]). `cwd`
/// empty or absent: the profile directory. Callers check environment names
/// with [`crate::is_env_name`] first.
pub fn windows_exec_op(
    command: &WindowsCommand<'_>,
    cwd: Option<&str>,
    env: &[(String, String)],
) -> WindowsOp {
    let mut script = String::from(DECODE);
    match command {
        WindowsCommand::Program { program, args } => {
            script.push_str(&format!("$prog = {}\n", ps_value(program)));
            script.push_str(&format!(
                "$cmdArgs = {}\n",
                ps_value(&windows_command_line(args))
            ));
            script.push_str("$script = $null\n");
        }
        WindowsCommand::PowerShell { script: body } => {
            script.push_str("$prog = ''\n$cmdArgs = ''\n");
            script.push_str(&format!("$script = {}\n", ps_value(body)));
        }
    }
    script.push_str(&format!("$cwd = {}\n", ps_value(cwd.unwrap_or_default())));
    script.push_str("$envs = @{}\n");
    for (name, value) in env {
        script.push_str(&format!(
            "$envs[{}] = {}\n",
            ps_value(name),
            ps_value(value)
        ));
    }
    script.push_str(WINDOWS_EXEC_WRAPPER);
    op(script)
}

fn tar_op(parent: Option<&str>, path: Option<&str>, tar_args: &[String]) -> WindowsOp {
    let mut script = String::from(DECODE);
    let value = |v: Option<&str>| v.map(ps_value).unwrap_or_else(|| "$null".into());
    script.push_str(&format!("$parent = {}\n", value(parent)));
    script.push_str(&format!("$path = {}\n", value(path)));
    script.push_str(&format!(
        "$tarArgs = {}\n",
        ps_value(&windows_command_line(tar_args))
    ));
    script.push_str(WINDOWS_TAR_WRAPPER);
    op(script)
}

/// Unpacks an upload's tar stream (the session's stdin after the header)
/// in `parent`, creating it first.
pub fn windows_upload_op(parent: &str) -> WindowsOp {
    let args = ["-x", "-f", "-", "-C", parent].map(String::from);
    tar_op(Some(parent), None, &args)
}

/// Packs `name` inside `parent` as a tar stream on stdout.
pub fn windows_download_op(parent: &str, name: &str) -> WindowsOp {
    let path = if parent.ends_with(['\\', '/']) {
        format!("{parent}{name}")
    } else {
        format!("{parent}\\{name}")
    };
    let args = ["-c", "-f", "-", "-C", parent, "--", name].map(String::from);
    tar_op(None, Some(&path), &args)
}

/// Splits a Windows guest path for a transfer into its parent directory and
/// last component. `\` and `/` both separate; `C:\x` has the parent `C:\`,
/// `x` the parent `.` (the profile directory). Refuses empty paths, NUL and
/// control characters, paths over 4096 bytes, a drive or root alone, and a
/// last component that is `.`, `..` or holds a character Windows does not
/// allow in names (`<>:"|?*`).
pub fn split_windows_guest_path(path: &str) -> Result<(String, String), String> {
    let bad = |why: &str| Err(format!("guest path {path:?}: {why}"));
    if path.is_empty() {
        return bad("empty");
    }
    if path.len() > 4096 {
        return bad("longer than 4096 bytes");
    }
    if path.chars().any(|c| c.is_control()) {
        return bad("contains a control character");
    }
    let normal = path.replace('/', "\\");
    let trimmed = normal.trim_end_matches('\\');
    if trimmed.is_empty() || (trimmed.len() == 2 && trimmed.ends_with(':')) {
        return bad("names a root directory");
    }
    let (parent, name) = match trimmed.rsplit_once('\\') {
        None => (".".to_owned(), trimmed),
        Some(("", name)) => ("\\".to_owned(), name),
        Some((parent, name)) if parent.len() == 2 && parent.ends_with(':') => {
            (format!("{parent}\\"), name)
        }
        Some((parent, name)) => (parent.to_owned(), name),
    };
    if name == "." || name == ".." {
        return bad("must end in a file or directory name");
    }
    if name.contains(['<', '>', ':', '"', '|', '?', '*']) {
        return bad("the name holds a character Windows does not allow (<>:\"|?*)");
    }
    Ok((parent, name.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::base64_decode;

    fn script_of(op: &WindowsOp) -> String {
        let line = std::str::from_utf8(&op.header).unwrap();
        assert!(line.ends_with('\n') && line.matches('\n').count() == 1);
        String::from_utf8(base64_decode(line.trim_end()).unwrap()).unwrap()
    }

    #[test]
    fn windows_bash_script_carries_the_text_as_base64() {
        let text = "a $b 'c'\n";
        let script = windows_bash_script(text);
        assert!(script.contains(&base64_encode(text.as_bytes())), "{script}");
        assert!(!script.contains("'c'"), "{script}");
        assert!(script.contains("exit 127"));
        assert!(script.contains(WINDOWS_NO_GIT_BASH), "{script}");
    }

    #[test]
    fn windows_powershell_script_stops_on_errors_and_keeps_exit_codes() {
        let script = windows_powershell_script("cargo test");
        let lines: Vec<&str> = script.lines().collect();
        assert_eq!(lines[0], "$ErrorActionPreference = 'Stop'");
        assert_eq!(lines[1], "cargo test");
        assert_eq!(
            lines.last().copied(),
            Some("if (Test-Path -LiteralPath variable:\\LASTEXITCODE) { exit $LASTEXITCODE }")
        );
        // A text without a final newline still ends its own line.
        assert!(windows_powershell_script("exit 3").contains("exit 3\n"));
    }

    #[test]
    fn windows_bash_script_uses_program_files_only() {
        let script = windows_bash_script("true");
        assert!(script.contains("$env:ProgramFiles"), "{script}");
        assert!(script.contains(r"Git\bin\bash.exe"), "{script}");
        assert!(!script.contains("Get-Command"), "{script}");
        assert!(!script.contains("& bash"), "{script}");
    }

    #[test]
    fn quotes_arguments_like_the_msvc_runtime() {
        for (arg, quoted) in [
            ("plain", "plain"),
            ("", "\"\""),
            ("two words", "\"two words\""),
            ("say \"hi\"", r#""say \"hi\"""#),
            (r"C:\dir\", r"C:\dir\"),
            (r"C:\my dir\", r#""C:\my dir\\""#),
            (r#"a\"b"#, r#""a\\\"b""#),
            (r"a\\b c", r#""a\\b c""#),
        ] {
            assert_eq!(windows_quote_arg(arg), quoted, "{arg:?}");
        }
        assert_eq!(
            windows_command_line(&["/c".into(), "echo hi".into()]),
            "/c \"echo hi\""
        );
    }

    #[test]
    fn the_ssh_command_is_fixed_and_safe_for_cmd() {
        let a = windows_exec_op(
            &WindowsCommand::Program {
                program: "a & b",
                args: &["%PATH%".into()],
            },
            None,
            &[],
        );
        let b = windows_upload_op("x");
        assert_eq!(a.command, b.command);
        assert_eq!(a.command.program, "powershell.exe");
        for word in &a.command.args {
            assert!(
                word.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-+/=".contains(c)),
                "{word}"
            );
        }
    }

    #[test]
    fn values_reach_the_script_only_as_base64() {
        let evil = "'; Remove-Item C:\\ -Recurse; '$(calc)";
        let op = windows_exec_op(
            &WindowsCommand::Program {
                program: evil,
                args: &[evil.into()],
            },
            Some(evil),
            &[("NAME".into(), evil.into())],
        );
        let script = script_of(&op);
        assert!(!script.contains("calc"), "{script}");
        assert!(script.contains("$envs[(D 'TkFNRQ==')] = (D '"));
        assert!(script.ends_with(WINDOWS_EXEC_WRAPPER));
        assert!(script.contains("$script = $null"));
        // Output is UTF-8: the console code page is switched before the start.
        let utf8 = WINDOWS_EXEC_WRAPPER.find("UTF8Encoding").unwrap();
        assert!(utf8 < WINDOWS_EXEC_WRAPPER.find("Process]::Start").unwrap());

        let ps = windows_exec_op(&WindowsCommand::PowerShell { script: evil }, None, &[]);
        let script = script_of(&ps);
        assert!(!script.contains("calc"));
        assert!(script.contains("$prog = ''"));
        assert!(!script.contains("$script = $null"));
    }

    #[test]
    fn transfer_scripts_carry_tar_arguments() {
        let up = script_of(&windows_upload_op(r"C:\my dir"));
        let tar = base64_encode(br#"-x -f - -C "C:\my dir""#);
        assert!(up.contains(&format!("$tarArgs = (D '{tar}')")), "{up}");
        assert!(up.contains("$path = $null"));

        let down = script_of(&windows_download_op(r"C:\", "-x y"));
        let tar = base64_encode(br#"-c -f - -C C:\ -- "-x y""#);
        assert!(down.contains(&format!("$tarArgs = (D '{tar}')")), "{down}");
        let path = base64_encode(br"C:\-x y");
        assert!(down.contains(&format!("$path = (D '{path}')")), "{down}");
        assert!(down.contains("$parent = $null"));
    }

    #[test]
    fn splits_windows_guest_paths() {
        let ok = |p: &str, parent: &str, name: &str| {
            assert_eq!(
                split_windows_guest_path(p).unwrap(),
                (parent.to_owned(), name.to_owned()),
                "{p}"
            )
        };
        ok("file.txt", ".", "file.txt");
        ok(r"dir\sub\", r"dir", "sub");
        ok("dir/sub/f", r"dir\sub", "f");
        ok(r"C:\x", r"C:\", "x");
        ok("C:/Users/avm/it's $x.txt", r"C:\Users\avm", "it's $x.txt");
        ok(r"\top", r"\", "top");
        ok(r"\\server\share\f", r"\\server\share", "f");
        for p in [
            "", r"C:\", "C:", "/", r"a\..", r"a\.", "a\nb", "C:x", "a/b*", "a/\"q\"",
        ] {
            assert!(split_windows_guest_path(p).is_err(), "{p:?}");
        }
    }
}
