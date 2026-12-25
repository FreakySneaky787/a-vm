// SPDX-License-Identifier: Apache-2.0

//! Who calls a use case, and which host paths an agent may name
//! (ADR-0027, Phase 4 slice 2).
//!
//! Every use case gets a [`Caller`]. For an MCP caller (a coding agent),
//! every host path is resolved to its real location first and must then lie
//! in the agent's project directory or in a directory the user allowed with
//! `avm mcp allow`, and never in A-VM's own data or runtime directory. The
//! user's own clients (CLI, desktop) keep their paths unchecked.

use std::path::{Component, Path, PathBuf};

use avm_domain::ClientKind;

use crate::{Controller, ControllerError, Result};

/// Who calls a use case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    pub kind: ClientKind,
    /// An MCP caller's agent as it named itself, e.g. `claude-code 2.1`.
    /// Recorded in the audit log; never used for decisions.
    pub agent: Option<String>,
    /// An MCP caller's project directory: canonical, and accepted by
    /// [`Controller::mcp_caller`].
    pub project_dir: Option<PathBuf>,
}

impl Caller {
    pub const CLI: Caller = Caller::of(ClientKind::Cli);
    /// The controller itself (recovery after a restart).
    pub const AVMD: Caller = Caller::of(ClientKind::Avmd);

    /// A caller of `kind` without agent or project.
    pub const fn of(kind: ClientKind) -> Caller {
        Caller {
            kind,
            agent: None,
            project_dir: None,
        }
    }

    /// A coding agent through MCP: its host paths are checked, and
    /// host-policy operations are refused.
    pub fn is_agent(&self) -> bool {
        self.kind == ClientKind::Mcp
    }
}

/// Why a directory cannot be an agent's project directory, if it cannot.
/// Too broad: a filesystem or drive root, the home directory or a directory
/// above it, a system directory, or (on Unix) a top-level directory such as
/// `/tmp`.
pub(crate) fn too_broad(dir: &Path, home: Option<&Path>) -> Option<&'static str> {
    if dir.parent().is_none() {
        return Some("a filesystem or drive root");
    }
    if home.is_some_and(|h| h.starts_with(dir)) {
        return Some("the home directory or a directory above it");
    }
    if system_dirs().iter().any(|s| dir.starts_with(s)) {
        return Some("a system directory");
    }
    #[cfg(unix)]
    if dir
        .components()
        .filter(|c| matches!(c, Component::Normal(_)))
        .count()
        < 2
    {
        return Some("a top-level directory");
    }
    None
}

#[cfg(unix)]
fn system_dirs() -> Vec<PathBuf> {
    [
        "/bin", "/boot", "/dev", "/etc", "/lib", "/lib32", "/lib64", "/proc", "/run", "/sbin",
        "/sys", "/usr",
    ]
    .iter()
    .map(PathBuf::from)
    .collect()
}

#[cfg(windows)]
fn system_dirs() -> Vec<PathBuf> {
    [
        "SystemRoot",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramData",
    ]
    .iter()
    .filter_map(std::env::var_os)
    .map(PathBuf::from)
    .filter_map(|p| std::fs::canonicalize(p).ok())
    .collect()
}

/// The user's home directory, canonical.
fn home_dir() -> Option<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var).and_then(|h| std::fs::canonicalize(h).ok())
}

/// Resolves `path` to where it really is: the longest existing ancestor is
/// canonicalized (following symlinks), the rest is appended. A `..` is
/// taken physically after an existing part (the parent of where that part
/// really is) and refused after a part that does not exist yet. Windows
/// would collapse `..` textually before looking at the filesystem, so the
/// `..` are handled here, the same on every host.
pub(crate) fn resolve(path: &Path) -> std::result::Result<PathBuf, String> {
    if !path.is_absolute() {
        return Err(format!("{} is not an absolute path", path.display()));
    }
    let mut walked = PathBuf::new();
    let mut missing = false;
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                if missing {
                    return Err(format!(
                        "{} has `..` in a part that does not exist",
                        path.display()
                    ));
                }
                walked = std::fs::canonicalize(&walked)
                    .map_err(|e| format!("cannot resolve {}: {e}", path.display()))?;
                walked.pop();
            }
            other => {
                walked.push(other);
                if !missing && matches!(other, Component::Normal(_)) {
                    missing = std::fs::symlink_metadata(&walked).is_err();
                }
            }
        }
    }
    let mut existing = walked.as_path();
    let mut rest = Vec::new();
    loop {
        match std::fs::canonicalize(existing) {
            Ok(base) => {
                let mut out = base;
                for part in rest.iter().rev() {
                    out.push(part);
                }
                return Ok(out);
            }
            Err(_) => {
                let (Some(parent), Some(name)) = (existing.parent(), existing.file_name()) else {
                    return Err(format!("cannot resolve {}", path.display()));
                };
                rest.push(name.to_owned());
                existing = parent;
            }
        }
    }
}

/// On Windows, `canonicalize` gives `\\?\C:\…`; tools such as `qemu-img`
/// are handed the plain `C:\…` form when it means the same.
pub(crate) fn plain(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(s) = path.to_str()
            && let Some(rest) = s.strip_prefix(r"\\?\")
            && rest.as_bytes().get(1) == Some(&b':')
        {
            return PathBuf::from(rest);
        }
    }
    path
}

impl Controller {
    /// The caller for an MCP session. The project directory is used only
    /// if it resolves and is not too broad; otherwise only the allowed
    /// directories apply, and the second value says why.
    pub fn mcp_caller(
        &self,
        project_dir: Option<&str>,
        agent: Option<String>,
    ) -> (Caller, Option<String>) {
        let mut ignored = None;
        let project_dir = project_dir.and_then(|dir| {
            let resolved = match std::fs::canonicalize(dir) {
                Ok(p) => p,
                Err(e) => {
                    ignored = Some(format!("project directory {dir:?} ignored: {e}"));
                    return None;
                }
            };
            if let Some(why) = too_broad(&resolved, home_dir().as_deref()) {
                ignored = Some(format!("project directory {dir:?} ignored: it is {why}"));
                return None;
            }
            Some(resolved)
        });
        let caller = Caller {
            kind: ClientKind::Mcp,
            agent,
            project_dir,
        };
        (caller, ignored)
    }

    /// A host path as the operation should use it. For an agent, the path is
    /// resolved and must lie in its project directory or an allowed
    /// directory, and outside A-VM's data and runtime directories. `what`
    /// names the path in the refusal, e.g. "the upload source".
    pub(crate) fn host_path(&self, caller: &Caller, path: &Path, what: &str) -> Result<PathBuf> {
        if !caller.is_agent() {
            return Ok(path.to_path_buf());
        }
        let real = resolve(path).map_err(|e| ControllerError::invalid(format!("{what}: {e}")))?;
        if self.is_own_data(&real) {
            return Err(ControllerError::NotAllowed(format!(
                "{what} {} is inside A-VM's own data; agents cannot use it",
                path.display()
            )));
        }
        let allowed = self.mcp_allowed_dirs()?;
        let scope: Vec<PathBuf> = caller
            .project_dir
            .iter()
            .cloned()
            .chain(allowed.iter().filter_map(|d| std::fs::canonicalize(d).ok()))
            .collect();
        if scope.iter().any(|d| real.starts_with(d)) {
            return Ok(plain(real));
        }
        let project = match &caller.project_dir {
            Some(p) => format!("the project directory {}", plain(p.clone()).display()),
            None => "no project directory".to_owned(),
        };
        Err(ControllerError::NotAllowed(format!(
            "{what} {} is outside the agent's paths ({project}; {} allowed with `avm mcp allow`)",
            path.display(),
            if allowed.is_empty() {
                "no directories".to_owned()
            } else {
                allowed.join(", ")
            }
        )))
    }

    /// Whether a [resolved](resolve) path is in A-VM's data or runtime
    /// directory.
    pub(crate) fn is_own_data(&self, real: &Path) -> bool {
        [self.layout().root(), self.run_root()]
            .into_iter()
            .filter_map(|d| std::fs::canonicalize(d).ok())
            .any(|own| real.starts_with(own))
    }

    fn run_root(&self) -> &Path {
        &self.run_root
    }
}

/// Refuses an operation that configures the host's A-VM policy to agents
/// (ADR-0027): MCP enablement and paths, runtime selection, ceilings.
pub(crate) fn user_only(caller: &Caller, action: &str) -> Result<()> {
    if caller.is_agent() {
        return Err(ControllerError::NotAllowed(format!(
            "{action} is user-only; agents cannot change it"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn broad_project_directories_are_refused() {
        let home = Path::new("/home/u");
        let why = |d: &str| too_broad(Path::new(d), Some(home));
        assert_eq!(why("/"), Some("a filesystem or drive root"));
        assert_eq!(
            why("/home/u"),
            Some("the home directory or a directory above it")
        );
        assert_eq!(
            why("/home"),
            Some("the home directory or a directory above it")
        );
        assert_eq!(why("/usr/lib/x"), Some("a system directory"));
        assert_eq!(why("/etc"), Some("a system directory"));
        assert_eq!(why("/tmp"), Some("a top-level directory"));
        assert_eq!(why("/home/u/src/app"), None);
        assert_eq!(why("/srv/www"), None);
        assert_eq!(why("/tmp/build"), None);
    }

    #[test]
    fn paths_resolve_through_existing_parts_only() {
        let tmp = std::env::temp_dir().join(format!("avm-resolve-{}", std::process::id()));
        std::fs::create_dir_all(tmp.join("a")).unwrap();
        let base = std::fs::canonicalize(&tmp).unwrap();
        assert_eq!(resolve(&tmp.join("a")).unwrap(), base.join("a"));
        assert_eq!(
            resolve(&tmp.join("a/../a/new/f")).unwrap(),
            base.join("a/new/f")
        );
        assert!(resolve(&tmp.join("new/../../x")).is_err());
        assert!(resolve(&tmp.join("a/new/../f")).is_err());
        // After an existing part, `..` is its real parent.
        assert_eq!(resolve(&tmp.join("a/../b")).unwrap(), base.join("b"));
        assert_eq!(resolve(&tmp.join("./a/./x")).unwrap(), base.join("a/x"));
        assert!(resolve(Path::new("relative")).is_err());
        std::fs::remove_dir_all(&tmp).unwrap();
    }
}
