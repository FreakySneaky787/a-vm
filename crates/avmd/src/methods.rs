// SPDX-License-Identifier: Apache-2.0

//! JSON-RPC methods of `avmd`. Each method parses its params, calls one
//! [`Controller`] operation and serializes the result; no logic lives here.
//!
//! | Method | Params | Result |
//! |---|---|---|
//! | `ping` | – | `{"pong": true}` |
//! | `version` | – | server version, protocol, pid, `active`: running VMs, builds, runs, snapshots, clones, imports and other copies |
//! | `vm.list` | `{all?}` | `[VmSummary]`; the disposable VMs of test runs (with `run_id`) only with `all` (protocol 1.15) |
//! | `vm.show` | `{vm}` | `VmDetail` (`run_id` for the disposable VM of a test run, protocol 1.15), with `last_error` once a start failed, a run crashed or a readiness check failed, and for a VM with guest integration `guest` (`{profile, user, template?, readiness_check, readiness?: {ready, at_ms, took_ms, error?, hint?}}`, protocol 1.13) |
//! | `vm.logs` | `VmLogsRequest` (`{vm, log?, lines?}`) | `VmLogs`: the end of each log file, cleaned of control characters |
//! | `vm.screen` | `{vm, wait_still_secs?}` (default 5, at most 60; protocol 1.47, ADR-0043) | `{vm_id, vm_name, width, height, still?, picture_id?, png_base64}`: a picture of a running VM's screen (`picture_id` names it for `picture.cut`, since 1.50), taken once nothing new has shown for a second, or at the end of the wait with `still: false`; 0 takes it at once, and `still` is missing. Sends `vm.screen_progress` (`{}`) a few times a second; a caller that disconnects ends it. `vm.show` says in `screen_used` (`{by, at_ms}`) which agent last looked at or used the screen in this run of the VM |
//! | `vm.input` | `{vm, actions, screen?, base_dir?, find_secs?}` (protocol 1.47, ADR-0043; the actions are those of `avm_test_spec::input`, positions are pixels of the screen. Since 1.49 a click can name an excerpt of the screen, ADR-0044: a relative path starts in `base_dir`, and `find_secs`, default 10, at most 60, is how long the call waits for all of them) | `{vm_id, vm_name, actions, screen?, screen_error?}`: uses the mouse and the keyboard of a running VM, and shows its screen afterwards as `vm.screen` does, unless `screen` is false. If one action makes no sense, nothing is done. One input at a time per VM; a second one waits up to 10 s. Refused for the VMs of an active test run. Sends `vm.input_progress` (`{}`); when the caller disconnects, the rest is not done. Neither the text nor the keys nor the positions are logged or audited |
//! | `picture.cut` | `{from, area, file?, replace?}` (protocol 1.50, ADR-0044; `from` is `{run, picture}`, one of the `pictures` that `test.show` lists for a target of an ended run, or `{vm, picture}`, the `picture_id` that came with a picture of a running VM; `avmd` keeps the last three of each VM in memory; `area` is `[x, y, width, height]` in pixels) | `{width, height, places?, file?, png_base64}`: cuts an excerpt for the step `shows` and for clicks. `places` says in how many places the picture shows it, up to 100. Without `file` nothing is written. A file that is there is refused without `replace`, and only a PNG file is replaced. Refuses what the check of a suite refuses. Audited when it writes a file |
//! | `vm.create` | `CreateVm` (`{name, guest_os?, vcpus?, memory_mib?, firmware?, disk_size_bytes?, disk_bus?, cdrom?, display?}`) | `VmDetail`; `display` (`vga` or `none`, protocol 1.28) overrides the guest OS's default; `cdrom` (protocol 1.26) names a medium of the catalog that is attached and booted from, checked before anything is created; such a VM also gets a display (`vga`) |
//! | `vm.edit` | `{vm, changes: VmChanges}` | `VmDetail` |
//! | `vm.delete` | `{vm, keep_disks?}` | `VmDeleted`; the VM's snapshots go with it, and while it has any, `keep_disks` is refused |
//! | `snapshot.list` | `{vm}` (protocol 1.39, ADR-0035) | `[SnapshotView]` (`{id, name, state, created_ms, disk_size_bytes}`), newest first; `state` is `ready`, or `creating`/`deleting` for an unfinished one, which can only be deleted. `vm.show` has them as `snapshots`, and `restoring` (a snapshot's name) while going back was interrupted |
//! | `snapshot.create` | `{vm, name}` | `VmDetail`: saves the disk, the firmware variables and the TPM state of a VM that is off |
//! | `snapshot.restore` | `{vm, snapshot, snapshot_first?}` | `VmDetail`: goes back; everything since that snapshot is lost unless `snapshot_first` saves it as `before-going-back` |
//! | `snapshot.delete` | `{vm, snapshot}` | `VmDetail` |
//! | `vm.clone` | `{vm, name}` (protocol 1.39, ADR-0035) | `VmDetail` of the copy, which is independent and has no snapshots; sends `vm.clone_progress` (`{percent}`). A caller that disconnects cancels it, and nothing is left behind |
//! | `vm.export` | `{vm, path, format?}` (protocol 1.44, ADR-0039) | `{vm, path, format, file_bytes, size_bytes, guest_os, firmware, disk_bus, vcpus, memory_mib}`: the disk of a VM that is off, with its templates and without its snapshots, in the new file `path` (absolute; `qcow2`, `vmdk` or `vhdx`, from its ending unless `format` says it); sends `vm.export_progress` (`{percent}`). A caller that disconnects cancels it, and nothing is left behind |
//! | `disk.list` | – | `[DiskView]` |
//! | `disk.show` | `{disk}` | `DiskView` |
//! | `disk.create` | `CreateDisk` | `DiskView` |
//! | `disk.attach` | `{disk, vm, bus?}` | `VmDetail` |
//! | `disk.detach` | `{disk}` | `VmDetail` |
//! | `disk.resize` | `{disk, size_bytes}` | `DiskView` |
//! | `disk.delete` | `{disk}` | `DiskDeleted` |
//! | `audit.list` | `{limit?, before?, client?, agent?, action?, target?}` (filters since protocol 1.30) | `[AuditView]`, newest first; `before` is a `seq` (the next page), `action` an action or its family (`vm`) |
//! | `vm.start` | `{vm}` | `VmDetail` once it runs |
//! | `vm.pause` | `{vm}` | `VmDetail` |
//! | `vm.resume` | `{vm}` | `VmDetail` |
//! | `vm.shutdown` | `ShutdownVm` (`{vm, timeout_secs?, force_after_timeout?}`) | `VmDetail`, `shutting_down` |
//! | `vm.force_stop` | `{vm}` | `VmDetail`, `stopped` |
//! | `events.subscribe` | – | `{"subscribed": true}`; then `vm.state_changed` notifications with a `VmEvent` |
//! | `vm.import` | `ImportVm` (`{name, image, guest_os?, vcpus?, memory_mib?, firmware?, disk_bus?, disk_size_bytes?, display?}`) | `VmDetail`; `display`: protocol 1.28 |
//! | `vm.attach_media` | `AttachMedia` (`{vm, media, boot?}`) | `VmDetail` |
//! | `vm.detach_media` | `{vm, media}` | `VmDetail` |
//! | `media.list` | – | `[MediaView]` |
//! | `media.show` | `{media}` | `MediaView` |
//! | `media.add` | `AddMedia` (`{path, name?, copy?}`) | `MediaView` |
//! | `media.remove` | `{media}` | `MediaDeleted` |
//! | `media.verify` | `{media}` | `MediaCheck` |
//! | `runtime.list` | – | `RuntimeList` |
//! | `runtime.verify` | `{runtime?}` | `RuntimeVerification` |
//! | `runtime.select` | `{runtime}` | `RuntimeList` |
//! | `runtime.rollback` | – | `RuntimeList` |
//! | `runtime.install` | `{id?}` (protocol 1.32, ADR-0032) | `RuntimeInstalled` (`{manifest_id, dir, facts, downloaded, installer_sha512}`): downloads, checks and installs a runtime the compiled-in manifest pins for this host (Windows only), as the user, without elevation; sends `runtime.progress` (`{phase: download|verify|install|check, bytes?, total_bytes?}`). The runtime is recorded, not selected. User-only; a caller that disconnects cancels it. `runtime.list` has `installable` since 1.32 |
//! | `doctor` | – | `DoctorReport` |
//! | `console.open` | `{vm, embed_origin?}` (`embed_origin`: protocol 1.27, desktop client only, `tauri://localhost` or `http://tauri.localhost`; that origin may frame the viewer page) | `{url, port, connect_within_secs}`; the URL holds a single-use token (ADR-0013) |
//! | `template.list` | – | `[TemplateView]` |
//! | `template.show` | `{template}` | `TemplateView`, with `progress` while it builds and, once ready, `guest_agent` (`pinned`, `package_manager` or `none`; protocol 1.22) |
//! | `template.create` | `CreateTemplate` (`{name, guest_os?, image?, iso?, edition?, firmware?, user?, build_timeout_secs?, offline?, boot_menu_enter?, ready_text?, login_user?, login_password?, from?, setup?, shell?, vcpus?, memory_mib?, disk_size_bytes?, from_vm?}`: Linux from `image`, Windows 11 from `iso`, protocol 1.11; `offline` cuts a Linux build guest off the network, protocol 1.22; a Linux template from `iso` is an ISO template: the ISO is copied and booted once, VMs boot it live, `boot_menu_enter` (default true) and `ready_text` set how, protocol 1.35; `login_user` and `login_password` give it a serial console login on `ttyS1`, read from the ISO's boot loader, protocol 1.36; the password is kept only in the store; with `from` it is made from that template by running the script `setup` in a guest of it, protocol 1.42, ADR-0038; with `from_vm` and `name` alone it is made from a copy of that VM, which is off and came from a template, protocol 1.43) | `TemplateView` in state `building`; the build runs on, poll `template.show` |
//! | `template.delete` | `{template, stop_build?}` | `TemplateDeleted`; a template that is being built is refused, or with `stop_build` (protocol 1.38) its build is ended first |
//! | `vm.wait_ready` | `{vm, timeout_secs?}` (default 300, at most 3600) | `GuestReady` (`{id, name, seconds, agent_seconds?, ssh_port}`) once the guest answers on its channel; otherwise an error with the reason, which also becomes the VM's last error |
//! | `guest.exec` | `GuestExec` (`{vm, program, args?, cwd?, env?, timeout_secs?, stream?, shell?}`; Windows guests and `shell` (`sh` or `powershell`, then `program` is the script) since protocol 1.12) | `ExecResult` (`{exec_id, vm_id, outcome, exit_code?, seconds, stdout, stderr}`, each stream `{bytes, truncated, base64?}`); first a `guest.exec_started` notification `{exec_id}`, and with `stream` the output as `guest.output` `{exec_id, stream, base64}` and every 5 s `guest.exec_progress` |
//! | `guest.cancel` | `{exec_id}` | `{"cancelled": true}`; the `guest.exec` call ends with outcome `cancelled` |
//! | `guest.upload` | `GuestUpload` (`{vm, source, dest, exclude?, timeout_secs?}`; `source` an absolute host path) | `TransferResult` (`{vm_id, kind, files, directories, bytes, skipped, skipped_paths, excluded, seconds}`); every 5 s a `guest.transfer_progress` notification `{bytes, files, seconds}` |
//! | `guest.set_password` | `GuestSetPassword` (`{vm, password, wait_secs?}`, protocol 1.34) | `PasswordSet` (`{vm_id, vm_name, user}`): sets the password of a template VM's guest account for logins at its console; with `wait_secs` (at most 1800) it first waits that long for the guest to be ready. The password goes to the guest on the SSH session's stdin and is never stored, logged, audited or returned; SSH logins with a password stay off |
//! | `guest.login` | `GuestLogin` (`{vm, password?, screen?}`, protocol 1.48, ADR-0043) | `LoggedIn` (`{vm_id, vm_name, user, opened, screen?, screen_error?}`): opens the desktop of a Windows VM from a template, or does nothing if it is open (`opened: false`). `password` is checked in the guest and then typed at the VM's keyboard. Without one, `avmd` sets a random password, uses it and forgets it, but only in a VM that an agent made and nobody has set a password in since; elsewhere the call is refused. The picture as for `vm.input`. Sends `guest.login_progress` (`{}`); when the caller disconnects, nothing more is typed. Refused for the VMs of an active test run. The password is never stored, logged, audited or returned |
//! | `guest.open` | `GuestOpen` (`{vm, program, args?, cwd?, env?, screen?}`, protocol 1.48) | `Opened` (`{vm_id, vm_name, pid?, asks, screen?, screen_error?}`): starts a program, or opens a document, on the open desktop of a Windows VM and leaves it running. `asks`: it has not started, because Windows asks something on the screen first. Sends `guest.open_progress` (`{}`). Audited with the program and the number of arguments |
//! | `guest.download` | `GuestDownload` (`{vm, source, dest, force?, timeout_secs?}`; `dest` an absolute host path) | `TransferResult`; progress as for `guest.upload` |
//! | `vm.create_from_template` | `CreateVmFromTemplate` (`{name, template, vcpus?, memory_mib?, disk_size_bytes?, display?}`) | `VmDetail` with `config.guest`; `display`: protocol 1.28 |
//! | `test.validate` | `ValidateSuite` (`{file}` an absolute host path, or `{yaml, base_dir?}`; protocol 1.14) | `SuiteCheck` (`{valid, name?, spec_hash?, project_dir?, targets: [{name, template, template_id?, family?}], helpers?, issues: [{path, message}]}`; `helpers` like `targets`, protocol 1.46; `notes?` like `issues`: what is probably not meant as it is written, which stops nothing); a suite with findings is a result with `valid: false`, an unreadable file an error |
//!
//! | `test.run` | `{file|yaml, base_dir?, preserve?, wait?}` (protocol 1.16) | `RunView` (`{id, suite_name, spec_hash, state, dir, targets: [{idx, name, template, vm_id?, vm_name?, state, error?, vm_preserved, helpers?: [{name, template, template_id?, vm_id?, vm_name?}], steps: [{idx, phase, name, on?, result, exit_code?, seconds?, message?}]}], …}`); the suite is checked as by `test.validate` and refused with its findings before anything starts. Without `wait` it returns once the run is queued; with `wait` it sends `test.event` notifications (`{event: target|step_started|output|step_finished|finished, run_id, …}`, output as `base64`) and returns the finished run |
//! | `test.watch` | `{run}` | as `test.run` with `wait`, for a run that is already going; the finished run. A `test.run` caller with `wait` that disconnects cancels its run (protocol 1.17) |
//! | `project.detect` | `{dir}` an absolute host path (protocol 1.33) | `ProjectDetection` (`{dir, kinds, suggestion, notes}`): a suite without targets proposed from the folder's top level (`avm_test_spec::detect`; kinds `rust`, `node`, `python`, `go`, `dotnet`, `make`), with notes on what the guests still need. Lists the folder and reads `package.json` (at most 1 MiB); runs nothing, not audited. For an agent the folder must lie in its paths |
//! | `test.starter` | `{template}` (protocol 1.37) | `{template, yaml}`: a suite with the first checks of a ready ISO template (`avm_test_spec::starter`), valid as it is; other templates are refused. Writes and runs nothing, not audited |
//! | `test.parse` | `{yaml}` (protocol 1.29) | `{suite?, issues: [{path, message}]}`: the suite model as JSON once the text parses, with the document's own findings (no template or file checks; those are `test.validate`'s). Reads nothing from disk |
//! | `test.render` | `{suite}` (the model as `test.parse` gives it; protocol 1.29) | `{yaml?, issues}`: the model written as YAML in `avm-test-spec`'s canonical form, with its findings; a model that does not fit the schema has only the finding. Comments are not kept |
//! | `test.schema` | – | the JSON Schema (draft 2020-12) of the suite, for editors (protocol 1.20). `test.run` also takes `vm`: persistent mode on an existing, running VM of the user's with guest access; the suite must have one target, `preserve` is refused, and the VM is not started, stopped or deleted. While the run is active, clients cannot change or act inside that VM |
//! | `test.delete_run` | `{run}` | `{id, suite_name, leftover?}` (until protocol 1.21 a bare `null`, which clients read as a missing result); deletes an ended run with its logs, artifacts and reports. Refused while it runs or while a VM it kept exists (protocol 1.19). `test.show` and `test.run` results carry `report` and `junit` paths once a run has ended |
//! | `settings.list` | – | `[SettingView]` (`{key, value, default, set, bytes, description}`): the scheduler's ceilings `max_concurrent_runs`, `max_vcpus`, `max_guest_ram`, `min_free_disk`, `max_artifact_bytes` (protocol 1.18), and `keep_runs`, the number of ended runs that are kept (0: all) |
//! | `settings.set` | `{key, value}` | `SettingView`; the value is checked against the setting's range |
//! | `settings.reset` | `{key}` | `SettingView` back at its default |
//! | `storage.usage` | – | `StorageUsage` (`{data_dir, free_bytes?, items_bytes, other_bytes, items: [{kind, id, name, bytes, vm_id?, run_id?, run_active, managed, in_data_dir, state?}]}`): what each template, VM, disk, run and medium takes on the host, largest first (protocol 1.31) |
//! | `test.cancel` | `{run}` | `RunView`; the run's command or transfer ends at once, its remaining steps and targets become `cancelled`, its VMs are deleted (protocol 1.17) |
//! | `test.runs` | `{limit?}` | `[RunView]` newest first, without steps |
//! | `test.show` | `{run}` | `RunView` |
//! | `test.picture` | `{run, picture}` (protocol 1.51, ADR-0044; `picture` is one of the `pictures` that `test.show` lists for a target of an ended run) | `{width, height, png_base64}`. Refuses any other name before it is used as a path |
//! | `test.history` | `{run, limit?}` (default 20, at most 100; protocol 1.45, ADR-0040) | `{suite_name, suite_file?, runs: [{id, state, created_ms, seconds?}], steps: [{target, phase, name, results, flaky?}]}`: the ended runs of the suite that `run` is one of, newest first; `results` has each run's result of the step or `null`, and `flaky` is `{passed, not_passed}` on the same input |
//! | `test.report` | `{run, format?, limit_bytes?}` (default 1 000 000, at least 1024; `format` is `markdown` or, since 1.45, `html`) | `{id, format, text}`: a Markdown report of an ended run with the last lines of failed steps' logs, for people and CI job summaries (protocol 1.25, ADR-0030). `test.run` also takes `targets` (names) since 1.25: only those targets of the suite run; an unknown name is refused. Since 1.38 it takes `templates` (`{<template named in the suite>: <template to use>}`); a name no target uses is refused |
//! | `mcp.status` | – | `McpStatus` (`{enabled, allowed_dirs, project_dir?}`; protocol 1.23; `allowed_dirs` and the calling agent's `project_dir` since 1.24) |
//! | `support.report` | `{vm? | template?, guest_output?}` (protocol 1.40, ADR-0036) | `{text}`: what a bug report needs, without names and secrets; at most 59,000 characters. Not audited; MCP callers get `NOT_ALLOWED` |
//! | `mcp.enable` | – | `McpStatus`; user-only: MCP callers get `NOT_ALLOWED` (ADR-0027) |
//! | `mcp.disable` | – | `McpStatus`; user-only |
//! | `mcp.allow` | `{dir}` (absolute) | `McpStatus`; user-only; agents may use the directory and everything below it (protocol 1.24) |
//! | `mcp.disallow` | `{dir}` | `McpStatus`; user-only |
//!
//! MCP clients (`client: "mcp"`, which may send `project_dir` and `agent` in
//! the handshake since protocol 1.23) are refused with `NOT_ALLOWED`
//! (-32014) at the handshake and at every request while MCP is disabled.
//! Since protocol 1.24 (ADR-0027): every host path an MCP client names
//! (`media.add`, `vm.import`, `template.create`, `guest.upload`,
//! `guest.download`, `test.validate`, `test.run`, including the project
//! directory a suite names) must resolve into its project directory or a
//! directory allowed with `mcp.allow`, and never into A-VM's data or
//! runtime directory; otherwise `NOT_ALLOWED`. `runtime.select`,
//! `runtime.rollback`, `settings.set`, `settings.reset` and `mcp.*` changes
//! are user-only. Audit entries of MCP clients carry `client_detail`, the
//! agent's name and version.
//!
//! `vm` is a VM name or id; `disk` is a disk id or a unique prefix of it. `media`
//! is a medium name or a unique id prefix. `runtime` is an absolute directory,
//! a runtime directory name or manifest id, or a unique record id prefix.
//! `template` is a template name or a unique id prefix.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use avm_controller::{
    AddMedia, AttachMedia, AuditQuery, Caller, CloneVm, Controller, ControllerError, CreateDisk,
    CreateSnapshot, CreateTemplate, CreateVm, CreateVmFromTemplate, DetectProject, ExecEvent,
    ExportVm, GuestDownload, GuestExec, GuestLogin, GuestOpen, GuestSetPassword, GuestUpload,
    ImportVm, PictureCut, ReportHost, ReportRequest, RestoreSnapshot, RunEvent, RunSuite,
    ScreenRequest, ShutdownVm, SnapshotRef, StarterSuite, TransferProgress, ValidateSuite,
    VmChanges, VmInput, VmLogsRequest,
};
use avm_domain::{ClientKind, DiskBus};
use avm_ipc::protocol::{RpcError, codes, protocol_version};
use avm_ipc::{Handler, Notifier, Session};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

/// How often a method reports its progress, and so notices that the client
/// has gone.
const PROGRESS_EVERY: Duration = Duration::from_millis(250);

/// Name of the VM state notification.
pub const STATE_CHANGED: &str = "vm.state_changed";
/// Name of the test run notification.
pub const TEST_EVENT: &str = "test.event";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ParseSuite {
    yaml: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RenderSuite {
    suite: serde_json::Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TestRun {
    file: Option<PathBuf>,
    yaml: Option<String>,
    base_dir: Option<PathBuf>,
    #[serde(default)]
    preserve: bool,
    /// Persistent mode: run on this existing, running VM.
    #[serde(default)]
    vm: Option<String>,
    /// Only these targets of the suite (protocol 1.25).
    #[serde(default)]
    targets: Vec<String>,
    /// Name in the suite → template to use (protocol 1.38).
    #[serde(default)]
    templates: BTreeMap<String, String>,
    /// Stream the run's events and return when it has ended.
    #[serde(default)]
    wait: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RunReport {
    run: String,
    #[serde(default)]
    format: ReportFormat,
    #[serde(default)]
    limit_bytes: Option<usize>,
}

/// The formats of `test.report`.
#[derive(Deserialize, Default)]
#[serde(rename_all = "snake_case")]
enum ReportFormat {
    #[default]
    Markdown,
    Html,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RunHistory {
    run: String,
    #[serde(default)]
    limit: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RunRef {
    run: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RunPictureRef {
    run: String,
    picture: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetSetting {
    key: String,
    value: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingRef {
    key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct McpDir {
    dir: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListRuns {
    limit: Option<u32>,
}

/// Sends a run's events to the caller until the run ends (`true`) or the
/// caller is gone (`false`).
fn forward_run(notifier: &Notifier, events: &Receiver<RunEvent>) -> bool {
    loop {
        match events.recv_timeout(Duration::from_millis(500)) {
            Ok(event) => {
                let params = serde_json::to_value(&event).unwrap_or(Value::Null);
                if notifier.notify(TEST_EVENT, params).is_err() {
                    return false;
                }
            }
            Err(RecvTimeoutError::Timeout) if notifier.is_closed() => return false,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return true,
        }
    }
}

pub(crate) struct AvmdHandler {
    pub pid: u32,
    pub started: SystemTime,
    pub controller: Arc<Controller>,
    /// Where `avmd.log` is, for `support.report`.
    pub run_dir: avm_ipc::rundir::RunDir,
    /// Connections with an event forwarder.
    pub subscribed: std::sync::Arc<Mutex<HashSet<u64>>>,
    /// The pinned noVNC release for console sessions.
    pub novnc_dir: Option<std::path::PathBuf>,
}

impl AvmdHandler {
    /// Forwards VM state changes to one client on a thread of its own,
    /// until the client disconnects. Subscribing twice is harmless.
    fn subscribe(&self, session: &Session, notifier: &Notifier) -> Result<Value, RpcError> {
        let id = session.connection_id;
        let fresh = self
            .subscribed
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(id);
        if fresh {
            let events = self.controller.subscribe();
            let notifier = notifier.clone();
            let subscribed = std::sync::Arc::clone(&self.subscribed);
            let spawned = std::thread::Builder::new()
                .name(format!("events-{id}"))
                .spawn(move || {
                    loop {
                        match events.recv_timeout(Duration::from_millis(500)) {
                            Ok(event) => {
                                let params = serde_json::to_value(&event).unwrap_or(Value::Null);
                                if notifier.notify(STATE_CHANGED, params).is_err() {
                                    break;
                                }
                            }
                            Err(RecvTimeoutError::Timeout) if !notifier.is_closed() => {}
                            Err(_) => break,
                        }
                    }
                    subscribed
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .remove(&id);
                });
            if let Err(e) = spawned {
                self.subscribed
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(&id);
                return Err(RpcError::new(
                    codes::INTERNAL_ERROR,
                    format!("cannot start the event forwarder: {e}"),
                ));
            }
        }
        Ok(json!({ "subscribed": true }))
    }
}

impl AvmdHandler {
    /// Opens a console session (ADR-0013): checks and audit in the
    /// controller, the session in `avm-console`. The noVNC files are read
    /// and verified for every session. The URL holds the token: it goes to
    /// the client only, never into a log or the audit.
    /// Who calls, from the handshake (ADR-0027).
    fn caller(&self, session: &Session) -> Caller {
        if session.client == ClientKind::Mcp {
            let agent = session.agent.as_ref().map(|a| a.to_string());
            self.controller
                .mcp_caller(session.project_dir.as_deref(), agent)
                .0
        } else {
            Caller::of(session.client)
        }
    }

    fn open_console(
        &self,
        client: &Caller,
        vm: &str,
        embed_origin: Option<&'static str>,
    ) -> Result<Value, RpcError> {
        let session = self.controller.open_console(client, vm, |socket| {
            let dir = self
                .novnc_dir
                .as_deref()
                .ok_or("no noVNC directory: set AVM_NOVNC_DIR or run scripts/fetch-novnc.sh")?;
            let assets = std::sync::Arc::new(avm_console::NovncAssets::load(dir)?);
            let name = vm.to_owned();
            avm_console::open_session_framed(
                socket.to_path_buf(),
                assets,
                CONSOLE_CONNECT_WITHIN,
                embed_origin,
                move |end| {
                    crate::log(&format!(
                        "console session of VM {name:?} ended after {:.1} s: {} \
                         (viewer connected: {}, {} bytes to the guest, {} to the viewer)",
                        end.duration.as_secs_f64(),
                        end.reason,
                        end.connected,
                        end.bytes_to_guest,
                        end.bytes_to_viewer
                    ));
                },
            )
            .map_err(|e| format!("cannot open a console listener: {e}"))
        });
        let session = session.map_err(rpc_error)?;
        Ok(json!({
            "url": session.url,
            "port": session.port,
            "connect_within_secs": session.connect_within.as_secs(),
        }))
    }
}

/// How long a console session waits for its viewer.
const CONSOLE_CONNECT_WITHIN: Duration = Duration::from_secs(120);

/// The desktop application's own origins: Tauri's custom scheme on Linux
/// and macOS, and WebView2's virtual host on Windows (ADR-0013 amendment,
/// Phase 5 slice 5). No browser presents these for a web page.
const APP_ORIGINS: [&str; 2] = ["tauri://localhost", "http://tauri.localhost"];

/// The origin that may frame a console's viewer page: only the desktop
/// application may ask, and only for its own origin.
fn embed_origin(client: ClientKind, asked: Option<&str>) -> Result<Option<&'static str>, RpcError> {
    let Some(asked) = asked else {
        return Ok(None);
    };
    if client != ClientKind::Desktop {
        return Err(RpcError::new(
            codes::INVALID_PARAMS,
            "embed_origin is only for the A-VM desktop application",
        ));
    }
    APP_ORIGINS
        .into_iter()
        .find(|o| *o == asked)
        .map(Some)
        .ok_or_else(|| {
            RpcError::new(
                codes::INVALID_PARAMS,
                format!("embed_origin {asked:?} is not the desktop application's origin"),
            )
        })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConsoleOpen {
    vm: String,
    #[serde(default)]
    embed_origin: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VmRef {
    vm: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditVm {
    vm: String,
    changes: VmChanges,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteVm {
    vm: String,
    #[serde(default)]
    keep_disks: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DiskRef {
    disk: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AttachDisk {
    disk: String,
    vm: String,
    bus: Option<DiskBus>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResizeDisk {
    disk: String,
    size_bytes: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MediaRef {
    media: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExecRef {
    exec_id: String,
}

/// Sends transfer progress to the caller; `false` once it is gone.
fn notify_transfer(notifier: &Notifier, p: TransferProgress) -> bool {
    notifier
        .notify(
            "guest.transfer_progress",
            json!({ "bytes": p.bytes, "files": p.files, "seconds": p.seconds }),
        )
        .is_ok()
}

/// Sends one `guest.exec` event to the caller; `false` once it is gone.
fn notify_exec(notifier: &Notifier, event: &ExecEvent) -> bool {
    let (method, params) = match event {
        ExecEvent::Started { exec_id } => ("guest.exec_started", json!({ "exec_id": exec_id })),
        ExecEvent::Output {
            exec_id,
            stream,
            data,
        } => (
            "guest.output",
            json!({
                "exec_id": exec_id,
                "stream": stream,
                "base64": avm_guest::encoding::base64_encode(data),
            }),
        ),
        ExecEvent::Progress {
            exec_id,
            seconds,
            stdout_bytes,
            stderr_bytes,
        } => (
            "guest.exec_progress",
            json!({
                "exec_id": exec_id,
                "seconds": seconds,
                "stdout_bytes": stdout_bytes,
                "stderr_bytes": stderr_bytes,
            }),
        ),
    };
    notifier.notify(method, params).is_ok()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WaitReady {
    vm: String,
    timeout_secs: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteTemplate {
    template: String,
    /// End a build that still runs, instead of refusing (protocol 1.38).
    #[serde(default)]
    stop_build: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TemplateRef {
    template: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DetachMedia {
    vm: String,
    media: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuntimeRef {
    runtime: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InstallRuntime {
    id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VerifyRuntime {
    runtime: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoParams {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListVms {
    /// Include the disposable VMs of test runs.
    #[serde(default)]
    all: bool,
}

/// Parses `params`; a missing params member counts as `{}`.
fn params<T: DeserializeOwned>(params: Value) -> Result<T, RpcError> {
    let params = if params.is_null() { json!({}) } else { params };
    serde_json::from_value(params)
        .map_err(|e| RpcError::new(codes::INVALID_PARAMS, format!("invalid params: {e}")))
}

/// Maps a controller error onto a JSON-RPC error. Validation findings go
/// into `data.issues` so that clients can show them per field.
pub(crate) fn rpc_error(e: ControllerError) -> RpcError {
    let code = match &e {
        ControllerError::NotFound(_) => codes::NOT_FOUND,
        ControllerError::Conflict(_) => codes::CONFLICT,
        ControllerError::InvalidState(_) => codes::INVALID_STATE,
        ControllerError::Invalid { .. } => codes::INVALID_PARAMS,
        ControllerError::Failed(_) => codes::OPERATION_FAILED,
        ControllerError::Internal(_) => codes::INTERNAL_ERROR,
        ControllerError::NotAllowed(_) => codes::NOT_ALLOWED,
    };
    let mut err = RpcError::new(code, e.to_string());
    if let ControllerError::Invalid { message, issues } = e
        && !issues.is_empty()
    {
        err.message = message;
        err.data = Some(json!({ "issues": issues }));
    }
    err
}

/// Asks whether the client is still there, by telling it that the work goes
/// on, and whether it may still be: the user can disable MCP meanwhile.
fn still_there<'a>(
    ctl: &'a Controller,
    client: &'a Caller,
    notifier: &'a Notifier,
    method: &'a str,
) -> impl FnMut() -> bool + 'a {
    let mut sent: Option<Instant> = None;
    move || {
        if sent.is_some_and(|t| t.elapsed() < PROGRESS_EVERY) {
            return true;
        }
        sent = Some(Instant::now());
        ctl.admit(client).is_ok() && notifier.notify(method, json!({})).is_ok()
    }
}

/// Sends the percentage of a copy as `{percent}` in the notification
/// `method`; `false` once the client has gone.
fn percent_notes<'a>(notifier: &'a Notifier, method: &'a str) -> impl FnMut(f64) -> bool + 'a {
    let mut sent: Option<Instant> = None;
    move |percent| {
        // The last one asks whether the client is still there.
        let last = percent >= 100.0;
        if !last && sent.is_some_and(|t| t.elapsed() < PROGRESS_EVERY) {
            return true;
        }
        sent = Some(Instant::now());
        notifier
            .notify(method, json!({ "percent": percent }))
            .is_ok()
    }
}

fn reply<T: serde::Serialize>(result: Result<T, ControllerError>) -> Result<Value, RpcError> {
    let value = result.map_err(rpc_error)?;
    let value = serde_json::to_value(value)
        .map_err(|e| RpcError::new(codes::INTERNAL_ERROR, format!("cannot encode result: {e}")))?;
    // A bare `null` result reads as a missing one on the client side; every
    // method returns an object (protocol module doc).
    if value.is_null() {
        return Err(RpcError::new(
            codes::INTERNAL_ERROR,
            "the method returned no result object",
        ));
    }
    Ok(value)
}

impl Handler for AvmdHandler {
    fn admit(&self, session: &Session) -> Result<(), RpcError> {
        if session.client != ClientKind::Mcp {
            return Ok(());
        }
        let agent = session.agent.as_ref().map(|a| a.to_string());
        let (caller, ignored) = self
            .controller
            .mcp_caller(session.project_dir.as_deref(), agent);
        self.controller.admit(&caller).map_err(rpc_error)?;
        let name = caller.agent.as_deref().unwrap_or("unnamed agent");
        crate::log(&match (&caller.project_dir, ignored) {
            (Some(dir), _) => format!(
                "connection {}: MCP client ({name}), project {}",
                session.connection_id,
                dir.display()
            ),
            (None, why) => format!(
                "connection {}: MCP client ({name}) without a project directory{}",
                session.connection_id,
                why.map(|w| format!(" ({w})")).unwrap_or_default()
            ),
        });
        Ok(())
    }

    fn handle(
        &self,
        session: &Session,
        notifier: &Notifier,
        method: &str,
        p: Value,
    ) -> Result<Value, RpcError> {
        let ctl = &self.controller;
        let caller = self.caller(session);
        let client = &caller;
        // `avm mcp disable` takes effect at an agent's next request, not
        // only at its next connection.
        if client.is_agent() {
            ctl.admit(client).map_err(rpc_error)?;
        }
        match method {
            "ping" => {
                params::<NoParams>(p)?;
                Ok(json!({ "pong": true }))
            }
            "version" => {
                params::<NoParams>(p)?;
                Ok(json!({
                    "server": "avmd",
                    "server_version": env!("CARGO_PKG_VERSION"),
                    "protocol": protocol_version(),
                    "pid": self.pid,
                    "started_unix": self.started.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
                    "data_dir": ctl.layout().root(),
                    // What keeps avmd from ending (`serve` in lib.rs).
                    "active": ctl.active_vms()
                        + ctl.active_builds()
                        + ctl.active_runs()
                        + ctl.active_operations(),
                }))
            }
            "vm.list" => reply(ctl.list_vms(params::<ListVms>(p)?.all)),
            "vm.show" => reply(ctl.show_vm(&params::<VmRef>(p)?.vm)),
            "vm.logs" => reply(ctl.vm_logs(&params::<VmLogsRequest>(p)?)),
            "vm.screen" => {
                let mut going = still_there(ctl, client, notifier, "vm.screen_progress");
                let seen = ctl.vm_screen(client, &params::<ScreenRequest>(p)?, &mut going);
                // An agent that was cut off meanwhile hears that, and gets
                // no picture.
                ctl.admit(client).map_err(rpc_error)?;
                reply(seen)
            }
            "vm.input" => {
                let mut going = still_there(ctl, client, notifier, "vm.input_progress");
                let done = ctl.vm_input(client, &params::<VmInput>(p)?, &mut going);
                ctl.admit(client).map_err(rpc_error)?;
                reply(done)
            }
            "picture.cut" => reply(ctl.cut_picture(client, &params::<PictureCut>(p)?)),
            "vm.create" => reply(ctl.create_vm(client, &params::<CreateVm>(p)?)),
            "vm.edit" => {
                let p: EditVm = params(p)?;
                reply(ctl.edit_vm(client, &p.vm, &p.changes))
            }
            "vm.delete" => {
                let p: DeleteVm = params(p)?;
                reply(ctl.delete_vm(client, &p.vm, p.keep_disks))
            }
            "snapshot.list" => reply(ctl.list_snapshots(&params::<VmRef>(p)?.vm)),
            "snapshot.create" => reply(ctl.create_snapshot(client, &params::<CreateSnapshot>(p)?)),
            "snapshot.restore" => {
                reply(ctl.restore_snapshot(client, &params::<RestoreSnapshot>(p)?))
            }
            "snapshot.delete" => reply(ctl.delete_snapshot(client, &params::<SnapshotRef>(p)?)),
            "vm.clone" => {
                let mut progress = percent_notes(notifier, "vm.clone_progress");
                reply(ctl.clone_vm(client, &params::<CloneVm>(p)?, &mut progress))
            }
            "vm.export" => {
                let mut progress = percent_notes(notifier, "vm.export_progress");
                reply(ctl.export_vm(client, &params::<ExportVm>(p)?, &mut progress))
            }
            "disk.list" => {
                params::<NoParams>(p)?;
                reply(ctl.list_disks())
            }
            "disk.show" => reply(ctl.show_disk(&params::<DiskRef>(p)?.disk)),
            "disk.create" => reply(ctl.create_disk(client, &params::<CreateDisk>(p)?)),
            "disk.attach" => {
                let p: AttachDisk = params(p)?;
                reply(ctl.attach_disk(client, &p.disk, &p.vm, p.bus))
            }
            "disk.detach" => reply(ctl.detach_disk(client, &params::<DiskRef>(p)?.disk)),
            "disk.resize" => {
                let p: ResizeDisk = params(p)?;
                reply(ctl.resize_disk(client, &p.disk, p.size_bytes))
            }
            "disk.delete" => reply(ctl.delete_disk(client, &params::<DiskRef>(p)?.disk)),
            "audit.list" => reply(ctl.audit_page(&params::<AuditQuery>(p)?)),
            "vm.start" => reply(ctl.start_vm(client, &params::<VmRef>(p)?.vm)),
            "vm.pause" => reply(ctl.pause_vm(client, &params::<VmRef>(p)?.vm)),
            "vm.resume" => reply(ctl.resume_vm(client, &params::<VmRef>(p)?.vm)),
            "vm.shutdown" => reply(ctl.shutdown_vm(client, &params::<ShutdownVm>(p)?)),
            "vm.force_stop" => reply(ctl.force_stop_vm(client, &params::<VmRef>(p)?.vm)),
            "vm.import" => reply(ctl.import_vm(client, &params::<ImportVm>(p)?)),
            "vm.attach_media" => reply(ctl.attach_media(client, &params::<AttachMedia>(p)?)),
            "vm.detach_media" => {
                let p: DetachMedia = params(p)?;
                reply(ctl.detach_media(client, &p.vm, &p.media))
            }
            "media.list" => {
                params::<NoParams>(p)?;
                reply(ctl.list_media())
            }
            "media.show" => reply(ctl.show_media(&params::<MediaRef>(p)?.media)),
            "media.add" => reply(ctl.add_media(client, &params::<AddMedia>(p)?)),
            "media.remove" => reply(ctl.remove_media(client, &params::<MediaRef>(p)?.media)),
            "media.verify" => reply(ctl.verify_media(&params::<MediaRef>(p)?.media)),
            "runtime.list" => {
                params::<NoParams>(p)?;
                reply(ctl.list_runtimes())
            }
            "runtime.verify" => {
                reply(ctl.verify_runtime(params::<VerifyRuntime>(p)?.runtime.as_deref()))
            }
            "runtime.select" => {
                reply(ctl.select_runtime(client, &params::<RuntimeRef>(p)?.runtime))
            }
            "runtime.install" => {
                let id = match p {
                    Value::Null => None,
                    p => params::<InstallRuntime>(p)?.id,
                };
                reply(ctl.install_runtime(client, id.as_deref(), &mut |x| {
                    notifier.notify("runtime.progress", json!(x)).is_ok()
                }))
            }
            "runtime.rollback" => {
                params::<NoParams>(p)?;
                reply(ctl.rollback_runtime(client))
            }
            "doctor" => {
                params::<NoParams>(p)?;
                reply(ctl.doctor())
            }
            "support.report" => {
                let request = params::<ReportRequest>(p)?;
                let host = ReportHost {
                    facts: vec![format!(
                        "avmd {}, protocol {}, running for {} min",
                        env!("CARGO_PKG_VERSION"),
                        protocol_version(),
                        self.started.elapsed().map_or(0, |d| d.as_secs() / 60)
                    )]
                    .into_iter()
                    .chain(avm_ipc::report::host_facts())
                    .collect(),
                    log: avm_ipc::report::log_lines(&self.run_dir),
                    crash: avm_ipc::report::crash_lines(&self.run_dir),
                    redactor: avm_ipc::report::redactor(),
                };
                reply(ctl.problem_report(client, &request, host))
            }
            "console.open" => {
                let p: ConsoleOpen = params(p)?;
                let origin = embed_origin(session.client, p.embed_origin.as_deref())?;
                self.open_console(client, &p.vm, origin)
            }
            "template.list" => {
                params::<NoParams>(p)?;
                reply(ctl.list_templates())
            }
            "template.show" => reply(ctl.show_template(&params::<TemplateRef>(p)?.template)),
            "template.create" => reply(ctl.create_template(client, &params::<CreateTemplate>(p)?)),
            "template.delete" => {
                let p = params::<DeleteTemplate>(p)?;
                reply(if p.stop_build {
                    ctl.stop_and_delete_template(client, &p.template)
                } else {
                    ctl.delete_template(client, &p.template)
                })
            }
            "guest.exec" => {
                let p: GuestExec = params(p)?;
                reply(ctl.exec_guest(client, &p, &mut |e| notify_exec(notifier, e)))
            }
            "guest.cancel" => {
                let p: ExecRef = params(p)?;
                ctl.cancel_exec(client, &p.exec_id).map_err(rpc_error)?;
                Ok(json!({ "cancelled": true }))
            }
            "guest.upload" => {
                let p: GuestUpload = params(p)?;
                reply(ctl.upload_to_guest(client, &p, &mut |x| notify_transfer(notifier, x)))
            }
            "guest.download" => {
                let p: GuestDownload = params(p)?;
                reply(ctl.download_from_guest(client, &p, &mut |x| notify_transfer(notifier, x)))
            }
            "guest.login" => {
                let mut going = still_there(ctl, client, notifier, "guest.login_progress");
                let done = ctl.guest_login(client, &params::<GuestLogin>(p)?, &mut going);
                ctl.admit(client).map_err(rpc_error)?;
                reply(done)
            }
            "guest.open" => {
                let mut going = still_there(ctl, client, notifier, "guest.open_progress");
                let done = ctl.guest_open(client, &params::<GuestOpen>(p)?, &mut going);
                ctl.admit(client).map_err(rpc_error)?;
                reply(done)
            }
            "guest.set_password" => {
                reply(ctl.set_guest_password(client, &params::<GuestSetPassword>(p)?))
            }
            "vm.wait_ready" => {
                let p: WaitReady = params(p)?;
                reply(ctl.wait_ready(&p.vm, p.timeout_secs))
            }
            "vm.create_from_template" => {
                reply(ctl.create_vm_from_template(client, &params::<CreateVmFromTemplate>(p)?))
            }
            "test.validate" => reply(ctl.validate_suite(client, &params::<ValidateSuite>(p)?)),
            "project.detect" => reply(ctl.detect_project(client, &params::<DetectProject>(p)?)),
            "test.starter" => reply(ctl.starter_suite(&params::<StarterSuite>(p)?)),
            "test.schema" => {
                params::<NoParams>(p)?;
                Ok(ctl.suite_schema())
            }
            "test.parse" => {
                let p = params::<ParseSuite>(p)?;
                reply(Ok(ctl.parse_suite_text(&p.yaml)))
            }
            "test.render" => {
                let p = params::<RenderSuite>(p)?;
                reply(Ok(ctl.render_suite(&p.suite)))
            }
            "test.run" => {
                let p = params::<TestRun>(p)?;
                let req = RunSuite {
                    file: p.file,
                    yaml: p.yaml,
                    base_dir: p.base_dir,
                    preserve: p.preserve,
                    vm: p.vm,
                    targets: p.targets,
                    templates: p.templates,
                };
                if !p.wait {
                    return reply(ctl.submit_run(client, &req, None));
                }
                let (tx, rx) = channel();
                let run = ctl.submit_run(client, &req, Some(tx)).map_err(rpc_error)?;
                if !forward_run(notifier, &rx) {
                    // The caller went away (Ctrl+C in `avm test run`):
                    // nobody waits for this run any more.
                    if let Err(e) = ctl.cancel_run(client, &run.id) {
                        eprintln!("avmd: cannot cancel run {}: {e}", run.id);
                    }
                }
                reply(ctl.show_run(&run.id))
            }
            "test.watch" => {
                let (id, events) = ctl
                    .watch_run(&params::<RunRef>(p)?.run)
                    .map_err(rpc_error)?;
                if let Some(events) = events {
                    forward_run(notifier, &events);
                }
                reply(ctl.show_run(&id))
            }
            "test.runs" => reply(ctl.list_runs(params::<ListRuns>(p)?.limit)),
            "test.cancel" => reply(ctl.cancel_run(client, &params::<RunRef>(p)?.run)),
            "test.delete_run" => reply(ctl.delete_run(client, &params::<RunRef>(p)?.run)),
            "settings.list" => {
                params::<NoParams>(p)?;
                reply(ctl.list_settings())
            }
            "storage.usage" => {
                params::<NoParams>(p)?;
                reply(ctl.storage_usage())
            }
            "settings.set" => {
                let p = params::<SetSetting>(p)?;
                reply(ctl.set_setting(client, &p.key, &p.value))
            }
            "settings.reset" => reply(ctl.reset_setting(client, &params::<SettingRef>(p)?.key)),
            "mcp.status" => {
                params::<NoParams>(p)?;
                reply(ctl.mcp_status(client))
            }
            "mcp.allow" => reply(ctl.allow_mcp_dir(client, &params::<McpDir>(p)?.dir)),
            "mcp.disallow" => reply(ctl.disallow_mcp_dir(client, &params::<McpDir>(p)?.dir)),
            "mcp.enable" | "mcp.disable" => {
                params::<NoParams>(p)?;
                reply(ctl.set_mcp_enabled(client, method == "mcp.enable"))
            }
            "test.show" => reply(ctl.show_run(&params::<RunRef>(p)?.run)),
            "test.picture" => {
                let p: RunPictureRef = params(p)?;
                reply(ctl.run_picture(&p.run, &p.picture))
            }
            "test.history" => {
                let p = params::<RunHistory>(p)?;
                reply(ctl.run_history(&p.run, p.limit))
            }
            "test.report" => {
                let p = params::<RunReport>(p)?;
                reply(match p.format {
                    ReportFormat::Markdown => ctl.run_markdown(&p.run, p.limit_bytes),
                    ReportFormat::Html => ctl.run_html(&p.run, p.limit_bytes),
                })
            }
            "events.subscribe" => {
                params::<NoParams>(p)?;
                self.subscribe(session, notifier)
            }
            other => Err(RpcError::method_not_found(other)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use avm_domain::ConfigIssue;

    #[test]
    fn only_the_desktop_app_may_ask_for_its_own_origin() {
        assert_eq!(embed_origin(ClientKind::Cli, None).unwrap(), None);
        for origin in APP_ORIGINS {
            assert_eq!(
                embed_origin(ClientKind::Desktop, Some(origin)).unwrap(),
                Some(origin)
            );
            for other in [ClientKind::Cli, ClientKind::Mcp] {
                let e = embed_origin(other, Some(origin)).unwrap_err();
                assert_eq!(e.code, codes::INVALID_PARAMS, "{other:?}");
            }
        }
        for foreign in [
            "http://localhost:5173",
            "http://127.0.0.1:8080",
            "https://tauri.localhost",
            "null",
            "",
        ] {
            let e = embed_origin(ClientKind::Desktop, Some(foreign)).unwrap_err();
            assert_eq!(e.code, codes::INVALID_PARAMS, "{foreign}");
        }
    }

    #[test]
    fn a_null_result_is_an_internal_error() {
        // A client reads `"result": null` as a missing result.
        assert_eq!(reply(Ok(())).unwrap_err().code, codes::INTERNAL_ERROR);
        assert_eq!(reply(Ok(json!({"a": 1}))).unwrap(), json!({"a": 1}));
    }

    #[test]
    fn errors_map_to_codes_and_carry_issues() {
        let e = rpc_error(ControllerError::NotFound("no VM named \"x\"".into()));
        assert_eq!(e.code, codes::NOT_FOUND);
        let e = rpc_error(ControllerError::Invalid {
            message: "the configuration of VM \"x\" is invalid".into(),
            issues: vec![ConfigIssue {
                field: "vcpus",
                message: "must be between 1 and 255".into(),
            }],
        });
        assert_eq!(e.code, codes::INVALID_PARAMS);
        assert_eq!(e.data.unwrap()["issues"][0]["field"], "vcpus");
        assert_eq!(
            rpc_error(ControllerError::Failed("qemu-img".into())).code,
            codes::OPERATION_FAILED
        );
    }

    #[test]
    fn params_are_strict() {
        assert!(params::<NoParams>(Value::Null).is_ok());
        assert!(params::<NoParams>(json!({"x": 1})).is_err());
        let p: DeleteVm = params(json!({"vm": "t"})).unwrap();
        assert!(!p.keep_disks);
        let err = params::<VmRef>(json!({})).err().unwrap();
        assert_eq!(err.code, codes::INVALID_PARAMS);
    }
}
