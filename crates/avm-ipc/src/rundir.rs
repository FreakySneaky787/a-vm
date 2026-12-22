// SPDX-License-Identifier: Apache-2.0

//! The per-user runtime directory of `avmd`:
//!
//! ```text
//! <runtime dir>/
//!   avmd.sock    AF_UNIX socket clients connect to
//!   avmd.token   instance token (user-only file, rewritten at every start)
//!   avmd.lock    single-instance lock (held while avmd runs)
//!   avmd.log     stderr of an avmd started on demand by a client
//! ```
//!
//! The directory is private to the user: `0700` on Unix (enforced at every
//! start); on Windows it lives in the user's own temp directory, whose ACL
//! already grants only the user, SYSTEM and administrators (ADR-0014).

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

/// Overrides the runtime directory (tests, several instances side by side).
pub const RUNTIME_DIR_ENV: &str = "AVM_RUNTIME_DIR";

/// Default runtime directory: `AVM_RUNTIME_DIR`; on Windows
/// `%TEMP%\a-vm` (control sockets must live under the temp directory, see
/// the WSAEINVAL lesson in docs/DEVELOPMENT.md); elsewhere `$XDG_RUNTIME_DIR/a-vm`,
/// else `$XDG_STATE_HOME/a-vm/run`, else `$HOME/.local/state/a-vm/run`.
/// The shared `/tmp` is never used on Unix: another user could create the
/// directory first.
pub fn default_runtime_dir(get: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let absolute = |v: OsString| Some(PathBuf::from(v)).filter(|p| p.is_absolute());
    if let Some(dir) = get(RUNTIME_DIR_ENV).and_then(absolute) {
        return Some(dir);
    }
    if cfg!(windows) {
        return get("TEMP")
            .and_then(absolute)
            .or_else(|| get("TMP").and_then(absolute))
            .map(|t| t.join("a-vm"));
    }
    if let Some(dir) = get("XDG_RUNTIME_DIR").and_then(absolute) {
        return Some(dir.join("a-vm"));
    }
    if let Some(dir) = get("XDG_STATE_HOME").and_then(absolute) {
        return Some(dir.join("a-vm").join("run"));
    }
    get("HOME")
        .and_then(absolute)
        .map(|h| h.join(".local").join("state").join("a-vm").join("run"))
}

/// Paths inside one runtime directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunDir {
    root: PathBuf,
}

impl RunDir {
    /// The runtime directory at `root`, which must be absolute.
    pub fn new(root: impl Into<PathBuf>) -> io::Result<Self> {
        let root = root.into();
        if !root.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("runtime directory must be absolute: {}", root.display()),
            ));
        }
        Ok(RunDir { root })
    }

    /// [`default_runtime_dir`] from the process environment.
    pub fn from_env() -> io::Result<Self> {
        let dir = default_runtime_dir(&|k| std::env::var_os(k)).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("cannot determine the A-VM runtime directory; set {RUNTIME_DIR_ENV}"),
            )
        })?;
        RunDir::new(dir)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn socket(&self) -> PathBuf {
        self.root.join("avmd.sock")
    }

    pub fn token(&self) -> PathBuf {
        self.root.join("avmd.token")
    }

    pub fn lock(&self) -> PathBuf {
        self.root.join("avmd.lock")
    }

    pub fn log(&self) -> PathBuf {
        self.root.join("avmd.log")
    }

    /// Creates the directory if needed and makes sure it is private. On
    /// Unix, an existing directory is reset to `0700`; that fails if another
    /// user owns it, and then A-VM refuses to use it.
    pub fn prepare(&self) -> io::Result<()> {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&self.root)?;
        let meta = std::fs::symlink_metadata(&self.root)?;
        if !meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "runtime directory is not a directory: {}",
                    self.root.display()
                ),
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&self.root, std::fs::Permissions::from_mode(0o700)).map_err(
                |e| {
                    io::Error::new(
                        e.kind(),
                        format!(
                            "cannot make the runtime directory {} private: {e}",
                            self.root.display()
                        ),
                    )
                },
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |key| {
            pairs
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| OsString::from(v))
        }
    }

    #[cfg(unix)]
    #[test]
    fn unix_defaults_prefer_the_xdg_runtime_dir() {
        let full = env(&[
            ("XDG_RUNTIME_DIR", "/run/user/1000"),
            ("XDG_STATE_HOME", "/s"),
            ("HOME", "/home/u"),
        ]);
        assert_eq!(
            default_runtime_dir(&full),
            Some(PathBuf::from("/run/user/1000/a-vm"))
        );
        let state = env(&[("XDG_STATE_HOME", "/s"), ("HOME", "/home/u")]);
        assert_eq!(
            default_runtime_dir(&state),
            Some(PathBuf::from("/s/a-vm/run"))
        );
        let home = env(&[("XDG_RUNTIME_DIR", "relative"), ("HOME", "/home/u")]);
        assert_eq!(
            default_runtime_dir(&home),
            Some(PathBuf::from("/home/u/.local/state/a-vm/run"))
        );
        assert_eq!(default_runtime_dir(&env(&[])), None);
    }

    #[cfg(unix)]
    #[test]
    fn override_wins_when_absolute() {
        let e = env(&[("AVM_RUNTIME_DIR", "/x/y"), ("XDG_RUNTIME_DIR", "/run/u")]);
        assert_eq!(default_runtime_dir(&e), Some(PathBuf::from("/x/y")));
        let rel = env(&[("AVM_RUNTIME_DIR", "x"), ("XDG_RUNTIME_DIR", "/run/u")]);
        assert_eq!(
            default_runtime_dir(&rel),
            Some(PathBuf::from("/run/u/a-vm"))
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_default_is_the_user_temp_dir() {
        let e = env(&[("TEMP", r"C:\Users\u\AppData\Local\Temp")]);
        assert_eq!(
            default_runtime_dir(&e),
            Some(PathBuf::from(r"C:\Users\u\AppData\Local\Temp\a-vm"))
        );
    }

    #[test]
    fn relative_roots_are_refused() {
        assert!(RunDir::new("rel").is_err());
    }

    #[test]
    fn prepare_creates_a_private_directory() {
        let root = std::env::temp_dir().join(format!("avm-rundir-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = RunDir::new(root.join("nested")).unwrap();
        dir.prepare().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Loosen it, then prepare again: it must be private again.
            std::fs::set_permissions(dir.root(), std::fs::Permissions::from_mode(0o755)).unwrap();
            dir.prepare().unwrap();
            let mode = std::fs::metadata(dir.root()).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        assert!(dir.socket().starts_with(dir.root()));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
