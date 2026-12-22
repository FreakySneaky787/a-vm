// SPDX-License-Identifier: Apache-2.0

//! Starting `avmd` on Windows without handing it the client's standard
//! handles (ADR-0022).
//!
//! `CreateProcess`, which Rust's `Command::spawn` uses, gives a child every
//! inheritable handle of its parent, not only the ones set as its stdio. A
//! client started with a pipe as stdout (`avm vm list | grep x` in a shell)
//! therefore handed the write end of that pipe to the `avmd` it started, and
//! the reader saw no end of file until that `avmd` exited, minutes later.
//!
//! [`spawn_without_std_handles`] clears the inherit flag of the client's
//! standard handles while it spawns, and restores it afterwards. `avmd` gets
//! the stdio set on the `Command` (Rust duplicates those as inheritable for
//! the child), so nothing it needs is lost.
//!
//! This module and `avm-qemu/src/job.rs` are the only ones allowed to use
//! `unsafe` (ADR-0009, ADR-0022). Every `unsafe` block is a single Win32
//! call on a handle the process owns.

#![allow(unsafe_code)]

use std::io;
use std::os::windows::io::{AsRawHandle, RawHandle};
use std::process::{Child, Command};

use windows_sys::Win32::Foundation::{
    GetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation,
};

/// Spawns `command` while the client's stdin, stdout and stderr are not
/// inheritable.
///
/// Handles that were inheritable become inheritable again afterwards, also
/// when the spawn fails. Another thread spawning at the same moment with
/// inherited stdio is unaffected: Rust duplicates a child's stdio handles
/// as inheritable itself.
pub(crate) fn spawn_without_std_handles(command: &mut Command) -> io::Result<Child> {
    let mut cleared: Vec<RawHandle> = Vec::new();
    for handle in std_handles() {
        if cleared.contains(&handle) {
            continue; // stdout and stderr are often the same handle
        }
        if is_inheritable(handle) && set_inheritable(handle, false) {
            cleared.push(handle);
        }
    }
    let child = command.spawn();
    for handle in cleared {
        set_inheritable(handle, true);
    }
    child
}

/// The process's standard handles that are set.
fn std_handles() -> Vec<RawHandle> {
    [
        io::stdin().as_raw_handle(),
        io::stdout().as_raw_handle(),
        io::stderr().as_raw_handle(),
    ]
    .into_iter()
    // Null: no handle. -1 (INVALID_HANDLE_VALUE) is also what
    // GetCurrentProcess returns, so it must never be passed on.
    .filter(|h| !h.is_null() && *h as isize != -1)
    .collect()
}

fn is_inheritable(handle: RawHandle) -> bool {
    let mut flags = 0u32;
    // SAFETY: `handle` is one of this process's standard handles, which stay
    // open for the life of the process; `flags` is a valid out pointer.
    let ok = unsafe { GetHandleInformation(handle as HANDLE, &mut flags) };
    ok != 0 && flags & HANDLE_FLAG_INHERIT != 0
}

/// Sets or clears the inherit flag; false if Windows refused (for example a
/// console pseudo-handle on old Windows versions).
fn set_inheritable(handle: RawHandle, inherit: bool) -> bool {
    let flags = if inherit { HANDLE_FLAG_INHERIT } else { 0 };
    // SAFETY: as in `is_inheritable`; only the inherit flag is changed.
    unsafe { SetHandleInformation(handle as HANDLE, HANDLE_FLAG_INHERIT, flags) != 0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    const HELPER: &str = "AVM_IPC_INHERIT_HELPER";
    const TEST: &str = "inherit::tests::a_started_process_does_not_hold_the_clients_stdout";

    /// A child process whose stdout is a pipe starts a long-lived grandchild
    /// and exits. The pipe must end when the child exits, not when the
    /// grandchild does.
    #[test]
    // The helper exits without waiting for its grandchild on purpose: that
    // is the situation under test.
    #[allow(clippy::zombie_processes)]
    fn a_started_process_does_not_hold_the_clients_stdout() {
        if let Some(mode) = std::env::var_os(HELPER) {
            // In the child: start a grandchild that lives for ~10 s.
            let mut grandchild = Command::new("ping");
            grandchild
                .args(["-n", "11", "127.0.0.1"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            if mode == "fixed" {
                spawn_without_std_handles(&mut grandchild).unwrap();
            } else {
                grandchild.spawn().unwrap();
            }
            // Our stdout stays inheritable for later children.
            assert!(is_inheritable(io::stdout().as_raw_handle()));
            return;
        }
        let ends_after = |mode: &str| {
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", TEST, "--nocapture", "--test-threads", "1"])
                .env(HELPER, mode)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let started = Instant::now();
            let mut out = Vec::new();
            child.stdout.take().unwrap().read_to_end(&mut out).unwrap();
            let elapsed = started.elapsed();
            assert!(child.wait().unwrap().success());
            elapsed
        };
        let fixed = ends_after("fixed");
        assert!(fixed < Duration::from_secs(5), "pipe ended after {fixed:?}");
        // The check itself works: without the fix the grandchild holds the
        // pipe until it exits.
        let plain = ends_after("plain");
        assert!(plain > Duration::from_secs(7), "pipe ended after {plain:?}");
    }
}
