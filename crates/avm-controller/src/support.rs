// SPDX-License-Identifier: Apache-2.0

//! `support.report` (ADR-0036): what a bug report needs, as one text the
//! user reads before giving it to anyone.
//!
//! The facts are written here, field by field, so nothing gets in that was
//! not chosen. Log lines and errors go through the [`Redactor`]. A part
//! that cannot be read says why; the rest is still there. Nothing changes,
//! so nothing is audited.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use avm_domain::report::{
    MAX_REPORT_CHARS, Redactor, Report, about_size, utc, without_guest_output, without_suite,
};
use avm_domain::{format_size, host_resources};
use serde::{Deserialize, Serialize};

use crate::doctor::DoctorReport;
use crate::model::{TemplateView, VmLogsRequest};
use crate::{Caller, Controller, ControllerError, Result};

/// Left for what the client puts in front: its versions.
const CLIENT_CHARS: usize = 1_000;
/// How long the checks of `doctor` may take.
const CHECKS_WITHIN: Duration = Duration::from_secs(60);
const FAILED_ACTIONS: u32 = 30;
/// Runs whose states are counted and whose suites' names are replaced.
const RUNS: u32 = 1000;
const LOG_LINES: u32 = 300;

/// `support.report`: about the computer and A-VM, and one VM or template.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReportRequest {
    /// VM name or id.
    #[serde(default)]
    pub vm: Option<String>,
    /// Template name or id.
    #[serde(default)]
    pub template: Option<String>,
    /// Also what a guest printed on its serial port.
    #[serde(default)]
    pub guest_output: bool,
}

/// What `avmd` knows and the controller does not.
#[derive(Debug, Default)]
pub struct ReportHost {
    /// Versions and the operating system.
    pub facts: Vec<String>,
    /// The end of `avmd`'s own log.
    pub log: Vec<String>,
    /// The window's last crash.
    pub crash: Vec<String>,
    /// Knows the account, the computer and the home directory.
    pub redactor: Redactor,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReportText {
    pub text: String,
}

/// A value's wire name (`uefi_secure_boot`), or its JSON.
fn wire(value: &impl Serialize) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(s)) => s,
        Ok(v) => v.to_string(),
        Err(e) => format!("({e})"),
    }
}

/// `3 (2 running, 1 stopped)`.
fn counts(states: impl Iterator<Item = String>) -> String {
    let mut by_state: BTreeMap<String, usize> = BTreeMap::new();
    for state in states {
        *by_state.entry(state).or_default() += 1;
    }
    let total: usize = by_state.values().sum();
    if total == 0 {
        return "0".into();
    }
    let parts: Vec<String> = by_state.iter().map(|(s, n)| format!("{n} {s}")).collect();
    format!("{total} ({})", parts.join(", "))
}

/// What `work` returns if it ends in time; it goes on in the background
/// otherwise.
fn within<T: Send + 'static>(
    limit: Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> std::result::Result<T, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("report-checks".into())
        .spawn(move || {
            let _ = tx.send(work());
        })
        .map_err(|e| format!("cannot start a thread: {e}"))?;
    rx.recv_timeout(limit)
        .map_err(|_| format!("no result within {} s", limit.as_secs()))
}

/// Writes one report.
struct Writer<'a> {
    redactor: Redactor,
    guest_output: bool,
    /// Placeholders by audit target (`vm:<id>`).
    targets: BTreeMap<String, String>,
    ctl: &'a Arc<Controller>,
}

impl Writer<'_> {
    /// An error or a message of A-VM.
    fn message(&self, text: &str) -> String {
        let text = without_suite(text);
        if self.guest_output {
            self.redactor.message(&text)
        } else {
            self.redactor.message(&without_guest_output(&text))
        }
    }

    /// The detail of a failed action. `0.1.0-alpha.1` wrote what a transfer
    /// over the serial console reported as it was: a path in the guest.
    fn detail(&self, action: &str, detail: &str) -> String {
        if !self.guest_output && action.starts_with("guest.") && detail.starts_with('/') {
            return "(what the guest printed is left out)".into();
        }
        self.message(detail)
    }

    /// `About vm-1`.
    fn about(&self, target: &str) -> String {
        match self.targets.get(target) {
            Some(name) => format!("About {name}"),
            None => format!("About the {}", target.split(':').next().unwrap_or_default()),
        }
    }

    /// Lines, or why there are none.
    fn part(&self, lines: Result<Vec<String>>) -> Vec<String> {
        lines.unwrap_or_else(|e| vec![format!("cannot be read: {}", self.message(&e.to_string()))])
    }

    fn checks(&self, result: std::result::Result<Result<DoctorReport>, String>) -> Vec<String> {
        let report = match result {
            Ok(Ok(report)) => report,
            Ok(Err(e)) => return self.part(Err(e)),
            Err(why) => return vec![format!("the checks did not finish: {why}")],
        };
        let mut lines = Vec::new();
        for c in &report.checks {
            lines.push(format!(
                "{}: {}: {}",
                c.name,
                wire(&c.status),
                self.redactor.known(&c.summary)
            ));
            if let Some(hint) = &c.hint {
                lines.push(format!("  hint: {}", self.redactor.known(hint)));
            }
        }
        lines
    }

    fn installation(&self) -> Result<Vec<String>> {
        let ctl = self.ctl;
        let root = ctl.layout.root();
        let mut lines = vec![format!(
            "data directory: {}, {} free",
            self.redactor.known(&root.to_string_lossy()),
            host_resources::free_disk_bytes(root).map_or_else(|e| format!("({e})"), about_size)
        )];
        let settings: Vec<String> = ctl
            .list_settings()?
            .iter()
            .filter(|s| s.set)
            .map(|s| format!("{} = {}", s.key, s.value))
            .collect();
        lines.push(format!(
            "changed settings: {}",
            if settings.is_empty() {
                "none".into()
            } else {
                settings.join(", ")
            }
        ));
        lines.push(format!(
            "agents (MCP): {}",
            if ctl.mcp_enabled()? { "on" } else { "off" }
        ));
        let store = ctl.store();
        let vms = store.list_vms();
        let templates = store.list_templates();
        let runs = store.list_runs(RUNS);
        let mut count = |what: &str, states: avm_storage::Result<Vec<String>>| {
            lines.push(match states {
                Ok(states) => format!("{what}: {}", counts(states.into_iter())),
                Err(e) => format!("{what}: cannot be read: {}", self.message(&e.to_string())),
            });
        };
        count(
            "VMs",
            vms.map(|l| l.iter().map(|v| v.state.to_string()).collect()),
        );
        count(
            "templates",
            templates.map(|l| l.iter().map(|t| t.state.as_str().to_owned()).collect()),
        );
        count(
            "test runs",
            runs.map(|l| l.iter().map(|r| r.state.to_string()).collect()),
        );
        Ok(lines)
    }

    fn vm(&self, id: &str) -> Result<Vec<String>> {
        let vm = self.ctl.show_vm(id)?;
        let c = &vm.config;
        let mut lines = vec![
            format!("state: {}, created {} UTC", vm.state, utc(vm.created_ms)),
            format!(
                "guest: {}, firmware {}, {} vCPUs, {} MiB",
                wire(&c.guest_os),
                wire(&c.firmware),
                c.vcpus,
                c.memory_mib
            ),
            format!(
                "boot: {}, network {}, display {}",
                wire(&c.boot),
                wire(&c.network),
                wire(&c.display)
            ),
            format!(
                "disk: {}, CD-ROMs: {}, snapshots: {}",
                match (&c.system_disk, vm.disks.first()) {
                    (Some(d), Some(view)) =>
                        format!("{} on {}", format_size(view.size_bytes), wire(&d.bus)),
                    _ => "none".into(),
                },
                c.cdroms.len(),
                vm.snapshots.len()
            ),
        ];
        let readiness = if let Some(g) = &vm.guest {
            lines.push(format!(
                "from a template with {} guest access",
                wire(&g.profile)
            ));
            g.readiness.as_ref()
        } else if let Some(l) = &c.live_iso {
            lines.push(format!(
                "from an ISO template: Enter at the boot menu {}, ready text {}, serial login {}",
                if l.boot_menu_enter { "yes" } else { "no" },
                if l.ready_text.is_some() { "yes" } else { "no" },
                match &l.kernel_edit {
                    Some(edit) => wire(edit),
                    None => "no".into(),
                }
            ));
            vm.live_iso.as_ref().and_then(|l| l.readiness.as_ref())
        } else {
            None
        };
        if let Some(r) = readiness {
            lines.push(format!(
                "last readiness check: {} after {} ms{}",
                if r.ready { "ready" } else { "not ready" },
                r.took_ms,
                r.error
                    .as_ref()
                    .map_or(String::new(), |e| format!(": {}", self.message(e)))
            ));
        }
        if vm.restoring.is_some() {
            lines.push("going back to a snapshot was interrupted".into());
        }
        for issue in vm.not_ready.iter().chain(&vm.warnings) {
            lines.push(format!("note: {}", self.message(&issue.message)));
        }
        lines.push(match &vm.last_error {
            Some(e) => format!(
                "last error, {} UTC: {}",
                utc(e.at_ms),
                self.message(&e.message)
            ),
            None => "last error: none".into(),
        });
        Ok(lines)
    }

    fn template(&self, t: &TemplateView) -> Vec<String> {
        let mut lines = vec![
            format!("state: {}, created {} UTC", t.state, utc(t.created_ms)),
            format!(
                "guest: {}, firmware {}, kind {}, VMs from it: {}, templates from it: {}",
                wire(&t.guest_os),
                wire(&t.firmware),
                t.kind,
                t.vms.len(),
                t.children.len()
            ),
        ];
        if t.parent_id.is_some() {
            let how = match t.setup_sha256 {
                Some(_) => "made from another template with a setup script",
                None => "made from a VM of another template",
            };
            lines.push(how.into());
        }
        if let Some(size) = t.size_bytes {
            lines.push(format!("size: {}", about_size(size)));
        }
        if let Some(agent) = &t.guest_agent {
            lines.push(format!("guest agent: {}", wire(agent)));
        }
        if let Some(progress) = &t.progress {
            // A Windows build's ends with a line its setup printed.
            let shown = match progress.split_once(": ") {
                Some((what, _)) if !self.guest_output => what,
                _ => progress,
            };
            lines.push(format!("progress: {}", self.message(shown)));
        }
        lines.push(match &t.error {
            Some(e) => format!("error: {}", self.message(e)),
            None => "error: none".into(),
        });
        lines
    }

    /// The last failed actions, the newest at the end.
    fn failed_actions(&self) -> Result<Vec<String>> {
        let events = self.ctl.store().failed_audit(FAILED_ACTIONS)?;
        Ok(events
            .iter()
            .rev()
            .map(|r| {
                let e = &r.event;
                let target = match &e.target {
                    None => String::new(),
                    Some(t) => match self.targets.get(t) {
                        Some(placeholder) => format!(" {placeholder}"),
                        // Deleted: only what kind of thing it was.
                        None => format!(" a {}", t.split(':').next().unwrap_or_default()),
                    },
                };
                format!(
                    "{} UTC {}{target} ({}): {}",
                    utc(r.at_ms),
                    e.action,
                    e.client.as_str(),
                    self.detail(&e.action, e.detail.as_deref().unwrap_or("no detail"))
                )
            })
            .collect())
    }

    /// The logs of a VM. The serial port has what the guest printed; the
    /// second one has commands A-VM ran there, and is never in a report.
    fn vm_logs(&self, report: &mut Report, id: &str) {
        let logs = self.ctl.vm_logs(&VmLogsRequest {
            vm: id.to_owned(),
            log: None,
            lines: LOG_LINES,
        });
        let logs = match logs {
            Ok(logs) => logs.logs,
            Err(e) => return report.facts("Logs of the VM", self.part(Err(e))),
        };
        for log in logs {
            match log.name.as_str() {
                "qemu" | "events" | "swtpm" => {}
                "serial" if self.guest_output => {}
                _ => continue,
            }
            let lines = match (log.exists, log.lines.is_empty()) {
                (false, _) => vec!["(does not exist)".into()],
                (true, true) => vec!["(empty)".into()],
                (true, false) => log.lines.iter().map(|l| self.redactor.known(l)).collect(),
            };
            report.log(&format!("Log of the VM: {}", log.name), lines);
        }
    }
}

impl Controller {
    /// `support.report`: a problem report about this computer and A-VM, and
    /// a VM or template the user chose.
    pub fn problem_report(
        self: &Arc<Self>,
        client: &Caller,
        req: &ReportRequest,
        host: ReportHost,
    ) -> Result<ReportText> {
        if client.is_agent() {
            return Err(ControllerError::NotAllowed(
                "support.report is user-only; agents have the checks and the logs themselves"
                    .into(),
            ));
        }
        if req.vm.is_some() && req.template.is_some() {
            return Err(ControllerError::invalid(
                "a report is about one VM or one template, not both",
            ));
        }
        let mut redactor = host.redactor;
        let mut targets = BTreeMap::new();
        let (vm, template) = {
            let store = self.store();
            let vm = match &req.vm {
                Some(vm) => Some(Self::find_vm(&store, vm)?.id),
                None => None,
            };
            let template = match &req.template {
                Some(t) => Some(Self::find_template(&store, t)?.id),
                None => None,
            };
            // A list that cannot be read is named by the sections that show
            // it; messages quote names, which are replaced all the same.
            for v in store.list_vms().unwrap_or_default() {
                let name = redactor.name("vm", &v.config.name);
                targets.insert(format!("vm:{}", v.id), name);
            }
            for t in store.list_templates().unwrap_or_default() {
                let name = redactor.name("template", &t.name);
                targets.insert(format!("template:{}", t.id), name);
            }
            // These must be known: without them there is no full report.
            for password in store.template_passwords()? {
                redactor.secret(&password);
            }
            for m in store.list_media().unwrap_or_default() {
                let name = redactor.name("iso", &m.name);
                targets.insert(format!("media:{}", m.id), name);
            }
            for r in store.list_runs(RUNS).unwrap_or_default() {
                redactor.name("suite", &r.suite_name);
                targets.insert(format!("run:{}", r.id), "a run".into());
            }
            (vm, template)
        };
        let w = Writer {
            redactor,
            guest_output: req.guest_output,
            targets,
            ctl: self,
        };
        let ctl = Arc::clone(self);
        let checks = within(CHECKS_WITHIN, move || ctl.doctor());

        let mut report = Report::new();
        report.facts("System", host.facts);
        report.facts("Checks", w.checks(checks));
        report.facts("Installation", w.part(w.installation()));
        if let Some(id) = &vm {
            report.facts(&w.about(&format!("vm:{id}")), w.part(w.vm(id)));
        }
        if let Some(id) = &template {
            let lines = w.part(self.show_template(id).map(|t| w.template(&t)));
            report.facts(&w.about(&format!("template:{id}")), lines);
        }
        let mut failed = w.part(w.failed_actions());
        if failed.is_empty() {
            failed.push("none".into());
        }
        report.log("Last failed actions and crashes", failed);
        if !host.crash.is_empty() {
            let lines = host.crash.iter().map(|l| w.message(l)).collect();
            report.log("Last crash of the window", lines);
        }
        if let Some(id) = &vm {
            w.vm_logs(&mut report, id);
        }
        let log = host.log.iter().map(|l| w.message(l)).collect();
        report.log("A-VM's own log", log);
        Ok(ReportText {
            text: report.render(MAX_REPORT_CHARS - CLIENT_CHARS),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_work_is_given_up() {
        assert_eq!(within(Duration::from_secs(20), || 7), Ok(7));
        let slow = within(Duration::ZERO, || {
            std::thread::sleep(Duration::from_millis(200));
        });
        assert_eq!(slow, Err("no result within 0 s".into()));
    }

    #[test]
    fn counts_name_every_state() {
        let states = ["stopped", "running", "stopped"].map(String::from);
        assert_eq!(counts(states.into_iter()), "3 (1 running, 2 stopped)");
        assert_eq!(counts(std::iter::empty()), "0");
    }
}
