// SPDX-License-Identifier: Apache-2.0

//! Guest integration for A-VM.
//!
//! - cloud-init NoCloud seed generation for Linux test guests;
//! - unattended-install media for Windows test templates;
//! - guest command channels: OpenSSH (via the host's `ssh` client) and the
//!   QEMU Guest Agent. Commands always run inside the guest.

pub mod cloudinit;
pub mod encoding;
pub mod exec;
pub mod password;
pub mod qga;
pub mod serialshell;
pub mod ssh;
pub mod tar;
pub mod testnet;
pub mod windesktop;
pub mod windows;
pub mod winops;

pub use cloudinit::{
    NoCloudSeed, SEED_LABEL, Seal, SeedError, SshProvisioning, sealed_marker, write_seed_files,
};
pub use exec::{GuestCommand, GuestCommandResult};
pub use password::{
    MAX_PASSWORD_CHARS, check_guest_password, linux_password_input, linux_set_password_command,
    windows_forget_password_script, windows_set_password_op,
};
pub use ssh::{
    LINUX_BASH_WRAPPER, LINUX_EXEC_WRAPPER, SshKeyPair, SshTarget, find_openssh_tool,
    generate_ed25519, is_env_name, linux_download_command, linux_exec_command, linux_seal_command,
    linux_upload_command, remote_command_line, split_guest_path, write_known_hosts,
};
pub use windesktop::{
    LOGIN_CLOSED, LOGIN_NOT_OPENED, LOGIN_OTHER_ACCOUNT, LOGIN_WRONG_PASSWORD, LoginLine,
    LoginPassword, OPEN_NO_DESKTOP, OPEN_REFUSED, Started, login_line, started_line,
    windows_login_op, windows_open_op,
};
pub use windows::{WindowsUnattend, write_setup_files};
pub use winops::{
    WINDOWS_BOOTSTRAP, WINDOWS_EXEC_WRAPPER, WINDOWS_NO_GIT_BASH, WindowsCommand, WindowsOp,
    split_windows_guest_path, windows_bash_script, windows_command_line, windows_download_op,
    windows_exec_op, windows_powershell_script, windows_quote_arg, windows_upload_op,
};
