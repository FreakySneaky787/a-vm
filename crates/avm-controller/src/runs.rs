// SPDX-License-Identifier: Apache-2.0

//! The disposable VMs of test runs (ADR-0024, Phase 3 slice 2).
//!
//! A run in ephemeral mode creates one VM per target from the target's
//! template. The VM is hidden from `vm list` (unless `--all`) and, while
//! the run is queued or running, only the run may change it: clients that
//! try get "belongs to test run …" (`ensure_free`). Afterwards the run
//! deletes it, overlay, keys and directory included, or keeps it for
//! inspection.
//!
//! These operations are for the test engine inside `avmd`. They take the
//! run id from the engine, never from a request, and are not exposed over
//! IPC.

use avm_domain::vm::MAX_NAME_LEN;

use crate::Caller;
use crate::model::{CreateVmFromTemplate, VmDeleted};
use crate::{Actor, Controller, ControllerError, Result, VmDetail, ensure_free, vm_target};

/// `s` with every character but ASCII letters, digits, `-` and `_`
/// replaced by `-`, and without `-` at either end; may be empty.
fn sanitize(s: &str) -> String {
    let mapped: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    mapped.trim_matches('-').to_owned()
}

/// A file or directory name made from a target, step or artifact name:
/// safe on every host, at most 48 characters, never empty.
pub(crate) fn safe_component(s: &str) -> String {
    let mut out = sanitize(s);
    out.truncate(48);
    let out = out.trim_end_matches('-');
    if out.is_empty() {
        "x".into()
    } else {
        out.to_owned()
    }
}

/// The name of a run's VM for a target: `run-<run>-<index>-<target>`,
/// with the target's name reduced to the characters a VM name allows and
/// cut to fit.
pub(crate) fn run_vm_name(run_id: &str, idx: u32, target: &str) -> String {
    let mut name = format!("run-{}-{idx}", &run_id[..8.min(run_id.len())]);
    let tail = sanitize(target);
    if !tail.is_empty() {
        name.push('-');
        name.push_str(&tail);
    }
    name.truncate(MAX_NAME_LEN);
    name.trim_end_matches('-').to_owned()
}

impl Controller {
    /// Creates the disposable VM of target `idx` of a run and records it
    /// on the target. The run must be queued or running. `client` is the
    /// caller who submitted the run (with the agent's name for MCP), so the
    /// audit log names who the engine acted for.
    pub fn create_run_vm(&self, client: &Caller, run_id: &str, idx: u32) -> Result<VmDetail> {
        let mut store = self.store();
        self.audited(&mut store, client, "vm.create", None, |store| {
            let run = store
                .run(run_id)?
                .ok_or_else(|| ControllerError::NotFound(format!("test run {run_id}")))?;
            let target = run.targets.iter().find(|t| t.idx == idx).ok_or_else(|| {
                ControllerError::NotFound(format!("target {idx} of test run {run_id}"))
            })?;
            if target.vm_id.is_some() {
                return Err(ControllerError::Conflict(format!(
                    "target {:?} of test run {run_id} already has a VM",
                    target.name
                )));
            }
            // The template the run resolved at submit time, by id, so a
            // template renamed meanwhile cannot swap in another disk.
            let template = target
                .template_id
                .clone()
                .unwrap_or_else(|| target.template_ref.clone());
            let req = CreateVmFromTemplate {
                name: run_vm_name(run_id, idx, &target.name),
                template,
                vcpus: None,
                memory_mib: None,
                disk_size_bytes: None,
                display: None,
            };
            let created = self.insert_from_template(store, &req, Some(run_id))?;
            let vm = &created.0;
            if let Err(e) = store.set_target_vm(run_id, idx, &vm.id, &vm.config.name) {
                let vm = store
                    .vm(&vm.id)?
                    .ok_or_else(|| ControllerError::Internal("created VM vanished".into()))?;
                let _ = self.remove_vm(store, vm, false);
                return Err(e.into());
            }
            Ok(created)
        })
    }

    /// Deletes a disposable VM of a run without a trace: its records, its
    /// overlay, its keys and its directory. The VM must be stopped. `client`
    /// as for [`Controller::create_run_vm`].
    pub fn delete_run_vm(&self, client: &Caller, run_id: &str, vm: &str) -> Result<VmDeleted> {
        let mut store = self.store();
        let found = Self::find_vm(&store, vm);
        let target = found.as_ref().ok().and_then(|vm| vm_target(&vm.id));
        self.audited(&mut store, client, "vm.delete", target, |store| {
            let vm = found?;
            if vm.run_id.as_deref() != Some(run_id) {
                return Err(ControllerError::InvalidState(format!(
                    "VM {:?} does not belong to test run {run_id}",
                    vm.config.name
                )));
            }
            ensure_free(store, &vm, Actor::Run(run_id))?;
            let (deleted, target, detail) = self.remove_vm(store, vm, false)?;
            let detail = detail.map(|d| format!("{d}, for test run {run_id}"));
            Ok((deleted, target, detail))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_components_are_plain_names() {
        assert_eq!(safe_component("build & test"), "build---test");
        assert_eq!(safe_component("../etc/passwd"), "etc-passwd");
        assert_eq!(safe_component("äöü"), "x");
        assert_eq!(safe_component(&"y".repeat(99)).len(), 48);
    }

    #[test]
    fn run_vm_names_are_valid_vm_names() {
        let run = "0123456789abcdef0123456789abcdef";
        assert_eq!(run_vm_name(run, 0, "debian"), "run-01234567-0-debian");
        assert_eq!(
            run_vm_name(run, 2, "Windows 11 (x64)"),
            "run-01234567-2-Windows-11--x64"
        );
        assert_eq!(run_vm_name(run, 1, "äöü"), "run-01234567-1");
        let long = run_vm_name(run, 3, &"x".repeat(200));
        assert_eq!(long.len(), MAX_NAME_LEN);
        for name in [long, run_vm_name(run, 9, "a b-")] {
            let mut c = avm_domain::VmConfig::with_defaults(&name, avm_domain::GuestOs::Linux);
            c.name = name;
            assert!(c.validate_definition().errors.is_empty(), "{}", c.name);
        }
    }
}
