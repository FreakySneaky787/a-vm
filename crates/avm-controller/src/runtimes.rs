// SPDX-License-Identifier: Apache-2.0

//! Runtime manager (Phase 1 slice 7, ADR-0018): list, verify, select and
//! roll back the QEMU runtime.
//!
//! - A runtime is selected only after it passed its check: a managed
//!   runtime is verified against the pinned manifest before any of its
//!   binaries runs, an unmanaged one (e.g. a distribution QEMU) must at
//!   least report a supported version. A runtime that fails is refused and
//!   the selection stays as it was.
//! - The selection is stored (schema v2) and applied when the controller
//!   opens. The runtime selected before is the rollback target.
//! - The runtime changes only while no VM is active, so a running VM and
//!   its reboot relaunch keep the runtime they started with.
//! - `AVM_QEMU_DIR` overrides any selection (for tests and development);
//!   `runtime.list` and `doctor` say so.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use avm_qemu::{RuntimeCache, RuntimeCandidate, discover_runtimes, firmware_for, same_dir};
use avm_storage::{RuntimeRecord, Store, VerifiedRuntime};
use serde::Serialize;

use crate::Caller;
use crate::{Controller, ControllerError, Result};

/// Shortest runtime id prefix accepted as a reference.
pub const MIN_RUNTIME_PREFIX: usize = 4;

/// What a check of one runtime found.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RuntimeFacts {
    pub dir: PathBuf,
    pub version: String,
    pub managed: bool,
    pub manifest_id: Option<String>,
    /// How long the manifest check took (managed runtimes only).
    pub verify_seconds: Option<f64>,
    /// How the runtime was chosen: `selected`, `environment`,
    /// `managed-root` or `search-path`.
    pub source: String,
    /// Non-fatal observations, e.g. a differing `qemu-img` version.
    pub notes: Vec<String>,
}

/// The QEMU runtimes the controller can see and use, behind a trait so
/// that the use cases can be tested without QEMU. [`QemuRuntimes`] is the
/// real one.
pub trait Runtimes: Send + Sync {
    /// Runtime directories visible now. Runs nothing.
    fn discover(&self) -> Vec<RuntimeCandidate>;
    /// The explicit setting (`AVM_QEMU_DIR`), which overrides a selection.
    fn override_dir(&self) -> Option<PathBuf>;
    /// The directory the next VM start or `qemu-img` call uses. Runs
    /// nothing.
    fn active_dir(&self) -> std::result::Result<PathBuf, String>;
    /// Checks the runtime in `dir` now; a managed runtime is verified
    /// against the manifest before any of its binaries runs.
    fn verify(&self, dir: &Path) -> std::result::Result<RuntimeFacts, String>;
    /// Uses `dir` from now on (`None`: the automatic search).
    fn select(&self, dir: Option<PathBuf>);
    /// The runtime in use, checked on first use.
    fn current(&self) -> std::result::Result<RuntimeFacts, String>;
    /// The UEFI firmware the runtime in use offers, as a description.
    fn firmware(&self, secure_boot: bool) -> std::result::Result<String, String>;
    /// The managed runtime root, where installs go (ADR-0032).
    fn managed_root(&self) -> Option<PathBuf>;
}

/// The runtimes of a [`RuntimeCache`], which `qemu-img` and the VM backend
/// share.
pub struct QemuRuntimes {
    cache: Arc<RuntimeCache>,
}

impl QemuRuntimes {
    pub fn new(cache: Arc<RuntimeCache>) -> Self {
        QemuRuntimes { cache }
    }
}

impl Runtimes for QemuRuntimes {
    fn discover(&self) -> Vec<RuntimeCandidate> {
        discover_runtimes(self.cache.search())
    }

    fn override_dir(&self) -> Option<PathBuf> {
        self.cache
            .search()
            .explicit
            .as_ref()
            .map(|(d, _)| d.clone())
    }

    fn active_dir(&self) -> std::result::Result<PathBuf, String> {
        self.cache.locate().map(|(dir, _)| dir)
    }

    fn verify(&self, dir: &Path) -> std::result::Result<RuntimeFacts, String> {
        let (rt, check) = self.cache.verify(dir)?;
        let mut info = avm_qemu::RuntimeInfo::new(&rt, &check);
        info.dir = dir.to_path_buf();
        Ok(facts(&info))
    }

    fn select(&self, dir: Option<PathBuf>) {
        self.cache.select(dir);
    }

    fn current(&self) -> std::result::Result<RuntimeFacts, String> {
        self.cache.get_with_info().map(|(_, info)| facts(&info))
    }

    fn managed_root(&self) -> Option<PathBuf> {
        self.cache.search().managed_root.clone()
    }

    fn firmware(&self, secure_boot: bool) -> std::result::Result<String, String> {
        let rt = self.cache.get()?;
        let fw = firmware_for(&rt, secure_boot)?;
        Ok(format!(
            "{} ({})",
            fw.description.trim(),
            fw.descriptor.file_name().map_or_else(
                || fw.descriptor.display().to_string(),
                |n| n.to_string_lossy().into_owned()
            )
        ))
    }
}

fn facts(info: &avm_qemu::RuntimeInfo) -> RuntimeFacts {
    RuntimeFacts {
        dir: info.dir.clone(),
        version: info.version.clone(),
        managed: info.managed,
        manifest_id: info.manifest_id.clone(),
        verify_seconds: info.verify_seconds,
        source: info.source.to_owned(),
        notes: info.notes.clone(),
    }
}

/// One runtime in `runtime.list`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RuntimeView {
    /// Record id, once the runtime was verified or selected.
    pub id: Option<String>,
    pub dir: PathBuf,
    /// The directory name, usable as a reference.
    pub name: String,
    /// Inside the managed runtime root with a manifest entry.
    pub managed: bool,
    pub manifest_id: Option<String>,
    /// The version found at the last check, else the pinned one.
    pub version: Option<String>,
    /// `environment`, `managed-root`, `search-path`, `recorded`.
    pub found_by: Vec<&'static str>,
    pub present: bool,
    pub selected: bool,
    /// The rollback target.
    pub previous: bool,
    /// The runtime the next VM start uses.
    pub active: bool,
    /// When it last passed its check.
    pub verified_ms: Option<i64>,
    /// Why it cannot be used, if that is known without running it.
    pub problem: Option<String>,
}

/// `runtime.list`, and the result of `runtime.select` and
/// `runtime.rollback`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RuntimeList {
    pub runtimes: Vec<RuntimeView>,
    /// `AVM_QEMU_DIR`, which overrides the selection.
    pub override_dir: Option<PathBuf>,
    /// Why no runtime can be used, if so.
    pub active_problem: Option<String>,
    /// Pinned runtimes that `runtime.install` can install here (protocol
    /// 1.32; empty on Linux).
    pub installable: Vec<crate::InstallableRuntime>,
}

/// `runtime.verify`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RuntimeVerification {
    pub dir: PathBuf,
    pub ok: bool,
    pub facts: Option<RuntimeFacts>,
    pub problem: Option<String>,
}

fn dir_name(dir: &Path) -> String {
    dir.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| dir.display().to_string())
}

fn runtime_target(id: &str) -> Option<String> {
    Some(format!("runtime:{id}"))
}

impl Controller {
    /// Fails if any VM is active: the runtime must not change under it.
    fn ensure_no_active_vm(store: &Store) -> Result<()> {
        if let Some(vm) = store.list_vms()?.into_iter().find(|v| v.state.is_active()) {
            return Err(ControllerError::InvalidState(format!(
                "VM {:?} is {}; stop all VMs before changing the QEMU runtime",
                vm.config.name, vm.state
            )));
        }
        Ok(())
    }

    /// A runtime directory by reference: an absolute path, a directory name
    /// or manifest id of a visible runtime, or a record id (prefix of at
    /// least [`MIN_RUNTIME_PREFIX`]).
    fn find_runtime(&self, store: &Store, reference: &str) -> Result<PathBuf> {
        let reference = reference.trim();
        if reference.is_empty() {
            return Err(ControllerError::invalid("no runtime given"));
        }
        let path = Path::new(reference);
        if path.is_absolute() {
            return Ok(path.to_path_buf());
        }
        if reference.contains(['/', '\\']) {
            return Err(ControllerError::invalid(format!(
                "{reference:?} is a relative path; give an absolute path"
            )));
        }
        let mut found: Vec<PathBuf> = Vec::new();
        let mut add = |dir: &Path| {
            if !found.iter().any(|f| same_dir(f, dir)) {
                found.push(dir.to_path_buf());
            }
        };
        for c in self.runtimes.discover() {
            if dir_name(&c.dir) == reference || c.manifest_id.as_deref() == Some(reference) {
                add(&c.dir);
            }
        }
        let prefix = reference.to_ascii_lowercase();
        for r in store.list_runtimes()? {
            let by_id =
                r.id == prefix || (prefix.len() >= MIN_RUNTIME_PREFIX && r.id.starts_with(&prefix));
            if by_id || dir_name(&r.dir) == reference {
                add(&r.dir);
            }
        }
        match found.len() {
            1 => Ok(found.remove(0)),
            0 => Err(ControllerError::NotFound(format!(
                "no runtime {reference:?}; see `avm runtime list`, or give an absolute path"
            ))),
            _ => Err(ControllerError::Conflict(format!(
                "{reference:?} matches {} runtimes ({}); give the full path",
                found.len(),
                found
                    .iter()
                    .map(|d| d.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))),
        }
    }

    /// The visible and recorded runtimes.
    fn runtime_list(&self, store: &Store) -> Result<RuntimeList> {
        let records = store.list_runtimes()?;
        let previous = store.previous_runtime()?;
        let (active, active_problem) = match self.runtimes.active_dir() {
            Ok(dir) => (Some(dir), None),
            Err(e) => (None, Some(e)),
        };
        let is_active = |dir: &Path| active.as_deref().is_some_and(|a| same_dir(a, dir));
        let is_previous = |r: &RuntimeRecord| previous.as_ref().is_some_and(|p| p.id == r.id);
        let mut used = vec![false; records.len()];
        let mut views = Vec::new();
        for c in self.runtimes.discover() {
            // A runtime being installed, or left unfinished, is offered in
            // `installable`, not listed half-written.
            if self.unfinished_install(&c.dir) {
                continue;
            }
            let record = records.iter().position(|r| same_dir(&r.dir, &c.dir));
            let rec = record.map(|i| {
                used[i] = true;
                &records[i]
            });
            let mut found_by = vec![c.source.as_str()];
            if rec.is_some() {
                found_by.push("recorded");
            }
            views.push(RuntimeView {
                id: rec.map(|r| r.id.clone()),
                name: dir_name(&c.dir),
                managed: c.manifest_id.is_some(),
                manifest_id: c.manifest_id.clone(),
                version: rec
                    .map(|r| r.version.clone())
                    .or_else(|| self.checked_version(&c.dir))
                    .or(c.manifest_version),
                found_by,
                present: c.dir.is_dir(),
                selected: rec.is_some_and(|r| r.selected),
                previous: rec.is_some_and(is_previous),
                active: is_active(&c.dir),
                verified_ms: rec.and_then(|r| r.verified_ms),
                problem: c.problem,
                dir: c.dir,
            });
        }
        for (r, _) in records.iter().zip(used).filter(|(_, used)| !used) {
            if self.unfinished_install(&r.dir) {
                continue;
            }
            let present = r.dir.is_dir();
            views.push(RuntimeView {
                id: Some(r.id.clone()),
                dir: r.dir.clone(),
                name: dir_name(&r.dir),
                managed: r.managed,
                manifest_id: r.manifest_id.clone(),
                version: Some(r.version.clone()),
                found_by: vec!["recorded"],
                present,
                selected: r.selected,
                previous: is_previous(r),
                active: is_active(&r.dir),
                verified_ms: r.verified_ms,
                problem: (!present).then(|| "the directory no longer exists".to_owned()),
            });
        }
        Ok(RuntimeList {
            runtimes: views,
            override_dir: self.runtimes.override_dir(),
            active_problem,
            installable: self.installable(),
        })
    }

    /// The version the last passed `runtime.verify` of this controller found
    /// in `dir`, if any.
    fn checked_version(&self, dir: &Path) -> Option<String> {
        let checked = self.live.checked_versions.lock().unwrap();
        checked
            .iter()
            .find(|(d, _)| same_dir(d, dir))
            .map(|(_, v)| v.clone())
    }

    /// `runtime.list`. Runs no QEMU binary.
    pub fn list_runtimes(&self) -> Result<RuntimeList> {
        self.runtime_list(&self.store())
    }

    /// `runtime.verify`: checks a runtime now (default: the one the next VM
    /// start uses). A failed check is a result with `ok: false`.
    pub fn verify_runtime(&self, reference: Option<&str>) -> Result<RuntimeVerification> {
        let dir = match reference {
            Some(r) => self.find_runtime(&self.store(), r)?,
            None => self
                .runtimes
                .active_dir()
                .map_err(|e| ControllerError::Failed(format!("no QEMU runtime: {e}")))?,
        };
        // The check runs binaries and hashes files: not under the store lock.
        let result = self.runtimes.verify(&dir);
        {
            let mut checked = self.live.checked_versions.lock().unwrap();
            checked.retain(|(d, _)| !same_dir(d, &dir));
            if let Ok(facts) = &result {
                checked.push((dir.clone(), facts.version.clone()));
            }
        }
        if let Ok(facts) = &result {
            let mut store = self.store();
            let known = store
                .list_runtimes()?
                .into_iter()
                .find(|r| same_dir(&r.dir, &dir));
            if let Some(known) = known {
                store.record_runtime(&VerifiedRuntime {
                    dir: known.dir,
                    version: facts.version.clone(),
                    manifest_id: facts.manifest_id.clone(),
                    managed: facts.managed,
                })?;
            }
        }
        Ok(match result {
            Ok(facts) => RuntimeVerification {
                dir,
                ok: true,
                facts: Some(facts),
                problem: None,
            },
            Err(problem) => RuntimeVerification {
                dir,
                ok: false,
                facts: None,
                problem: Some(problem),
            },
        })
    }

    /// `runtime.select`: checks the runtime and uses it from now on.
    pub fn select_runtime(&self, client: &Caller, reference: &str) -> Result<RuntimeList> {
        self.change_runtime(client, "runtime.select", |ctl, store| {
            ctl.find_runtime(store, reference)
        })
    }

    /// `runtime.rollback`: selects the runtime selected before the current
    /// one, after checking it again.
    pub fn rollback_runtime(&self, client: &Caller) -> Result<RuntimeList> {
        self.change_runtime(client, "runtime.rollback", |_, store| {
            store.previous_runtime()?.map(|r| r.dir).ok_or_else(|| {
                ControllerError::InvalidState(
                    "no runtime was selected before the current one; nothing to roll back to"
                        .into(),
                )
            })
        })
    }

    fn change_runtime(
        &self,
        client: &Caller,
        action: &str,
        pick: impl FnOnce(&Controller, &Store) -> Result<PathBuf>,
    ) -> Result<RuntimeList> {
        // 1. Which runtime, and may it change now?
        let dir = {
            let mut store = self.store();
            let picked = crate::access::user_only(client, action)
                .and_then(|()| pick(self, &store))
                .and_then(|dir| {
                    Self::ensure_no_active_vm(&store)?;
                    Ok(dir)
                });
            match picked {
                Ok(dir) => dir,
                Err(e) => return self.audited(&mut store, client, action, None, |_| Err(e)),
            }
        };
        // 2. The check runs binaries and hashes files: not under the lock.
        let verified = self.runtimes.verify(&dir);
        // 3. Record and select it, unless a VM started meanwhile.
        let mut store = self.store();
        self.audited(&mut store, client, action, None, |store| {
            let facts = verified.map_err(|e| {
                ControllerError::Failed(format!("runtime {} refused: {e}", dir.display()))
            })?;
            Self::ensure_no_active_vm(store)?;
            // Keep the spelling of a directory recorded before.
            let dir = store
                .list_runtimes()?
                .into_iter()
                .find(|r| same_dir(&r.dir, &dir))
                .map_or(dir, |r| r.dir);
            let record = store.record_runtime(&VerifiedRuntime {
                dir,
                version: facts.version.clone(),
                manifest_id: facts.manifest_id.clone(),
                managed: facts.managed,
            })?;
            let record = store.select_runtime(&record.id)?;
            self.runtimes.select(Some(record.dir.clone()));
            let detail = format!(
                "{} (QEMU {}, {})",
                record.dir.display(),
                record.version,
                match &record.manifest_id {
                    Some(m) => format!("managed, manifest {m}"),
                    None => "unmanaged".into(),
                }
            );
            Ok(((), runtime_target(&record.id), Some(detail)))
        })?;
        self.runtime_list(&store)
    }
}
