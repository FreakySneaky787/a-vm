// SPDX-License-Identifier: Apache-2.0

//! `doctor` (Phase 1 slice 7, `PHASE1_PLAN.md` §3 item 13): what A-VM needs
//! from this host, checked in one place for every client.
//!
//! A check is `error` when VMs cannot run at all, `warn` when some VMs or
//! features cannot work, and `skipped` when an earlier failure makes it
//! meaningless. The report is `ok` if no check is an error. `doctor` may
//! verify the runtime and, on Windows, start the short WHPX probe VM once.

use avm_domain::{HostInfo, HostOs, HostSupport};
use avm_qemu::same_dir;
use serde::Serialize;

use crate::runtimes::RuntimeFacts;
use crate::{Controller, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Ok,
    Warn,
    Error,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DoctorCheck {
    pub name: &'static str,
    pub status: CheckStatus,
    pub summary: String,
    /// What to do about a problem.
    pub hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DoctorReport {
    /// No check is an error.
    pub ok: bool,
    pub checks: Vec<DoctorCheck>,
}

fn check(name: &'static str, status: CheckStatus, summary: impl Into<String>) -> DoctorCheck {
    DoctorCheck {
        name,
        status,
        summary: summary.into(),
        hint: None,
    }
}

fn hint(mut c: DoctorCheck, hint: impl Into<String>) -> DoctorCheck {
    c.hint = Some(hint.into());
    c
}

fn runtime_summary(f: &RuntimeFacts) -> String {
    let mut s = format!(
        "QEMU {} in {} (chosen by: {}",
        f.version,
        f.dir.display(),
        f.source
    );
    match (&f.manifest_id, f.verify_seconds) {
        (Some(m), Some(secs)) => {
            s.push_str(&format!(
                "; managed, manifest {m}, verified in {secs:.2} s)"
            ));
        }
        (Some(m), None) => s.push_str(&format!("; managed, manifest {m})")),
        _ => s.push_str("; unmanaged: not covered by the runtime manifest)"),
    }
    for note in &f.notes {
        s.push_str(&format!("; {note}"));
    }
    s
}

impl Controller {
    /// `doctor`: checks the host, the runtime, acceleration, firmware, TPM
    /// and the data directory.
    pub fn doctor(&self) -> Result<DoctorReport> {
        use CheckStatus::{Error, Ok as Fine, Skipped, Warn};
        let mut checks = Vec::new();

        let os = match HostInfo::detect() {
            Ok(host) => {
                let cpus = std::thread::available_parallelism().map_or(0, |n| n.get());
                checks.push(check(
                    "host",
                    Fine,
                    format!(
                        "{} {}, {cpus} logical CPUs",
                        host.os.as_str(),
                        host.arch.as_str()
                    ),
                ));
                Some(host.os)
            }
            Err(e) => {
                checks.push(check("host", Error, e.to_string()));
                None
            }
        };

        let runtime = self.runtimes.current();
        match &runtime {
            Ok(f) if !f.managed && os == Some(HostOs::Windows) => checks.push(hint(
                check("runtime", Warn, runtime_summary(f)),
                "install the pinned managed runtime (`avm runtime install`, or Settings in the \
                 desktop application) and select it with `avm runtime select`",
            )),
            Ok(f) => checks.push(check("runtime", Fine, runtime_summary(f))),
            Err(e) if os == Some(HostOs::Windows) => checks.push(hint(
                check("runtime", Error, e.clone()),
                "install QEMU with `avm runtime install` (or Settings in the desktop \
                 application), or see `avm runtime list`",
            )),
            Err(e) => checks.push(hint(
                check("runtime", Error, e.clone()),
                "see `avm runtime list`; choose one with `avm runtime select`",
            )),
        }
        if let Some(over) = self.runtimes.override_dir() {
            let selected = self.store().selected_runtime()?;
            match selected {
                Some(sel) if !same_dir(&sel.dir, &over) => checks.push(hint(
                    check(
                        "runtime-override",
                        Warn,
                        format!(
                            "AVM_QEMU_DIR ({}) overrides the selected runtime {}",
                            over.display(),
                            sel.dir.display()
                        ),
                    ),
                    "unset AVM_QEMU_DIR for avmd to use the selection",
                )),
                _ => checks.push(check(
                    "runtime-override",
                    Fine,
                    format!("AVM_QEMU_DIR sets the runtime: {}", over.display()),
                )),
            }
        }

        let host: Option<HostSupport> = if runtime.is_ok() {
            match self.backend.host() {
                Ok(h) => {
                    let name = h.accelerator.as_str();
                    if h.accelerator.is_hardware() {
                        checks.push(check("accelerator", Fine, name));
                    } else {
                        checks.push(hint(
                            check(
                                "accelerator",
                                Warn,
                                format!("{name}: no hardware acceleration, VMs run much slower"),
                            ),
                            match h.os {
                                HostOs::Windows => {
                                    "enable the Windows feature \"Windows Hypervisor Platform\" \
                                     and virtualization in the firmware"
                                }
                                HostOs::Linux => {
                                    "check that /dev/kvm exists and that your user may open it \
                                     (group kvm)"
                                }
                            },
                        ));
                    }
                    Some(h)
                }
                Err(e) => {
                    checks.push(check("accelerator", Error, e));
                    None
                }
            }
        } else {
            checks.push(check("accelerator", Skipped, "needs a usable runtime"));
            None
        };

        match &host {
            Some(_) => match self.runtimes.firmware(false) {
                Ok(fw) => checks.push(check("uefi", Fine, fw)),
                Err(e) => checks.push(check(
                    "uefi",
                    Warn,
                    format!("VMs with UEFI firmware cannot start: {e}"),
                )),
            },
            None => checks.push(check("uefi", Skipped, "needs a usable runtime")),
        }

        match &host {
            Some(h) if !h.smm => checks.push(check(
                "secure-boot",
                Warn,
                format!(
                    "Secure Boot is not available with {}: Windows 11 guests run without it, \
                     a configuration Microsoft does not support",
                    h.accelerator.as_str()
                ),
            )),
            Some(_) => match self.runtimes.firmware(true) {
                Ok(fw) => checks.push(check("secure-boot", Fine, fw)),
                Err(e) => checks.push(check(
                    "secure-boot",
                    Warn,
                    format!("VMs with Secure Boot cannot start: {e}"),
                )),
            },
            None => checks.push(check("secure-boot", Skipped, "needs a usable runtime")),
        }

        match &host {
            Some(h) if h.tpm => checks.push(check("tpm", Fine, "swtpm found (TPM 2.0)")),
            Some(h) if h.os == HostOs::Windows => checks.push(check(
                "tpm",
                Warn,
                "QEMU for Windows cannot emulate a TPM: VMs with a TPM cannot start",
            )),
            Some(_) => checks.push(hint(
                check(
                    "tpm",
                    Warn,
                    "swtpm not found on PATH; VMs with a TPM cannot start",
                ),
                "install swtpm (Fedora: dnf install swtpm swtpm-tools)",
            )),
            None => checks.push(check("tpm", Skipped, "needs a usable runtime")),
        }

        checks.push(match self.channel.host_tools() {
            Ok(summary) => check("openssh", Fine, summary),
            Err(e) => hint(
                check(
                    "openssh",
                    Warn,
                    format!("VMs from templates cannot be reached or created: {e}"),
                ),
                if cfg!(windows) {
                    "enable the Windows feature \"OpenSSH Client\" (Settings, Optional features)"
                } else {
                    "install the OpenSSH client (Fedora: dnf install openssh-clients)"
                },
            ),
        });
        checks.push(self.guest_openssh_check());
        checks.push(self.guest_agent_check());
        checks.push(self.data_check());

        Ok(DoctorReport {
            ok: checks.iter().all(|c| c.status != Error),
            checks,
        })
    }

    /// How Windows template builds get the guest's SSH server.
    fn guest_openssh_check(&self) -> DoctorCheck {
        use CheckStatus::{Ok as Fine, Warn};
        const FETCH: &str = "run scripts/fetch-openssh-windows.sh";
        match crate::templates::openssh_msi(self.guest_tools.as_deref()) {
            Ok(Some(path)) => check(
                "guest-openssh",
                Fine,
                format!(
                    "Windows templates install OpenSSH offline from {}",
                    path.display()
                ),
            ),
            Ok(None) => hint(
                check(
                    "guest-openssh",
                    Warn,
                    "Windows templates install OpenSSH from Windows Update (needs internet in \
                     the guest)",
                ),
                FETCH,
            ),
            Err(e) => hint(check("guest-openssh", Warn, e.to_string()), FETCH),
        }
    }

    /// How Linux template builds get the QEMU Guest Agent (ADR-0020).
    fn guest_agent_check(&self) -> DoctorCheck {
        use CheckStatus::{Ok as Fine, Warn};
        const FETCH: &str = "run scripts/fetch-qemu-guest-agent-debian.sh";
        match crate::templates::pinned_agent(self.guest_tools.as_deref()) {
            Ok(Some(path)) => check(
                "guest-agent",
                Fine,
                format!(
                    "Debian 13 templates install the QEMU Guest Agent offline from {}",
                    path.display()
                ),
            ),
            Ok(None) => hint(
                check(
                    "guest-agent",
                    Warn,
                    "Linux templates install the QEMU Guest Agent with the guest's package \
                     manager (needs network access in the guest); built offline, they have none",
                ),
                FETCH,
            ),
            Err(e) => hint(check("guest-agent", Warn, e.to_string()), FETCH),
        }
    }

    fn data_check(&self) -> DoctorCheck {
        let root = self.layout.root();
        let probe = root.join(format!(".doctor-{}", std::process::id()));
        let writable = std::fs::write(&probe, b"").and_then(|()| std::fs::remove_file(&probe));
        let schema = self.store().schema_version();
        match (writable, schema) {
            (Ok(()), Ok(v)) => check(
                "data",
                CheckStatus::Ok,
                format!("{} (schema v{v}, writable)", root.display()),
            ),
            (Err(e), _) => check(
                "data",
                CheckStatus::Error,
                format!("{} is not writable: {e}", root.display()),
            ),
            (_, Err(e)) => check(
                "data",
                CheckStatus::Error,
                format!("database in {}: {e}", root.display()),
            ),
        }
    }
}
