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
//! runs. That script is the same for every call of an operation. It reads the
//! values (program, arguments, paths, environment, passwords) from a second
//! line, so no value is ever parsed as PowerShell, and none is part of a
//! script's text: Windows PowerShell writes the text of scripts that look
//! suspicious to it into the guest's event log, where it stays (2026-12-24).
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

/// Start of every script: `$line` becomes the second line of the session's
/// stdin, read byte by byte like the first.
const READ_LINE: &str = r#"$m = New-Object IO.MemoryStream
while (($c = $s.ReadByte()) -ge 0 -and $c -ne 10) { $m.WriteByte($c) }
$line = [Text.Encoding]::ASCII.GetString($m.ToArray())
"#;

/// Sets the variables that a [`values_line`] in `$line` names, and `$envs`.
/// No cmdlet gets a value: a guest can log what its cmdlets are given.
pub(crate) const SET_VALUES: &str = r#"$envs = @{}
foreach ($one in $line.Split(' ')) {
  $at = $one.IndexOf(':')
  if ($at -lt 1) { continue }
  $text = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($one.Substring($at + 1)))
  $name = $one.Substring(0, $at)
  if ($name.StartsWith('env.')) { $envs[$name.Substring(4)] = $text }
  else { $ExecutionContext.SessionState.PSVariable.Set($name, $text) }
}
"#;

/// Runs the PowerShell script `$script`, or else `$prog $cmdArgs`, in `$cwd`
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
  try {
    # Windows looks for a program at a relative path in the folder of this
    # script, not in that of the command. The ending .exe may be left out.
    if ($cwd -ne '' -and $prog -match '[\\/]' -and -not [IO.Path]::IsPathRooted($prog)) {
      $there = [IO.Path]::GetFullPath([IO.Path]::Combine($i.WorkingDirectory, $prog))
      foreach ($f in "$there.exe", $there) { if ([IO.File]::Exists($f)) { $i.FileName = $f } }
    }
    $p = [Diagnostics.Process]::Start($i)
  } catch {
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

/// A Windows guest operation: the SSH command, and the two lines (script and
/// values) to write to the session's stdin before anything else.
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

/// The values of a script, by the names of their PowerShell variables, on
/// one line that [`SET_VALUES`] reads. The name of an environment variable
/// has `env.` in front of it.
pub(crate) fn values_line<'a>(values: impl IntoIterator<Item = (&'a str, &'a str)>) -> String {
    let one = |(name, value): (&str, &str)| {
        debug_assert!(
            name.chars()
                .all(|c| c.is_ascii_alphanumeric() || "._".contains(c))
        );
        format!("{name}:{}", base64_encode(value.as_bytes()))
    };
    values.into_iter().map(one).collect::<Vec<_>>().join(" ")
}

/// The names and values of environment variables, for a [`values_line`].
pub(crate) fn env_values(env: &[(String, String)]) -> Vec<(String, &str)> {
    env.iter()
        .map(|(name, value)| (format!("env.{name}"), value.as_str()))
        .collect()
}

/// An operation that runs `body` with these values as variables.
pub(crate) fn windows_script_op<'a>(
    values: impl IntoIterator<Item = (&'a str, &'a str)>,
    body: &str,
) -> WindowsOp {
    let script = format!("{READ_LINE}{SET_VALUES}{body}");
    let values = values_line(values);
    let header = format!("{}\n{values}\n", base64_encode(script.as_bytes())).into_bytes();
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
    let joined;
    let mut values = match command {
        WindowsCommand::Program { program, args } => {
            joined = windows_command_line(args);
            vec![("prog", *program), ("cmdArgs", &joined)]
        }
        WindowsCommand::PowerShell { script } => vec![("script", *script)],
    };
    values.push(("cwd", cwd.unwrap_or_default()));
    let env = env_values(env);
    values.extend(env.iter().map(|(name, value)| (name.as_str(), *value)));
    windows_script_op(values, WINDOWS_EXEC_WRAPPER)
}

/// `what` is `parent` or `path` with its value.
fn tar_op(what: (&str, &str), tar_args: &[String]) -> WindowsOp {
    let args = windows_command_line(tar_args);
    windows_script_op([what, ("tarArgs", &args)], WINDOWS_TAR_WRAPPER)
}

/// Unpacks an upload's tar stream (the session's stdin after the header)
/// in `parent`, creating it first.
pub fn windows_upload_op(parent: &str) -> WindowsOp {
    let args = ["-x", "-f", "-", "-C", parent].map(String::from);
    tar_op(("parent", parent), &args)
}

/// Packs `name` inside `parent` as a tar stream on stdout.
pub fn windows_download_op(parent: &str, name: &str) -> WindowsOp {
    let path = if parent.ends_with(['\\', '/']) {
        format!("{parent}{name}")
    } else {
        format!("{parent}\\{name}")
    };
    let args = ["-c", "-f", "-", "-C", parent, "--", name].map(String::from);
    tar_op(("path", &path), &args)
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

/// What a guest gets from `op`: the script, and its values by name.
#[cfg(test)]
pub(crate) fn sent(op: &WindowsOp) -> (String, std::collections::BTreeMap<String, String>) {
    let decode = |b64: &str| {
        String::from_utf8(crate::encoding::base64_decode(b64).expect("base64")).unwrap()
    };
    let text = std::str::from_utf8(&op.header).unwrap();
    let lines: Vec<&str> = text.split('\n').collect();
    let [script, values, ""] = lines[..] else {
        panic!("not two lines: {text}")
    };
    (decode(script), values_of(values))
}

/// The values on a line that [`values_line`] made.
#[cfg(test)]
pub(crate) fn values_of(line: &str) -> std::collections::BTreeMap<String, String> {
    let one = |one: &str| {
        let (name, value) = one.split_once(':').expect("name:value");
        let value = crate::encoding::base64_decode(value).expect("base64");
        (name.to_owned(), String::from_utf8(value).unwrap())
    };
    line.split(' ').map(one).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn values_never_become_part_of_a_script() {
        // Windows PowerShell writes the whole text of a script that looks
        // suspicious to it into the guest's event log.
        let evil = "'; Remove-Item C:\\ -Recurse; '$(calc)";
        let program = WindowsCommand::Program {
            program: evil,
            args: &[evil.into()],
        };
        let env = [("NAME".to_owned(), evil.to_owned())];
        let (script, values) = sent(&windows_exec_op(&program, Some(evil), &env));
        assert!(script.ends_with(WINDOWS_EXEC_WRAPPER));
        assert_eq!(values["prog"], evil);
        assert_eq!(values["cmdArgs"], windows_quote_arg(evil));
        assert_eq!(values["cwd"], evil);
        assert_eq!(values["env.NAME"], evil);
        assert_eq!(values.len(), 4);
        // Output is UTF-8: the console code page is switched before the start.
        // A program at a relative path is looked for in the command's folder,
        // before it starts.
        let there = WINDOWS_EXEC_WRAPPER.find("$i.FileName = $f").unwrap();
        assert!(there < WINDOWS_EXEC_WRAPPER.find("Process]::Start").unwrap());
        let utf8 = WINDOWS_EXEC_WRAPPER.find("UTF8Encoding").unwrap();
        assert!(utf8 < WINDOWS_EXEC_WRAPPER.find("Process]::Start").unwrap());

        let run = WindowsCommand::PowerShell { script: evil };
        let (same, values) = sent(&windows_exec_op(&run, None, &[]));
        assert_eq!(same, script, "the script is always the same");
        assert_eq!(values["script"], evil);
        assert_eq!(values["cwd"], "");
        assert_eq!(values.len(), 2);
    }

    #[test]
    fn transfer_scripts_carry_tar_arguments() {
        let (up, values) = sent(&windows_upload_op(r"C:\my dir"));
        assert_eq!(values["tarArgs"], r#"-x -f - -C "C:\my dir""#);
        assert_eq!(values["parent"], r"C:\my dir");
        assert_eq!(values.len(), 2, "no path");

        let (down, values) = sent(&windows_download_op(r"C:\", "-x y"));
        assert_eq!(values["tarArgs"], r#"-c -f - -C C:\ -- "-x y""#);
        assert_eq!(values["path"], r"C:\-x y");
        assert_eq!(values.len(), 2, "no parent");
        assert_eq!(up, down);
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
