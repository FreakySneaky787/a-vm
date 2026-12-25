// SPDX-License-Identifier: Apache-2.0

//! The desktop of a Windows guest (ADR-0043): opening it for the account
//! that A-VM uses, and starting programs on it.
//!
//! An SSH session has no desktop: a program that it starts shows no window
//! and ends with it. So both operations are scripts ([`crate::winops`]) that
//! work together with the desktop's own session:
//! - [`windows_login_op`] checks or sets the password, says `ready`, and
//!   watches until the desktop is open. The password is typed from outside,
//!   at the VM's keyboard.
//! - [`windows_open_op`] lets the Task Scheduler start a second script on
//!   the desktop, which starts the program. The task is removed at once; the
//!   program keeps running.
//!
//! The desktop is open when the account's `explorer` runs in a session
//! without `LogonUI`: while a session is locked, or still greets, `LogonUI`
//! runs in it.

use crate::winops::{
    SET_VALUES, WindowsOp, env_values, values_line, windows_command_line, windows_script_op,
};

/// Exit codes of the scripts, besides 0 and 1 (anything else that failed,
/// with the reason on stderr).
pub const LOGIN_WRONG_PASSWORD: i32 = 3;
pub const LOGIN_NOT_OPENED: i32 = 4;
pub const LOGIN_CLOSED: i32 = 5;
pub const LOGIN_OTHER_ACCOUNT: i32 = 6;
pub const OPEN_NO_DESKTOP: i32 = 3;
pub const OPEN_REFUSED: i32 = 127;

/// What the login script does about the password.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LoginPassword<'a> {
    /// Nothing: it only looks whether the desktop is open
    /// ([`LOGIN_CLOSED`]).
    Look,
    /// It is the account's; another one ends with [`LOGIN_WRONG_PASSWORD`].
    Check(&'a str),
    /// The account gets it.
    Set(&'a str),
}

/// A line that the login script prints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginLine {
    /// The desktop was open already; the script changed nothing.
    WasOpen,
    /// The password can be typed.
    Ready,
}

/// What became of a program that was to start on the desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Started {
    /// The process, if Windows named one: a document may have gone to a
    /// program that ran already.
    pub pid: Option<u32>,
    /// It has not started yet, probably because Windows asks something on
    /// the screen first.
    pub asks: bool,
}

/// `IsOpen`: whether the desktop of the session's own account is open.
/// `Shell`: its `explorer`, also while the desktop is locked.
/// `OtherAccount`: whether somebody else is logged in at the screen, so that
/// the keyboard would reach their programs.
const IS_OPEN: &str = r#"function OtherAccount {
  $me = "$env:COMPUTERNAME\$env:USERNAME"
  $others = @(Get-Process -Name explorer -IncludeUserName -ErrorAction SilentlyContinue |
    Where-Object { $_.SessionId -ne 0 -and $_.UserName -and $_.UserName -ne $me })
  if ($others.Count -eq 0) { return $false }
  Add-Type -Namespace Avm -Name Sessions -MemberDefinition (
    '[DllImport("kernel32.dll")] public static extern uint WTSGetActiveConsoleSessionId();')
  $screen = [Avm.Sessions]::WTSGetActiveConsoleSessionId()
  return @($others | Where-Object { $_.SessionId -eq $screen }).Count -gt 0
}
function Shell {
  $me = "$env:COMPUTERNAME\$env:USERNAME"
  return @(Get-Process -Name explorer -IncludeUserName -ErrorAction SilentlyContinue |
    Where-Object { $_.SessionId -ne 0 -and $_.UserName -eq $me })
}
function IsOpen {
  $shell = @(Shell)
  if ($shell.Count -eq 0) { return $false }
  $guard = @(Get-Process -Name LogonUI -ErrorAction SilentlyContinue |
    Where-Object { $_.SessionId -eq $shell[0].SessionId })
  return $guard.Count -eq 0
}
"#;

const LOGIN: &str = r#"$ErrorActionPreference = 'Stop'
function Say([string]$line) { [Console]::Out.WriteLine("avm-login: $line"); [Console]::Out.Flush() }
try {
  if (OtherAccount) { exit 6 }
  if (IsOpen) { Say 'open'; exit 0 }
  # Templates from before 2026-12-24 have one automatic login left, which
  # their VMs do at the first start. A new password now would spoil it.
  $logon = Get-ItemProperty -Path 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon'
  if ($logon.AutoAdminLogon -eq '1' -and $null -ne $logon.AutoLogonCount -and @(Shell).Count -eq 0) {
    $watch = [Diagnostics.Stopwatch]::StartNew()
    while ($watch.Elapsed.TotalSeconds -lt 40) {
      if (IsOpen) { Say 'open'; exit 0 }
      Start-Sleep -Milliseconds 300
    }
  }
  if ($mode -eq 'look') { exit 5 }
  if ($mode -eq 'check') {
    Add-Type -AssemblyName System.DirectoryServices.AccountManagement
    $machine = New-Object DirectoryServices.AccountManagement.PrincipalContext 'Machine'
    if (-not $machine.ValidateCredentials($env:USERNAME, $password)) { exit 3 }
  } else {
    $secret = New-Object Security.SecureString
    foreach ($one in $password.ToCharArray()) { $secret.AppendChar($one) }
    Set-LocalUser -Name $env:USERNAME -Password $secret -PasswordNeverExpires $true
  }
  # A plain background keeps the pictures of the screen small, and a screen
  # that stays on keeps them from going black. The login does not depend on
  # either. After the first time, both are up to the user.
  try {
    $own = 'HKCU:\Software\A-VM'
    if ($null -eq (Get-ItemProperty -Path $own -Name DesktopPrepared -ErrorAction SilentlyContinue)) {
      & "$env:SystemRoot\System32\powercfg.exe" /change monitor-timeout-ac 0
      & "$env:SystemRoot\System32\powercfg.exe" /change standby-timeout-ac 0
      Set-ItemProperty -Path 'HKCU:\Control Panel\Desktop' -Name WallPaper -Value ''
      Set-ItemProperty -Path 'HKCU:\Control Panel\Colors' -Name Background -Value '0 78 152'
      $papers = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Explorer\Wallpapers'
      $cloud = 'HKCU:\Software\Policies\Microsoft\Windows\CloudContent'
      foreach ($key in $papers, $cloud, $own) {
        if (-not (Test-Path -LiteralPath $key)) { [void](New-Item -Path $key -Force) }
      }
      Set-ItemProperty -Path $papers -Name BackgroundType -Value 1 -Type DWord
      Set-ItemProperty -Path $cloud -Name DisableSpotlightCollectionOnDesktop -Value 1 -Type DWord
      Set-ItemProperty -Path $own -Name DesktopPrepared -Value 1 -Type DWord
    }
  } catch {}
  Say 'ready'
  $watch = [Diagnostics.Stopwatch]::StartNew()
  while ($watch.Elapsed.TotalSeconds -lt [int]$limit) {
    if (OtherAccount) { exit 6 }
    if (IsOpen) { exit 0 }
    Start-Sleep -Milliseconds 300
  }
  exit 4
} catch {
  [Console]::Error.WriteLine("avm-login: $($_.Exception.Message)")
  exit 1
}
"#;

/// The beginning of the script on the desktop: the values come from a file
/// next to it.
const OPENER_START: &str = r#"$out = Join-Path $PSScriptRoot 'result.txt'
$line = [IO.File]::ReadAllText((Join-Path $PSScriptRoot 'values.txt'))
"#;

/// Starts `$prog` from the desktop's session, and writes the outcome next to
/// itself. The shell starts it, as a double click would: it also opens
/// documents, and a program that wants more rights gets Windows' question.
///
/// Windows lets a new window come to the front only if the program in front
/// started it, or the one that had the last input. This script is neither,
/// so the window stayed behind and what was typed next went nowhere. A mouse
/// movement by nothing makes it the one with the last input, and it passes
/// the right on.
const OPENER: &str = r#"try {
  foreach ($k in $envs.Keys) { [Environment]::SetEnvironmentVariable($k, $envs[$k]) }
  $dir = [IO.Path]::GetFullPath([IO.Path]::Combine($env:USERPROFILE, $cwd))
  if (-not [IO.Directory]::Exists($dir)) { throw "${cwd}: no such directory" }
  $i = New-Object Diagnostics.ProcessStartInfo
  $i.FileName = $prog
  $i.Arguments = $cmdArgs
  $i.WorkingDirectory = $dir
  $i.UseShellExecute = $true
  try {
    Add-Type -Namespace Avm -Name Front -MemberDefinition (
      '[DllImport("user32.dll")] public static extern void mouse_event(uint f, int x, int y, uint d, UIntPtr e);' +
      '[DllImport("user32.dll")] public static extern bool AllowSetForegroundWindow(int pid);')
    [Avm.Front]::mouse_event(1, 0, 0, 0, [UIntPtr]::Zero)
    [void][Avm.Front]::AllowSetForegroundWindow(-1)
  } catch {}
  [IO.File]::WriteAllText((Join-Path $PSScriptRoot 'began.txt'), '')
  $p = [Diagnostics.Process]::Start($i)
  $text = 'started'
  if ($null -ne $p) { try { $text = "started $($p.Id)" } catch {} }
} catch {
  $e = $_.Exception
  while ($null -ne $e.InnerException) { $e = $e.InnerException }
  $text = "refused $($e.Message)"
}
try {
  [IO.File]::WriteAllText("$out.new", $text, (New-Object Text.UTF8Encoding $false))
  [IO.File]::Move("$out.new", $out)
} catch {}
"#;

const OPEN: &str = r#"$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
try { [Console]::OutputEncoding = New-Object Text.UTF8Encoding $false } catch {}
$name = 'avm-open-' + [guid]::NewGuid().ToString('N')
$dir = Join-Path ([IO.Path]::GetTempPath()) $name
$task = $null
try {
  if ((OtherAccount) -or -not (IsOpen)) { exit 3 }
  [void][IO.Directory]::CreateDirectory($dir)
  [IO.File]::WriteAllText("$dir\open.ps1", $opener, (New-Object Text.UTF8Encoding $true))
  [IO.File]::WriteAllText("$dir\values.txt", $values)
  # conhost keeps the script's own window away.
  $action = New-ScheduledTaskAction -Execute "$env:SystemRoot\System32\conhost.exe" -Argument (
    '--headless "' + $env:SystemRoot + '\System32\WindowsPowerShell\v1.0\powershell.exe" -NoLogo ' +
    '-NoProfile -NonInteractive -ExecutionPolicy Bypass -File "' + $dir + '\open.ps1"')
  $who = New-ScheduledTaskPrincipal -UserId "$env:COMPUTERNAME\$env:USERNAME" -LogonType Interactive -RunLevel Limited
  # 5 is the normal priority; a task's default is below it.
  $how = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -Priority 5
  $task = Register-ScheduledTask -TaskName $name -Action $action -Principal $who -Settings $how
  Start-ScheduledTask -TaskName $name
  $watch = [Diagnostics.Stopwatch]::StartNew()
  while (-not [IO.File]::Exists("$dir\result.txt")) {
    $seconds = $watch.Elapsed.TotalSeconds
    if ([IO.File]::Exists("$dir\began.txt")) {
      $asked = $seconds -gt 3 -and
        @(Get-Process -Name consent -ErrorAction SilentlyContinue).Count -gt 0
      if ($asked -or $seconds -gt 20) { [Console]::Out.WriteLine('avm-open: asks'); exit 0 }
    } elseif ($seconds -gt 30) {
      Stop-ScheduledTask -TaskName $name
      throw 'the desktop did not answer'
    }
    Start-Sleep -Milliseconds 100
  }
  $text = [IO.File]::ReadAllText("$dir\result.txt")
  if ($text.StartsWith('refused ')) {
    [Console]::Error.WriteLine($text.Substring(8)); exit 127
  }
  [Console]::Out.WriteLine("avm-open: $text"); exit 0
} catch {
  [Console]::Error.WriteLine("avm-open: $($_.Exception.Message)"); exit 1
} finally {
  if ($null -ne $task) {
    try { Unregister-ScheduledTask -TaskName $name -Confirm:$false } catch {}
  }
  Remove-Item -LiteralPath $dir -Recurse -Force -ErrorAction SilentlyContinue
}
"#;

/// Opens the desktop of the session's own account; prints a
/// [`LoginLine`], and after `ready` watches at most `limit_secs`.
pub fn windows_login_op(password: LoginPassword<'_>, limit_secs: u32) -> WindowsOp {
    let (mode, password) = match password {
        LoginPassword::Look => ("look", ""),
        LoginPassword::Check(password) => ("check", password),
        LoginPassword::Set(password) => ("set", password),
    };
    windows_script_op(
        [
            ("mode", mode),
            ("password", password),
            ("limit", &limit_secs.to_string()),
        ],
        &format!("{IS_OPEN}{LOGIN}"),
    )
}

/// A line of the login script's output.
pub fn login_line(line: &str) -> Option<LoginLine> {
    match line.trim_end().strip_prefix("avm-login: ")? {
        "open" => Some(LoginLine::WasOpen),
        "ready" => Some(LoginLine::Ready),
        _ => None,
    }
}

/// Starts a program, or opens a document, on the open desktop. Prints what
/// [`started_line`] reads.
pub fn windows_open_op(
    program: &str,
    args: &[String],
    cwd: Option<&str>,
    env: &[(String, String)],
) -> WindowsOp {
    let program = shell_name(program);
    let args = windows_command_line(args);
    let env = env_values(env);
    let values = [
        ("prog", program.as_str()),
        ("cmdArgs", &args),
        ("cwd", cwd.unwrap_or_default()),
    ];
    let env = env.iter().map(|(name, value)| (name.as_str(), *value));
    let values = values_line(values.into_iter().chain(env));
    windows_script_op([("values", values.as_str())], &open_script())
}

/// Windows' shell, which starts the program, finds no file whose path is
/// written with `/`. An address such as `https://…` stays as it is.
fn shell_name(program: &str) -> String {
    let scheme = program.split_once(':').map_or("", |(scheme, _)| scheme);
    // One letter is a drive.
    if scheme.len() > 1 {
        return program.to_owned();
    }
    program.replace('/', "\\")
}

/// The script for the desktop's session goes into the other one as it is:
/// it has no `'@` at the start of a line.
fn open_script() -> String {
    format!("{IS_OPEN}$opener = @'\n{OPENER_START}{SET_VALUES}{OPENER}'@\n{OPEN}")
}

/// The outcome in the open script's output.
pub fn started_line(output: &str) -> Option<Started> {
    let line = output
        .lines()
        .find_map(|l| l.trim_end().strip_prefix("avm-open: "))?;
    let started = |pid, asks| Some(Started { pid, asks });
    match line.split_once(' ') {
        None if line == "asks" => started(None, true),
        None if line == "started" => started(None, false),
        Some(("started", pid)) => started(Some(pid.parse().ok()?), false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::winops::sent;

    #[test]
    fn the_password_is_never_part_of_the_login_script() {
        let secret = "'; Remove-Item C:\\ -Recurse; '$(calc)";
        let (script, look) = sent(&windows_login_op(LoginPassword::Look, 90));
        assert_eq!((&*look["mode"], &*look["password"]), ("look", ""));
        assert_eq!(look["limit"], "90");
        for (password, mode) in [
            (LoginPassword::Check(secret), "check"),
            (LoginPassword::Set(secret), "set"),
        ] {
            let op = windows_login_op(password, 90);
            assert!(!op.command.args.join(" ").contains("calc"));
            let (same, values) = sent(&op);
            assert_eq!(same, script, "the script is always the same");
            assert_eq!((&*values["mode"], &*values["password"]), (mode, secret));
        }
        // Without a password it changes nothing.
        let ends = script.find("if ($mode -eq 'look') { exit 5 }").unwrap();
        // Nothing is done while somebody else's desktop is on the screen.
        let other = script.find("if (OtherAccount) { exit 6 }").unwrap();
        assert!(other < script.find("Say 'open'").unwrap());
        // Nor when somebody logs in while the password is typed.
        let ready = script.find("Say 'ready'").unwrap();
        assert!(script[ready..].contains("if (OtherAccount) { exit 6 }"));
        // The background is the user's after the first time.
        let first = script.find("DesktopPrepared -ErrorAction").unwrap();
        assert!(ends < first && first < script.find("WallPaper").unwrap());
        // An automatic login that is under way is waited for before that.
        assert!(script.find("AutoLogonCount").unwrap() < ends);
        assert!(ends < script.find("Set-LocalUser").unwrap());
        assert!(ends < script.find("Set-ItemProperty").unwrap());
    }

    #[test]
    fn the_lines_of_the_login_script_are_read() {
        assert_eq!(login_line("avm-login: open"), Some(LoginLine::WasOpen));
        assert_eq!(login_line("avm-login: ready\r"), Some(LoginLine::Ready));
        assert_eq!(login_line("ready"), None);
        assert_eq!(login_line("avm-login: nonsense"), None);
    }

    #[test]
    fn a_program_and_its_values_are_in_no_script_and_no_task() {
        let env = [("TOKEN".to_owned(), "s3cret'".to_owned())];
        let args = ["C:\\my file.txt".to_owned(), "a'b".to_owned()];
        let op = windows_open_op("notepad.exe", &args, Some("work"), &env);
        let (script, values) = sent(&op);
        // The script on the desktop reads them from a line in a file.
        assert_eq!(values.len(), 1);
        let line = values["values"].as_bytes().to_vec();
        let values = crate::winops::values_of(std::str::from_utf8(&line).unwrap());
        assert_eq!(values["prog"], "notepad.exe");
        assert_eq!(values["cmdArgs"], "\"C:\\my file.txt\" a'b");
        assert_eq!(values["cwd"], "work");
        assert_eq!(values["env.TOKEN"], "s3cret'");
        let (same, _) = sent(&windows_open_op("a.exe", &[], None, &[]));
        assert_eq!(same, script, "the script is always the same");
        assert!(script.contains("if ((OtherAccount) -or -not (IsOpen)) { exit 3 }"));
        // Without a sign of life from the desktop, nothing asks there.
        assert!(script.contains("'began.txt')"));
        assert!(script.contains("throw 'the desktop did not answer'"));
    }

    /// Suites write paths with `/`, and Windows' shell finds no `a/b.exe`.
    #[test]
    fn a_program_may_be_written_with_slashes() {
        let sent_as = |program: &str| {
            let (_, values) = sent(&windows_open_op(program, &[], None, &[]));
            crate::winops::values_of(&values["values"])["prog"].clone()
        };
        assert_eq!(sent_as("target/release/app.exe"), r"target\release\app.exe");
        assert_eq!(sent_as("C:/Tools/a.exe"), r"C:\Tools\a.exe");
        for same in ["https://example.org/a", "ms-settings:display", "app.exe"] {
            assert_eq!(sent_as(same), same);
        }
    }

    #[test]
    fn the_outcome_of_a_start_is_read() {
        let started = |pid, asks| Some(Started { pid, asks });
        assert_eq!(
            started_line("avm-open: started 4711\r\n"),
            started(Some(4711), false)
        );
        assert_eq!(started_line("avm-open: started\r\n"), started(None, false));
        assert_eq!(started_line("avm-open: asks\r\n"), started(None, true));
        assert_eq!(started_line("something\n"), None);
        assert_eq!(started_line(""), None);
    }
}
