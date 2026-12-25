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

use avm_domain::testnet;
use avm_domain::vm::MAX_NAME_LEN;
use avm_guest::testnet::TestNetwork;
use avm_storage::RunHelper;

use crate::Caller;
use crate::model::{CreateVmFromTemplate, VmDeleted};
use crate::{Actor, Controller, ControllerError, Result, VmDetail, vm_target};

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

/// The name of the file or folder that a run copies from the guest path
/// `path`: its own name, with its ending, safe on every host, at most 48
/// characters, never empty. A Windows device name needs something in front.
pub(crate) fn artifact_name(path: &str) -> String {
    const MAX: usize = 48;
    let base = path.rsplit(['/', '\\']).find(|c| !c.is_empty());
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    let mut name: String = base
        .unwrap_or_default()
        .chars()
        .map(|c| if plain(c) { c } else { '-' })
        .collect();
    if name.len() > MAX {
        let ending = name.rfind('.').map(|at| name[at..].to_owned());
        let ending = ending.filter(|e| e.len() <= 16).unwrap_or_default();
        name.truncate(MAX - ending.len());
        name.push_str(&ending);
    }
    // Windows drops a dot at the end.
    let name = name.trim_end_matches('.');
    if name.is_empty() { "x" } else { name }.to_owned()
}

// The suite's check allows what a VM may have.
const _: () = assert!(
    avm_test_spec::VCPUS.1 == avm_domain::vm::MAX_VCPUS
        && avm_test_spec::MEMORY_MIB.0 == avm_domain::vm::MIN_MEMORY_MIB
        && avm_test_spec::MEMORY_MIB.1 == avm_domain::vm::MAX_MEMORY_MIB
);

/// The name of a run's VM for a target: `run-<run>-<index>-<target>`, and
/// `-<helper>` after it for a helper's VM. The target's name is reduced to
/// the characters a VM name allows and cut to fit; two VMs of a run never
/// get the same name.
pub(crate) fn run_vm_name(run_id: &str, idx: u32, target: &str, helper: Option<&str>) -> String {
    let mut name = format!("run-{}-{idx}", &run_id[..8.min(run_id.len())]);
    let end = helper.map(|h| format!("-{h}")).unwrap_or_default();
    let tail = sanitize(target);
    if !tail.is_empty() {
        name.push('-');
        name.push_str(&tail);
    }
    name.truncate(MAX_NAME_LEN - end.len());
    format!("{}{end}", name.trim_end_matches('-'))
}

/// The network of a target with helpers as the VM at `port` sees it:
/// port 0 is the target's own VM (ADR-0041).
pub(crate) fn test_network(port: u8, helpers: &[RunHelper]) -> TestNetwork {
    let names =
        std::iter::once(testnet::TARGET_NAME).chain(helpers.iter().map(|h| h.name.as_str()));
    TestNetwork {
        outside_mac: testnet::OUTSIDE_MAC.to_owned(),
        mac: testnet::mac(port),
        address: testnet::address(port),
        network: testnet::network(),
        prefix_len: testnet::PREFIX_LEN,
        hosts: (0u8..)
            .zip(names)
            .map(|(port, name)| (testnet::address(port), name.to_owned()))
            .collect(),
    }
}

/// What a VM made for a run has beyond one of the user's.
pub(crate) struct ForRun<'a> {
    pub id: &'a str,
    pub network: Option<TestNetwork>,
}

impl Controller {
    /// Creates the disposable VM of target `idx` of a run, or that of its
    /// helper number `helper`, and records it on the target. The run must be queued or running. `client` is the
    /// caller who submitted the run (with the agent's name for MCP), so the
    /// audit log names who the engine acted for.
    pub fn create_run_vm(
        &self,
        client: &Caller,
        run_id: &str,
        idx: u32,
        helper: Option<u32>,
    ) -> Result<VmDetail> {
        let mut store = self.store();
        self.audited(&mut store, client, "vm.create", None, |store| {
            let run = store
                .run(run_id)?
                .ok_or_else(|| ControllerError::NotFound(format!("test run {run_id}")))?;
            let target = run.targets.iter().find(|t| t.idx == idx).ok_or_else(|| {
                ControllerError::NotFound(format!("target {idx} of test run {run_id}"))
            })?;
            let chosen = match helper {
                None => None,
                Some(h) => Some(target.helpers.get(h as usize).ok_or_else(|| {
                    ControllerError::NotFound(format!("helper {h} of target {idx} of {run_id}"))
                })?),
            };
            let (vm_id, template_id, template_ref) = match chosen {
                None => (&target.vm_id, &target.template_id, &target.template_ref),
                Some(h) => (&h.vm_id, &h.template_id, &h.template_ref),
            };
            if vm_id.is_some() {
                return Err(ControllerError::Conflict(format!(
                    "target {:?} of test run {run_id} already has a VM",
                    target.name
                )));
            }
            // The template the run resolved at submit time, by id, so a
            // template renamed meanwhile cannot swap in another disk.
            let template = template_id.clone().unwrap_or_else(|| template_ref.clone());
            let suite: avm_test_spec::Suite = serde_json::from_str(&run.spec_json)
                .map_err(|e| ControllerError::Internal(format!("the run's suite: {e}")))?;
            let on = chosen.map(|h| h.name.as_str());
            let size = suite.size(&target.name, on);
            // `when` is about the target, also for a step on a helper.
            let of_target = target.template_id.as_ref().unwrap_or(&target.template_ref);
            let family = store
                .template(of_target)?
                .and_then(|t| crate::suites::template_family(&t).ok());
            let watched = family.is_some_and(|f| suite.needs_screen(f, on));
            let req = CreateVmFromTemplate {
                name: run_vm_name(run_id, idx, &target.name, on),
                template,
                vcpus: size.vcpus,
                memory_mib: size.memory_mib,
                disk_size_bytes: None,
                display: watched.then_some(avm_domain::Display::Vga),
            };
            let port = helper.map_or(0, |h| h as u8 + 1);
            let for_run = ForRun {
                id: run_id,
                network: (!target.helpers.is_empty()).then(|| test_network(port, &target.helpers)),
            };
            let created = self.insert_from_template(store, &req, Some(&for_run))?;
            let vm = &created.0;
            let recorded = match helper {
                None => store.set_target_vm(run_id, idx, &vm.id, &vm.config.name),
                Some(h) => store.set_helper_vm(run_id, idx, h, &vm.id, &vm.config.name),
            };
            if let Err(e) = recorded {
                let vm = store
                    .vm(&vm.id)?
                    .ok_or_else(|| ControllerError::Internal("created VM vanished".into()))?;
                let _ = self.remove_vm(store, vm, false);
                return Err(e.into());
            }
            Self::note_maker(store, client, &created.0.id);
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
            self.live.ensure_free(store, &vm, Actor::Run(run_id))?;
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
    fn artifacts_keep_the_ending_of_their_name() {
        for (path, name) in [
            ("todo/todo.txt", "todo.txt"),
            (r"C:\logs\My App (2).log", "My-App--2-.log"),
            ("out", "out"),
            ("out/", "out"),
            ("a/b.tar.gz", "b.tar.gz"),
            (".config", ".config"),
            ("bericht.größe", "bericht.gr--e"),
            // Windows drops a dot at the end of a name.
            ("x..", "x"),
            ("..", "x"),
            ("", "x"),
            ("äöü.txt", "---.txt"),
        ] {
            assert_eq!(artifact_name(path), name, "{path:?}");
        }
        // A long name is cut before its ending.
        let long = artifact_name(&format!("{}.tar.gz", "y".repeat(99)));
        assert_eq!((long.len(), &long[45..]), (48, ".gz"));
        assert_eq!(artifact_name(&format!("a.{}", "y".repeat(99))).len(), 48);
    }

    #[test]
    fn run_vm_names_are_valid_vm_names() {
        let run = "0123456789abcdef0123456789abcdef";
        assert_eq!(run_vm_name(run, 0, "debian", None), "run-01234567-0-debian");
        assert_eq!(
            run_vm_name(run, 2, "Windows 11 (x64)", None),
            "run-01234567-2-Windows-11--x64"
        );
        assert_eq!(run_vm_name(run, 1, "äöü", None), "run-01234567-1");
        let long = run_vm_name(run, 3, &"x".repeat(200), None);
        assert_eq!(long.len(), MAX_NAME_LEN);
        // A helper's name stays whole, whatever the target is called.
        let helper = run_vm_name(run, 3, &"x".repeat(200), Some("server"));
        assert!(helper.ends_with("x-server") && helper.len() == MAX_NAME_LEN);
        for name in [helper, long, run_vm_name(run, 9, "a b-", None)] {
            let mut c = avm_domain::VmConfig::with_defaults(&name, avm_domain::GuestOs::Linux);
            c.name = name;
            assert!(c.validate_definition().errors.is_empty(), "{}", c.name);
        }
    }
}
