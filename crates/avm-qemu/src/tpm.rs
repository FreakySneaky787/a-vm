// SPDX-License-Identifier: Apache-2.0

//! TPM 2.0 emulation with `swtpm` (separate host program).
//!
//! Each VM gets its own TPM state directory and control socket. The TPM state
//! belongs to the VM: a Windows template keeps it next to its disk, and every
//! disposable run works on a private copy.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Arguments for `swtpm socket` serving a TPM 2.0 on a UNIX control socket.
pub fn swtpm_args(state_dir: &Path, socket: &Path, log: &Path) -> Vec<String> {
    vec![
        "socket".into(),
        "--tpm2".into(),
        "--tpmstate".into(),
        format!("dir={},mode=0600", state_dir.display()),
        "--ctrl".into(),
        format!("type=unixio,path={}", socket.display()),
        "--log".into(),
        format!("file={},level=1", log.display()),
        // Exit when QEMU disconnects, so no TPM process outlives its VM.
        "--terminate".into(),
    ]
}

/// A running `swtpm` process. Killed on drop.
#[derive(Debug)]
pub struct SwtpmProcess {
    child: Option<Child>,
    pub socket: PathBuf,
}

impl SwtpmProcess {
    /// Starts `swtpm` and waits until its control socket exists.
    pub fn spawn(
        swtpm: &Path,
        state_dir: &Path,
        socket: &Path,
        log: &Path,
    ) -> Result<Self, String> {
        for p in [state_dir, socket, log] {
            if p.to_str().is_none_or(|s| s.contains(',')) {
                return Err(format!("unsupported path for swtpm: {}", p.display()));
            }
        }
        std::fs::create_dir_all(state_dir)
            .map_err(|e| format!("cannot create TPM state dir: {e}"))?;
        let out = File::create(log.with_extension("stdout"))
            .map_err(|e| format!("cannot create swtpm output log: {e}"))?;
        let err = out.try_clone().map_err(|e| e.to_string())?;
        let child = Command::new(swtpm)
            .args(swtpm_args(state_dir, socket, log))
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err)
            .spawn()
            .map_err(|e| format!("cannot start {}: {e}", swtpm.display()))?;
        let mut tpm = SwtpmProcess {
            child: Some(child),
            socket: socket.to_path_buf(),
        };

        let deadline = Instant::now() + Duration::from_secs(10);
        while !socket.exists() {
            if let Some(child) = tpm.child.as_mut()
                && let Ok(Some(status)) = child.try_wait()
            {
                return Err(format!("swtpm exited early with {status}"));
            }
            if Instant::now() >= deadline {
                return Err("swtpm did not create its control socket within 10s".into());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(tpm)
    }

    /// Waits up to `timeout` for swtpm to exit (it terminates with QEMU).
    pub fn wait_timeout(&mut self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while let Some(child) = self.child.as_mut() {
            if let Ok(Some(_)) = child.try_wait() {
                self.child = None;
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        true
    }
}

impl Drop for SwtpmProcess {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_swtpm_arguments() {
        let args = swtpm_args(
            Path::new("/r/tpm"),
            Path::new("/r/tpm.sock"),
            Path::new("/r/tpm.log"),
        );
        assert_eq!(args[0], "socket");
        assert!(args.contains(&"--tpm2".to_string()));
        assert!(args.contains(&"dir=/r/tpm,mode=0600".to_string()));
        assert!(args.contains(&"type=unixio,path=/r/tpm.sock".to_string()));
        assert_eq!(args.last().unwrap(), "--terminate");
    }

    #[test]
    fn rejects_comma_paths() {
        let err = SwtpmProcess::spawn(
            Path::new("/usr/bin/swtpm"),
            Path::new("/tmp/a,b"),
            Path::new("/tmp/s"),
            Path::new("/tmp/l"),
        )
        .unwrap_err();
        assert!(err.contains("unsupported path"));
    }
}
