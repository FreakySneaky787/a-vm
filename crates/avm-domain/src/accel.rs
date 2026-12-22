// SPDX-License-Identifier: Apache-2.0

//! Accelerator selection policy.
//!
//! The policy is pure: callers supply what the host probe found and which
//! accelerators the QEMU binary was built with. A-VM never reports hardware
//! acceleration unless both are confirmed.

use std::fmt;

use crate::host::HostOs;

/// QEMU accelerators relevant to A-VM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Accelerator {
    /// Linux Kernel-based Virtual Machine.
    Kvm,
    /// Windows Hypervisor Platform.
    Whpx,
    /// QEMU's software emulation (no hardware acceleration).
    Tcg,
}

impl Accelerator {
    pub fn as_str(self) -> &'static str {
        match self {
            Accelerator::Kvm => "kvm",
            Accelerator::Whpx => "whpx",
            Accelerator::Tcg => "tcg",
        }
    }

    /// Parses a QEMU accelerator name. Unknown names return `None`.
    pub fn from_qemu_name(name: &str) -> Option<Self> {
        match name {
            "kvm" => Some(Accelerator::Kvm),
            "whpx" => Some(Accelerator::Whpx),
            "tcg" => Some(Accelerator::Tcg),
            _ => None,
        }
    }

    pub fn is_hardware(self) -> bool {
        !matches!(self, Accelerator::Tcg)
    }

    /// The hardware accelerator A-VM prefers on a host OS.
    pub fn preferred_for(os: HostOs) -> Self {
        match os {
            HostOs::Linux => Accelerator::Kvm,
            HostOs::Windows => Accelerator::Whpx,
        }
    }
}

impl fmt::Display for Accelerator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Result of probing the host for the preferred hardware accelerator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostProbe {
    /// The host prerequisite was verified (`detail` says what was checked).
    Usable { detail: String },
    /// The accelerator cannot be used; `reason` is shown to the user.
    Unavailable { reason: String },
    /// A-VM cannot probe this accelerator yet. Treated as unavailable.
    NotImplemented { reason: String },
}

/// Outcome of accelerator selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceleratorReport {
    pub preferred: Accelerator,
    pub selected: Accelerator,
    /// Human-readable facts and warnings, in order.
    pub notes: Vec<String>,
}

impl AcceleratorReport {
    pub fn hardware_accelerated(&self) -> bool {
        self.selected.is_hardware()
    }

    pub fn is_fallback(&self) -> bool {
        self.selected != self.preferred
    }
}

/// No usable accelerator at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceleratorSelectionError {
    pub notes: Vec<String>,
}

impl fmt::Display for AcceleratorSelectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "no usable accelerator: {}", self.notes.join("; "))
    }
}

impl std::error::Error for AcceleratorSelectionError {}

/// Chooses the accelerator for `os`.
///
/// Hardware acceleration is selected only if the host probe succeeded *and*
/// the QEMU binary lists the accelerator. Otherwise TCG is selected with an
/// explicit warning, if QEMU provides it.
pub fn select_accelerator(
    os: HostOs,
    probe: &HostProbe,
    qemu_supported: &[Accelerator],
) -> Result<AcceleratorReport, AcceleratorSelectionError> {
    let preferred = Accelerator::preferred_for(os);
    let qemu_has_preferred = qemu_supported.contains(&preferred);
    let mut notes = Vec::new();

    match probe {
        HostProbe::Usable { detail } => notes.push(format!("{preferred}: {detail}")),
        HostProbe::Unavailable { reason } => {
            notes.push(format!("{preferred} unavailable on host: {reason}"))
        }
        HostProbe::NotImplemented { reason } => {
            notes.push(format!("{preferred} not probed: {reason}"))
        }
    }
    if !qemu_has_preferred {
        notes.push(format!(
            "QEMU binary does not list the '{preferred}' accelerator"
        ));
    }

    if matches!(probe, HostProbe::Usable { .. }) && qemu_has_preferred {
        return Ok(AcceleratorReport {
            preferred,
            selected: preferred,
            notes,
        });
    }

    if qemu_supported.contains(&Accelerator::Tcg) {
        notes.push(
            "WARNING: falling back to TCG software emulation; guests will run much slower"
                .to_owned(),
        );
        return Ok(AcceleratorReport {
            preferred,
            selected: Accelerator::Tcg,
            notes,
        });
    }

    notes.push("QEMU binary does not list the 'tcg' accelerator either".to_owned());
    Err(AcceleratorSelectionError { notes })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usable() -> HostProbe {
        HostProbe::Usable {
            detail: "/dev/kvm is readable and writable".into(),
        }
    }

    #[test]
    fn selects_kvm_when_host_and_qemu_support_it() {
        let report = select_accelerator(
            HostOs::Linux,
            &usable(),
            &[Accelerator::Tcg, Accelerator::Kvm],
        )
        .unwrap();
        assert_eq!(report.selected, Accelerator::Kvm);
        assert!(report.hardware_accelerated());
        assert!(!report.is_fallback());
    }

    #[test]
    fn falls_back_to_tcg_when_host_probe_fails() {
        let probe = HostProbe::Unavailable {
            reason: "permission denied".into(),
        };
        let report =
            select_accelerator(HostOs::Linux, &probe, &[Accelerator::Tcg, Accelerator::Kvm])
                .unwrap();
        assert_eq!(report.selected, Accelerator::Tcg);
        assert!(report.is_fallback());
        assert!(!report.hardware_accelerated());
        assert!(report.notes.iter().any(|n| n.contains("permission denied")));
        assert!(report.notes.iter().any(|n| n.starts_with("WARNING")));
    }

    #[test]
    fn does_not_claim_kvm_when_qemu_lacks_it() {
        let report = select_accelerator(HostOs::Linux, &usable(), &[Accelerator::Tcg]).unwrap();
        assert_eq!(report.selected, Accelerator::Tcg);
        assert!(
            report
                .notes
                .iter()
                .any(|n| n.contains("does not list the 'kvm'"))
        );
    }

    #[test]
    fn not_implemented_probe_is_never_treated_as_usable() {
        let probe = HostProbe::NotImplemented {
            reason: "WHPX probe pending".into(),
        };
        let report = select_accelerator(
            HostOs::Windows,
            &probe,
            &[Accelerator::Tcg, Accelerator::Whpx],
        )
        .unwrap();
        assert_eq!(report.preferred, Accelerator::Whpx);
        assert_eq!(report.selected, Accelerator::Tcg);
    }

    #[test]
    fn errors_when_nothing_is_usable() {
        let probe = HostProbe::Unavailable {
            reason: "missing".into(),
        };
        let err = select_accelerator(HostOs::Linux, &probe, &[]).unwrap_err();
        assert!(err.to_string().contains("no usable accelerator"));
    }

    #[test]
    fn parses_qemu_names() {
        assert_eq!(Accelerator::from_qemu_name("kvm"), Some(Accelerator::Kvm));
        assert_eq!(Accelerator::from_qemu_name("whpx"), Some(Accelerator::Whpx));
        assert_eq!(Accelerator::from_qemu_name("tcg"), Some(Accelerator::Tcg));
        assert_eq!(Accelerator::from_qemu_name("xen"), None);
    }
}
