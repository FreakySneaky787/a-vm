// SPDX-License-Identifier: Apache-2.0

//! Setting the password of a guest account, so that a person can log in at
//! the console of a VM made from a template (whose account has no usable
//! password: Linux templates lock it, Windows templates set a random one).
//!
//! The password never appears in a command line, on the host or in the
//! guest:
//! - Linux: the session runs `sudo -n chpasswd`, and the line
//!   `user:password` is the session's stdin ([`linux_password_input`]). The
//!   template account has passwordless `sudo`.
//! - Windows: the script that [`windows_set_password_op`] builds reaches
//!   [`crate::WINDOWS_BOOTSTRAP`] as base64 on the session's stdin, like
//!   every Windows operation, and the bootstrap runs it in its own process.
//!   It holds the user name and the password as base64 and sets the
//!   password with `Set-LocalUser`.

use crate::exec::GuestCommand;
use crate::winops::{WindowsOp, windows_script_op};

/// Longest password accepted; Windows' own limit is 127 characters.
pub const MAX_PASSWORD_CHARS: usize = 127;

/// Checks a password for a guest account: 1 to [`MAX_PASSWORD_CHARS`]
/// characters and no control characters (a line break would end the line
/// `chpasswd` reads).
pub fn check_guest_password(password: &str) -> Result<(), String> {
    if password.is_empty() {
        return Err("the password is empty".into());
    }
    if password.chars().count() > MAX_PASSWORD_CHARS {
        return Err(format!(
            "the password is longer than {MAX_PASSWORD_CHARS} characters"
        ));
    }
    if password.chars().any(char::is_control) {
        return Err("the password cannot contain control characters or line breaks".into());
    }
    Ok(())
}

/// The Linux guest command; its stdin is [`linux_password_input`].
pub fn linux_set_password_command() -> GuestCommand {
    GuestCommand::new("sudo", &["-n", "chpasswd"])
}

/// What the Linux command reads: one `user:password` line.
pub fn linux_password_input(user: &str, password: &str) -> Vec<u8> {
    format!("{user}:{password}\n").into_bytes()
}

/// Sets the password of the local account `user` in a Windows guest, for
/// good: by itself, Windows wants a new one after 42 days. Exit code 0 on
/// success; 1 with the reason on stderr otherwise.
pub fn windows_set_password_op(user: &str, password: &str) -> WindowsOp {
    windows_script_op(
        [("user", user), ("password", password)],
        WINDOWS_SET_PASSWORD,
    )
}

const WINDOWS_SET_PASSWORD: &str = r#"$ErrorActionPreference = 'Stop'
try {
  $secret = New-Object Security.SecureString
  foreach ($one in $password.ToCharArray()) { $secret.AppendChar($one) }
  Set-LocalUser -Name $user -Password $secret -PasswordNeverExpires $true
} catch {
  [Console]::Error.WriteLine("avm-password: $($_.Exception.Message)")
  exit 1
}
exit 0
"#;

/// A PowerShell script that gives the session's own account a password
/// nobody knows, before the guest becomes a template (ADR-0038). It is made
/// up in the guest and leaves it nowhere.
pub fn windows_forget_password_script() -> &'static str {
    r#"$bytes = New-Object byte[] 32
[Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($bytes)
# Both cases, a digit and a sign, whatever the guest's rules ask for.
$text = 'Aa1-' + [Convert]::ToBase64String($bytes)
Set-LocalUser -Name $env:USERNAME -Password (ConvertTo-SecureString $text -AsPlainText -Force)
"#
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords_are_checked() {
        assert!(check_guest_password("avmtest1").is_ok());
        assert!(check_guest_password("Pässwört mit Leerzeichen: 1!").is_ok());
        assert!(check_guest_password(&"x".repeat(127)).is_ok());
        assert!(check_guest_password("").is_err());
        assert!(check_guest_password(&"x".repeat(128)).is_err());
        assert!(check_guest_password("two\nlines").is_err());
        assert!(check_guest_password("tab\there").is_err());
        assert!(check_guest_password("nul\0").is_err());
    }

    #[test]
    fn the_linux_password_goes_to_stdin_only() {
        let cmd = linux_set_password_command();
        assert_eq!(cmd.program, "sudo");
        assert_eq!(cmd.args, ["-n", "chpasswd"]);
        assert_eq!(linux_password_input("avm", "a:b c"), b"avm:a:b c\n");
    }

    #[test]
    fn the_windows_password_is_in_no_script() {
        let secret = "'; Remove-Item C:\\ -Recurse; '$(calc)";
        let op = windows_set_password_op("avm", secret);
        // The command line is the fixed bootstrap: no value in it.
        assert!(!op.command.args.join(" ").contains("calc"));
        let (script, values) = crate::winops::sent(&op);
        assert!(script.ends_with(WINDOWS_SET_PASSWORD));
        assert_eq!(values["user"], "avm");
        assert_eq!(values["password"], secret);
        let (same, _) = crate::winops::sent(&windows_set_password_op("x", "y"));
        assert_eq!(script, same);
    }
}
