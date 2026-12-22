// SPDX-License-Identifier: Apache-2.0

//! Windows Job Object that kills its processes when A-VM goes away.
//!
//! On Linux, `-run-with exit-with-parent=on` makes QEMU exit with its parent.
//! Windows has no such option, and `Drop` does not run when the controller is
//! killed or crashes. A job created with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`
//! fixes that: the kernel terminates every process in the job when the last
//! handle to the job closes, which also happens when the owning process dies.
//!
//! This is the only module in the workspace allowed to use `unsafe`
//! (ADR-0009). Every `unsafe` block is a single Win32 call with documented
//! preconditions.

#![allow(unsafe_code)]

use std::io;
use std::os::windows::io::AsRawHandle;
use std::process::Child;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};

/// An anonymous Job Object with kill-on-close semantics.
///
/// The handle is not inheritable, so child processes cannot keep the job
/// alive after A-VM exits.
#[derive(Debug)]
pub struct KillOnCloseJob {
    handle: HANDLE,
}

// SAFETY: a Job Object handle is a kernel handle. It may be used and closed
// from any thread; the type exposes no interior mutability.
unsafe impl Send for KillOnCloseJob {}
// SAFETY: see `Send`; `assign` only passes the handle to a thread-safe API.
unsafe impl Sync for KillOnCloseJob {}

impl KillOnCloseJob {
    /// Creates the job and sets `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
    pub fn new() -> io::Result<Self> {
        // SAFETY: null security attributes give a non-inheritable handle with
        // the default descriptor; a null name creates an anonymous job.
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // From here on, `Drop` closes the handle on every error path.
        let job = KillOnCloseJob { handle };

        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let size = u32::try_from(std::mem::size_of_val(&info))
            .map_err(|_| io::Error::other("job limit structure too large"))?;
        // SAFETY: `job.handle` is a valid job handle; `info` is a properly
        // initialised JOBOBJECT_EXTENDED_LIMIT_INFORMATION that outlives the
        // call, and `size` is its exact size, as the information class requires.
        let ok = unsafe {
            SetInformationJobObject(
                job.handle,
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&info).cast(),
                size,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(job)
    }

    /// Adds `child` to the job. When the job closes, `child` is terminated.
    pub fn assign(&self, child: &Child) -> io::Result<()> {
        let process: HANDLE = child.as_raw_handle();
        // SAFETY: both handles are valid for the duration of the call: the
        // job is owned by `self`, the process handle is owned by `child`,
        // which the caller borrows for this call.
        let ok = unsafe { AssignProcessToJobObject(self.handle, process) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

/// Puts a freshly spawned `child` into its own kill-on-close job.
///
/// On failure the caller must terminate `child` itself: an uncontained
/// QEMU would survive a crashed controller.
pub fn contain(child: &Child) -> io::Result<KillOnCloseJob> {
    let job = KillOnCloseJob::new()?;
    job.assign(child)?;
    Ok(job)
}

/// Like [`contain`], but terminates and reaps `child` if containment fails,
/// so no uncontained process is ever left running.
pub fn contain_or_kill(child: &mut Child) -> Result<KillOnCloseJob, String> {
    contain(child).map_err(|e| {
        let pid = child.id();
        let _ = child.kill();
        let _ = child.wait();
        format!("cannot put process {pid} into a kill-on-close job (process terminated): {e}")
    })
}

impl Drop for KillOnCloseJob {
    fn drop(&mut self) {
        // SAFETY: `handle` was returned by CreateJobObjectW, is owned
        // exclusively by this value, and is closed exactly once here.
        unsafe {
            CloseHandle(self.handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    /// A long-running, harmless process that ships with every Windows.
    fn long_running() -> Child {
        Command::new("ping")
            .args(["-n", "60", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }

    fn exits_within(child: &mut Child, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if child.try_wait().unwrap().is_some() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    #[test]
    fn closing_the_job_kills_assigned_processes() {
        let mut child = long_running();
        let job = KillOnCloseJob::new().unwrap();
        job.assign(&child).unwrap();
        assert!(!exits_within(&mut child, Duration::from_millis(300)));
        drop(job);
        let killed = exits_within(&mut child, Duration::from_secs(5));
        if !killed {
            let _ = child.kill();
        }
        assert!(killed, "process survived closing its kill-on-close job");
    }

    #[test]
    fn unassigned_processes_are_not_affected() {
        let mut child = long_running();
        drop(KillOnCloseJob::new().unwrap());
        assert!(!exits_within(&mut child, Duration::from_millis(300)));
        child.kill().unwrap();
        child.wait().unwrap();
    }
}
