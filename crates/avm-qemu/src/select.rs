// SPDX-License-Identifier: Apache-2.0

//! Choosing and verifying the QEMU runtime to use.
//!
//! A directory directly below the managed runtime root must match an entry
//! of the pinned manifest (`poc/qemu-runtime.json`), and its files are
//! verified **before** any of its binaries runs. Any other directory (e.g. a
//! distribution QEMU in `/usr/bin`) is used as an unmanaged runtime and
//! reported as such. The runtime manager (Phase 1 slice 7, ADR-0018) selects
//! one of them; [`RuntimeCache`] holds the selection.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::manifest::{
    RuntimeEntry, RuntimeManifest, RuntimeProvenance, check_version, host_platform, verify_install,
};
use crate::runtime::{QemuRuntime, RuntimeSource, executable_name, resolve_runtime};

/// The pinned runtime manifest.
pub const RUNTIME_MANIFEST_JSON: &str = include_str!("../../../poc/qemu-runtime.json");

/// Outcome of the manifest check for one runtime directory.
#[derive(Debug, Clone)]
pub enum RuntimeCheck {
    /// Inside the managed runtime root and verified against the manifest.
    Managed {
        provenance: Box<RuntimeProvenance>,
        verify_seconds: f64,
    },
    /// Outside the managed root (e.g. a distribution QEMU): used as is.
    Unmanaged,
}

/// Finds the manifest entry that governs `dir`. A directory directly below
/// the managed runtime `root` must have an entry for this platform; any other
/// directory is unmanaged (`Ok(None)`).
pub fn managed_entry<'m>(
    dir: &Path,
    root: Option<&Path>,
    manifest: &'m RuntimeManifest,
    platform: &str,
) -> Result<Option<&'m RuntimeEntry>, String> {
    let (Some(root), Some(parent), Some(name)) = (root, dir.parent(), dir.file_name()) else {
        return Ok(None);
    };
    if parent != root {
        return Ok(None);
    }
    let name = name.to_string_lossy();
    manifest.find(platform, &name).map(Some).ok_or_else(|| {
        format!(
            "{} is in the managed runtime root but no manifest entry for {platform} names \
             {name:?}; refusing to run unverified binaries",
            dir.display()
        )
    })
}

/// Resolves the runtime in `dir`. Managed runtimes are verified against the
/// pinned manifest *before* any of their binaries is executed.
pub fn resolve_verified_runtime(
    dir: &Path,
    source: RuntimeSource,
    root: Option<&Path>,
) -> Result<(QemuRuntime, RuntimeCheck), String> {
    let manifest = RuntimeManifest::parse(RUNTIME_MANIFEST_JSON)?;
    let canonical_dir = dir.canonicalize().ok();
    let canonical_root = root.and_then(|r| r.canonicalize().ok());
    let entry = match &canonical_dir {
        Some(d) => managed_entry(d, canonical_root.as_deref(), &manifest, &host_platform())?,
        None => None,
    };
    let Some(entry) = entry else {
        let rt = resolve_runtime(dir, source).map_err(|e| e.to_string())?;
        return Ok((rt, RuntimeCheck::Unmanaged));
    };
    let started = Instant::now();
    let provenance = verify_install(dir, entry)?;
    let verify_seconds = started.elapsed().as_secs_f64();
    let rt = resolve_runtime(dir, source).map_err(|e| e.to_string())?;
    check_version(&rt, entry)?;
    Ok((
        rt,
        RuntimeCheck::Managed {
            provenance: Box::new(provenance),
            verify_seconds,
        },
    ))
}

/// Looks up `stem` (plus the platform executable suffix) in `path_var`.
pub fn find_in_path(stem: &str, path_var: Option<OsString>) -> Option<PathBuf> {
    let name = executable_name(stem);
    std::env::split_paths(&path_var?)
        .map(|dir| dir.join(&name))
        .find(|candidate| candidate.is_file())
}

/// Where to look for a runtime when none is configured explicitly.
#[derive(Debug, Clone, Default)]
pub struct RuntimeSearch {
    /// `AVM_QEMU_DIR` or an equivalent explicit setting.
    pub explicit: Option<(PathBuf, RuntimeSource)>,
    /// The managed runtime root.
    pub managed_root: Option<PathBuf>,
    /// The `PATH` variable.
    pub path_var: Option<OsString>,
}

/// Picks the runtime directory: the explicit setting, else the only
/// runtime installed in the managed root, else the directory of
/// `qemu-system-x86_64` on `PATH`. Several runtimes in the managed root are
/// an error: the runtime manager selects one ([`RuntimeCache::select`]).
pub fn locate_runtime(search: &RuntimeSearch) -> Result<(PathBuf, RuntimeSource), String> {
    if let Some(explicit) = &search.explicit {
        return Ok(explicit.clone());
    }
    if let Some(root) = &search.managed_root {
        let mut dirs: Vec<PathBuf> = match std::fs::read_dir(root) {
            Ok(entries) => entries
                .filter_map(Result::ok)
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| e.path())
                .collect(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(format!("cannot read {}: {e}", root.display())),
        };
        dirs.sort();
        match dirs.len() {
            0 => {}
            1 => return Ok((dirs.remove(0), RuntimeSource::ManagedRoot)),
            n => {
                return Err(format!(
                    "{n} runtimes are installed in {}; select one with `avm runtime select`",
                    root.display()
                ));
            }
        }
    }
    find_in_path("qemu-system-x86_64", search.path_var.clone())
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .map(|dir| (dir, RuntimeSource::SearchPath))
        .ok_or_else(|| {
            "no QEMU runtime found: set AVM_QEMU_DIR, install a managed runtime, or put \
             qemu-system-x86_64 on PATH"
                .to_owned()
        })
}

/// The runtime a [`RuntimeCache`] resolved, for diagnostics.
#[derive(Debug, Clone)]
pub struct RuntimeInfo {
    pub dir: PathBuf,
    pub source: &'static str,
    pub version: String,
    pub managed: bool,
    /// Manifest entry of a managed runtime.
    pub manifest_id: Option<String>,
    /// How long the manifest check took (managed runtimes only).
    pub verify_seconds: Option<f64>,
    /// Non-fatal observations, e.g. differing `qemu-img` version.
    pub notes: Vec<String>,
}

impl RuntimeInfo {
    pub fn new(rt: &QemuRuntime, check: &RuntimeCheck) -> Self {
        let (managed, manifest_id, verify_seconds) = match check {
            RuntimeCheck::Managed {
                provenance,
                verify_seconds,
            } => (
                true,
                Some(provenance.manifest_id.clone()),
                Some(*verify_seconds),
            ),
            RuntimeCheck::Unmanaged => (false, None, None),
        };
        RuntimeInfo {
            dir: rt.dir.clone(),
            source: rt.source.as_str(),
            version: rt.version.to_string(),
            managed,
            manifest_id,
            verify_seconds,
            notes: rt.notes.clone(),
        }
    }
}

/// A runtime directory found without running any of its binaries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeCandidate {
    pub dir: PathBuf,
    /// How it was found: managed root, `PATH` or the explicit setting.
    pub source: RuntimeSource,
    /// Manifest entry and pinned version, if the directory is managed.
    pub manifest_id: Option<String>,
    pub manifest_version: Option<String>,
    /// Why it cannot be used, e.g. an unknown directory in the managed root.
    pub problem: Option<String>,
}

/// Whether `a` and `b` name the same directory.
pub fn same_dir(a: &Path, b: &Path) -> bool {
    a == b
        || matches!(
            (a.canonicalize(), b.canonicalize()),
            (Ok(x), Ok(y)) if x == y
        )
}

/// Classifies `dir` against the manifest without running anything.
fn candidate(
    dir: PathBuf,
    source: RuntimeSource,
    root: Option<&Path>,
    manifest: &RuntimeManifest,
) -> RuntimeCandidate {
    let canonical_dir = dir.canonicalize().unwrap_or_else(|_| dir.clone());
    let canonical_root = root.map(|r| r.canonicalize().unwrap_or_else(|_| r.to_path_buf()));
    let (manifest_id, manifest_version, problem) = match managed_entry(
        &canonical_dir,
        canonical_root.as_deref(),
        manifest,
        &host_platform(),
    ) {
        Ok(Some(entry)) => (Some(entry.id.clone()), Some(entry.version.clone()), None),
        Ok(None) => (None, None, None),
        Err(e) => (None, None, Some(e)),
    };
    RuntimeCandidate {
        dir,
        source,
        manifest_id,
        manifest_version,
        problem,
    }
}

/// Every runtime directory `search` can see: the explicit setting, each
/// directory in the managed root, and the directory of
/// `qemu-system-x86_64` on `PATH`. No binary is run.
pub fn discover_runtimes(search: &RuntimeSearch) -> Vec<RuntimeCandidate> {
    let manifest = match RuntimeManifest::parse(RUNTIME_MANIFEST_JSON) {
        Ok(m) => m,
        // The pinned manifest is compiled in and tested; this cannot happen
        // in a released build, but report it rather than panic.
        Err(e) => {
            return vec![RuntimeCandidate {
                dir: PathBuf::new(),
                source: RuntimeSource::ManagedRoot,
                manifest_id: None,
                manifest_version: None,
                problem: Some(e),
            }];
        }
    };
    let root = search.managed_root.as_deref();
    let mut found: Vec<RuntimeCandidate> = Vec::new();
    let mut add = |c: RuntimeCandidate| {
        if !found.iter().any(|f| same_dir(&f.dir, &c.dir)) {
            found.push(c);
        }
    };
    if let Some((dir, source)) = &search.explicit {
        add(candidate(dir.clone(), *source, root, &manifest));
    }
    if let Some(root) = root
        && let Ok(entries) = std::fs::read_dir(root)
    {
        let mut dirs: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.path())
            .collect();
        dirs.sort();
        for dir in dirs {
            add(candidate(
                dir,
                RuntimeSource::ManagedRoot,
                Some(root),
                &manifest,
            ));
        }
    }
    if let Some(dir) = find_in_path("qemu-system-x86_64", search.path_var.clone())
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
    {
        add(candidate(dir, RuntimeSource::SearchPath, root, &manifest));
    }
    found
}

#[derive(Default)]
struct CacheState {
    /// The runtime chosen with the runtime manager, if any.
    selected: Option<PathBuf>,
    resolved: Option<(Arc<QemuRuntime>, RuntimeInfo)>,
}

/// Locates and verifies the runtime once, on first use, and shares it.
///
/// A managed runtime is verified against the pinned manifest before any of
/// its binaries runs (ADR-0002). A failed lookup is not cached, so a runtime
/// installed later is found on the next call.
///
/// Search order (ADR-0018): the explicit setting (`AVM_QEMU_DIR`), else the
/// runtime selected with the runtime manager ([`RuntimeCache::select`]),
/// else [`locate_runtime`]. A selected runtime that is gone or fails its
/// check is an error; there is no silent fallback to another runtime.
pub struct RuntimeCache {
    search: RuntimeSearch,
    state: Mutex<CacheState>,
}

impl RuntimeCache {
    pub fn new(search: RuntimeSearch) -> Self {
        RuntimeCache {
            search,
            state: Mutex::new(CacheState::default()),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, CacheState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn search(&self) -> &RuntimeSearch {
        &self.search
    }

    /// Uses `dir` from now on (`None`: back to [`locate_runtime`]). The
    /// next [`get`](Self::get) resolves and verifies again; machines that
    /// already run keep the runtime they started with.
    pub fn select(&self, dir: Option<PathBuf>) {
        let mut state = self.state();
        state.selected = dir;
        state.resolved = None;
    }

    /// The directory the next [`get`](Self::get) uses, without running or
    /// verifying anything.
    pub fn locate(&self) -> Result<(PathBuf, RuntimeSource), String> {
        let selected = self.state().selected.clone();
        locate_in(&self.search, selected)
    }

    /// Verifies the runtime in `dir` now, independent of the cache.
    pub fn verify(&self, dir: &Path) -> Result<(QemuRuntime, RuntimeCheck), String> {
        resolve_verified_runtime(
            dir,
            RuntimeSource::Selected,
            self.search.managed_root.as_deref(),
        )
    }

    /// The runtime, resolving and verifying it on first use.
    pub fn get(&self) -> Result<Arc<QemuRuntime>, String> {
        self.get_with_info().map(|(rt, _)| rt)
    }

    /// The runtime and what its check found.
    pub fn get_with_info(&self) -> Result<(Arc<QemuRuntime>, RuntimeInfo), String> {
        let mut state = self.state();
        if let Some((rt, info)) = state.resolved.as_ref() {
            return Ok((Arc::clone(rt), info.clone()));
        }
        let (dir, source) = locate_in(&self.search, state.selected.clone())?;
        let (rt, check) =
            resolve_verified_runtime(&dir, source, self.search.managed_root.as_deref())
                .map_err(|e| format!("QEMU runtime {}: {e}", dir.display()))?;
        let mut info = RuntimeInfo::new(&rt, &check);
        // As located, not canonical (no `\\?\` prefix on Windows).
        info.dir = dir;
        let rt = Arc::new(rt);
        state.resolved = Some((Arc::clone(&rt), info.clone()));
        Ok((rt, info))
    }

    /// The runtime resolved so far, if any.
    pub fn info(&self) -> Option<RuntimeInfo> {
        self.state().resolved.as_ref().map(|(_, info)| info.clone())
    }
}

fn locate_in(
    search: &RuntimeSearch,
    selected: Option<PathBuf>,
) -> Result<(PathBuf, RuntimeSource), String> {
    match (&search.explicit, selected) {
        (None, Some(dir)) => Ok((dir, RuntimeSource::Selected)),
        _ => locate_runtime(search),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_root_requires_a_manifest_entry() {
        let manifest = RuntimeManifest::parse(RUNTIME_MANIFEST_JSON).unwrap();
        let root = Path::new("/data/a-vm/runtime");
        // Pinned entry, right place.
        let entry = managed_entry(
            &root.join("qemu-11.1.0"),
            Some(root),
            &manifest,
            "windows-x86_64",
        )
        .unwrap();
        assert_eq!(entry.unwrap().id, "qemu-11.1.0-w64-20260811");
        // Unknown directory inside the managed root: refused.
        let err = managed_entry(
            &root.join("qemu-evil"),
            Some(root),
            &manifest,
            "windows-x86_64",
        )
        .unwrap_err();
        assert!(err.contains("refusing to run unverified binaries"), "{err}");
        // Right name, wrong platform: refused as well.
        assert!(
            managed_entry(
                &root.join("qemu-11.1.0"),
                Some(root),
                &manifest,
                "linux-x86_64"
            )
            .is_err()
        );
        // Outside the root (e.g. /usr/bin) or no root known: unmanaged.
        assert!(
            managed_entry(Path::new("/usr/bin"), Some(root), &manifest, "linux-x86_64")
                .unwrap()
                .is_none()
        );
        assert!(
            managed_entry(&root.join("qemu-11.1.0"), None, &manifest, "windows-x86_64")
                .unwrap()
                .is_none()
        );
        // Nested deeper than one level is not managed either.
        assert!(
            managed_entry(
                &root.join("qemu-11.1.0").join("sub"),
                Some(root),
                &manifest,
                "windows-x86_64"
            )
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn missing_path_variable_finds_nothing() {
        assert_eq!(find_in_path("xorriso", None), None);
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> TempDir {
            let dir = std::env::temp_dir().join(format!("avm-select-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn locate_prefers_explicit_then_managed_then_path() {
        let tmp = TempDir::new("locate");
        let root = tmp.0.join("runtime");
        let bin = tmp.0.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join(executable_name("qemu-system-x86_64")), b"").unwrap();
        let mut search = RuntimeSearch {
            explicit: None,
            managed_root: Some(root.clone()),
            path_var: Some(std::env::join_paths([&bin]).unwrap()),
        };
        // No managed root on disk: PATH.
        assert_eq!(
            locate_runtime(&search).unwrap(),
            (bin.clone(), RuntimeSource::SearchPath)
        );
        // One managed runtime: that one.
        std::fs::create_dir_all(root.join("qemu-11.1.0")).unwrap();
        std::fs::write(root.join("stray-file"), b"").unwrap();
        assert_eq!(
            locate_runtime(&search).unwrap(),
            (root.join("qemu-11.1.0"), RuntimeSource::ManagedRoot)
        );
        // Two: ambiguous unless one is selected.
        std::fs::create_dir_all(root.join("qemu-12.0.0")).unwrap();
        let err = locate_runtime(&search).unwrap_err();
        assert!(err.contains("2 runtimes"), "{err}");
        // Explicit always wins.
        search.explicit = Some((bin.clone(), RuntimeSource::Environment));
        assert_eq!(
            locate_runtime(&search).unwrap(),
            (bin, RuntimeSource::Environment)
        );
        // Nothing anywhere.
        let none = RuntimeSearch::default();
        assert!(locate_runtime(&none).is_err());
    }
    #[test]
    fn cache_prefers_explicit_then_selection_then_search() {
        let tmp = TempDir::new("cache");
        let bin = tmp.0.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join(executable_name("qemu-system-x86_64")), b"").unwrap();
        let chosen = tmp.0.join("chosen");
        let search = RuntimeSearch {
            explicit: None,
            managed_root: None,
            path_var: Some(std::env::join_paths([&bin]).unwrap()),
        };
        let cache = RuntimeCache::new(search.clone());
        assert_eq!(
            cache.locate().unwrap(),
            (bin.clone(), RuntimeSource::SearchPath)
        );
        cache.select(Some(chosen.clone()));
        assert_eq!(
            cache.locate().unwrap(),
            (chosen.clone(), RuntimeSource::Selected)
        );
        // A selected runtime that is gone is an error, not a fallback to PATH.
        let err = cache.get().unwrap_err();
        assert!(err.contains(&chosen.display().to_string()), "{err}");
        cache.select(None);
        assert_eq!(cache.locate().unwrap().1, RuntimeSource::SearchPath);

        // The explicit setting beats a selection.
        let cache = RuntimeCache::new(RuntimeSearch {
            explicit: Some((bin.clone(), RuntimeSource::Environment)),
            ..search
        });
        cache.select(Some(chosen));
        assert_eq!(cache.locate().unwrap(), (bin, RuntimeSource::Environment));
    }

    #[test]
    fn discovery_classifies_without_running_anything() {
        let tmp = TempDir::new("discover");
        let root = tmp.0.join("runtime");
        let bin = tmp.0.join("bin");
        for d in [
            root.join("qemu-11.1.0"),
            root.join("qemu-unknown"),
            bin.clone(),
        ] {
            std::fs::create_dir_all(d).unwrap();
        }
        // Not executable at all: discovery must not try to run it.
        std::fs::write(
            bin.join(executable_name("qemu-system-x86_64")),
            b"not a program",
        )
        .unwrap();
        let found = discover_runtimes(&RuntimeSearch {
            explicit: Some((root.join("qemu-11.1.0"), RuntimeSource::Environment)),
            managed_root: Some(root.clone()),
            path_var: Some(std::env::join_paths([&bin]).unwrap()),
        });
        let dirs: Vec<_> = found.iter().map(|c| (c.dir.clone(), c.source)).collect();
        assert_eq!(
            dirs,
            [
                (root.join("qemu-11.1.0"), RuntimeSource::Environment),
                (root.join("qemu-unknown"), RuntimeSource::ManagedRoot),
                (bin, RuntimeSource::SearchPath),
            ],
            "the explicit one first, no duplicates"
        );
        // Only the Windows manifest has an entry for qemu-11.1.0.
        if host_platform() == "windows-x86_64" {
            assert_eq!(
                found[0].manifest_id.as_deref(),
                Some("qemu-11.1.0-w64-20260811")
            );
            assert_eq!(found[0].manifest_version.as_deref(), Some("11.1.0"));
            assert_eq!(found[0].problem, None);
        } else {
            assert!(found[0].problem.is_some());
        }
        assert!(
            found[1]
                .problem
                .as_deref()
                .unwrap()
                .contains("no manifest entry")
        );
        assert_eq!(
            (found[2].manifest_id.as_ref(), found[2].problem.as_ref()),
            (None, None)
        );
    }
}
