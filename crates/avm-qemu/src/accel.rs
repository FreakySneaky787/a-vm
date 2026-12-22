// SPDX-License-Identifier: Apache-2.0

//! Host accelerator probing and QEMU accelerator listing.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use avm_domain::{
    Accelerator, AcceleratorReport, AcceleratorSelectionError, HostOs, HostProbe,
    select_accelerator,
};

use crate::process::run_probe;
use crate::runtime::QemuRuntime;

const KVM_DEVICE: &str = "/dev/kvm";
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a paused WHPX probe VM must stay up to count as usable.
pub const WHPX_SETTLE: Duration = Duration::from_secs(2);

/// Probes the host prerequisite for the preferred accelerator of `os`.
///
/// On Windows this starts `runtime`'s QEMU once (see [`probe_whpx`]).
pub fn probe_host(os: HostOs, runtime: &QemuRuntime) -> HostProbe {
    match os {
        HostOs::Linux => probe_kvm_device(Path::new(KVM_DEVICE)),
        HostOs::Windows => probe_whpx(runtime, WHPX_SETTLE),
    }
}

/// Checks that QEMU can create a VM with the Windows Hypervisor Platform.
///
/// Windows offers no unprivileged query for the "Windows Hypervisor Platform"
/// feature, so the probe asks QEMU directly: it starts a paused, diskless q35
/// machine with `-accel whpx`. If QEMU fails to initialise WHPX it exits at
/// once with an error; if it is still running after `settle`, WHPX is usable.
/// The probe VM is always killed and reaped before returning.
pub fn probe_whpx(runtime: &QemuRuntime, settle: Duration) -> HostProbe {
    let program = &runtime.system_x86_64;
    let mut child = match Command::new(program)
        .args(WHPX_PROBE_ARGS)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(e) => {
            return HostProbe::Unavailable {
                reason: format!("cannot start {} for the WHPX probe: {e}", program.display()),
            };
        }
    };
    // The probe VM must not outlive a controller that dies mid-probe.
    #[cfg(windows)]
    let _job = match crate::job::contain_or_kill(&mut child) {
        Ok(job) => job,
        Err(e) => return HostProbe::Unavailable { reason: e },
    };

    let started = Instant::now();
    let exit = loop {
        match child.try_wait() {
            Ok(Some(status)) => break ProbeExit::Exited(status.code()),
            Ok(None) if started.elapsed() >= settle => break ProbeExit::StillRunning,
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => break ProbeExit::WaitFailed(e.to_string()),
        }
    };
    if !matches!(exit, ProbeExit::Exited(_)) {
        let _ = child.kill();
        let _ = child.wait();
    }
    let mut stderr = String::new();
    if let Some(mut err) = child.stderr.take() {
        let _ = err.read_to_string(&mut stderr);
    }
    classify_whpx_probe(&exit, &stderr, settle)
}

/// Arguments of the WHPX probe VM: paused, no devices, no disks, no display.
const WHPX_PROBE_ARGS: &[&str] = &[
    "-no-user-config",
    "-nodefaults",
    "-machine",
    "q35",
    "-accel",
    "whpx",
    "-m",
    "64",
    "-display",
    "none",
    "-S",
];

/// How the WHPX probe VM ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeExit {
    /// QEMU exited before the settle time, with this exit code.
    Exited(Option<i32>),
    /// QEMU was still running after the settle time.
    StillRunning,
    /// Waiting for QEMU failed.
    WaitFailed(String),
}

/// Turns the outcome of a WHPX probe run into a [`HostProbe`].
pub fn classify_whpx_probe(exit: &ProbeExit, stderr: &str, settle: Duration) -> HostProbe {
    match exit {
        ProbeExit::StillRunning => HostProbe::Usable {
            detail: format!(
                "QEMU kept a paused q35 VM running with -accel whpx for {}s",
                settle.as_secs_f32()
            ),
        },
        ProbeExit::WaitFailed(e) => HostProbe::Unavailable {
            reason: format!("waiting for the WHPX probe failed: {e}"),
        },
        ProbeExit::Exited(code) => {
            let code = code.map_or_else(|| "unknown".to_owned(), |c| c.to_string());
            HostProbe::Unavailable {
                reason: format!(
                    "QEMU exited (code {code}) when started with -accel whpx: {}. \
                     Check that virtualization is enabled in the firmware and the \
                     Windows feature 'Windows Hypervisor Platform' is installed",
                    summarize_stderr(stderr)
                ),
            }
        }
    }
}

/// The error lines of QEMU's stderr (warnings dropped when errors exist),
/// joined and capped so a report stays readable.
fn summarize_stderr(stderr: &str) -> String {
    const MAX: usize = 400;
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let errors: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|l| !l.contains("warning:"))
        .collect();
    let chosen = if errors.is_empty() { lines } else { errors };
    if chosen.is_empty() {
        return "no error output".to_owned();
    }
    let joined = chosen.join(" | ");
    if joined.chars().count() <= MAX {
        joined
    } else {
        let cut: String = joined.chars().take(MAX).collect();
        format!("{cut}…")
    }
}

/// Checks that `path` is a character device the current user can open for
/// reading and writing, which is what QEMU needs for KVM.
///
/// This does not issue `KVM_GET_API_VERSION`; QEMU itself performs that check
/// when it starts with `-accel kvm`.
pub fn probe_kvm_device(path: &Path) -> HostProbe {
    let metadata = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) => {
            return HostProbe::Unavailable {
                reason: format!("{} not accessible: {e}", path.display()),
            };
        }
    };

    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        if !metadata.file_type().is_char_device() {
            return HostProbe::Unavailable {
                reason: format!("{} is not a character device", path.display()),
            };
        }
    }
    #[cfg(not(unix))]
    let _ = metadata;

    match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
    {
        Ok(_) => HostProbe::Usable {
            detail: format!(
                "{} is a character device and opens read/write",
                path.display()
            ),
        },
        Err(e) => HostProbe::Unavailable {
            reason: format!(
                "cannot open {} read/write: {e} (is the user in the 'kvm' group?)",
                path.display()
            ),
        },
    }
}

/// Parses the output of `qemu-system-x86_64 -accel help`.
///
/// Unknown accelerators (e.g. `xen`, `nitro`) are ignored.
pub fn parse_accel_help(output: &str) -> Vec<Accelerator> {
    output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.ends_with(':'))
        .filter_map(Accelerator::from_qemu_name)
        .collect()
}

/// Lists the accelerators compiled into the runtime's x86-64 system emulator.
pub fn list_qemu_accelerators(runtime: &QemuRuntime) -> Result<Vec<Accelerator>, String> {
    let out = run_probe(&runtime.system_x86_64, &["-accel", "help"], PROBE_TIMEOUT)?;
    if !out.success {
        return Err(format!(
            "-accel help exited unsuccessfully: {}",
            out.stderr.trim()
        ));
    }
    Ok(parse_accel_help(&out.stdout))
}

/// Error from [`detect_accelerator`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcceleratorError {
    ListingFailed(String),
    NoneUsable(AcceleratorSelectionError),
}

impl std::fmt::Display for AcceleratorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AcceleratorError::ListingFailed(m) => {
                write!(f, "listing QEMU accelerators failed: {m}")
            }
            AcceleratorError::NoneUsable(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for AcceleratorError {}

/// Probes the host and the QEMU binary and selects an accelerator.
pub fn detect_accelerator(
    os: HostOs,
    runtime: &QemuRuntime,
) -> Result<AcceleratorReport, AcceleratorError> {
    let supported = list_qemu_accelerators(runtime).map_err(AcceleratorError::ListingFailed)?;
    // Starting a probe VM is pointless if the binary lacks the accelerator;
    // `select_accelerator` reports that case on its own.
    let preferred = Accelerator::preferred_for(os);
    let probe = if os == HostOs::Windows && !supported.contains(&preferred) {
        HostProbe::Unavailable {
            reason: format!("not probed: the QEMU binary does not provide '{preferred}'"),
        }
    } else {
        probe_host(os, runtime)
    };
    select_accelerator(os, &probe, &supported).map_err(AcceleratorError::NoneUsable)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fedora_accel_help() {
        let out = "Accelerators supported in QEMU binary:\ntcg\nnitro\nxen\nkvm\n";
        assert_eq!(
            parse_accel_help(out),
            vec![Accelerator::Tcg, Accelerator::Kvm]
        );
    }

    #[test]
    fn parses_windows_style_output() {
        let out = "Accelerators supported in QEMU binary:\r\ntcg\r\nwhpx\r\n";
        assert_eq!(
            parse_accel_help(out),
            vec![Accelerator::Tcg, Accelerator::Whpx]
        );
    }

    #[test]
    fn missing_device_is_unavailable() {
        let probe = probe_kvm_device(Path::new("/nonexistent/avm/kvm"));
        assert!(matches!(probe, HostProbe::Unavailable { .. }));
    }

    #[cfg(unix)]
    #[test]
    fn regular_file_is_not_accepted_as_kvm() {
        let path = std::env::temp_dir().join(format!("avm-fake-kvm-{}", std::process::id()));
        std::fs::write(&path, b"").unwrap();
        let probe = probe_kvm_device(&path);
        std::fs::remove_file(&path).unwrap();
        match probe {
            HostProbe::Unavailable { reason } => assert!(reason.contains("not a character device")),
            other => panic!("unexpected probe result: {other:?}"),
        }
    }

    #[test]
    fn whpx_vm_that_stays_up_is_usable() {
        let probe = classify_whpx_probe(&ProbeExit::StillRunning, "", WHPX_SETTLE);
        match probe {
            HostProbe::Usable { detail } => assert!(detail.contains("-accel whpx"), "{detail}"),
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn early_exit_is_unavailable_with_qemu_error_and_hint() {
        let stderr = "qemu-system-x86_64.exe: warning: host doesn't support requested feature\r\n\
                      WHPX: No accelerator found, hr=00000000\r\n\
                      qemu-system-x86_64.exe: -accel whpx: failed to initialize whpx: No space left on device\r\n";
        let probe = classify_whpx_probe(&ProbeExit::Exited(Some(1)), stderr, WHPX_SETTLE);
        match probe {
            HostProbe::Unavailable { reason } => {
                assert!(reason.contains("code 1"), "{reason}");
                assert!(reason.contains("No accelerator found"), "{reason}");
                assert!(reason.contains("failed to initialize whpx"), "{reason}");
                assert!(!reason.contains("warning:"), "{reason}");
                assert!(reason.contains("Windows Hypervisor Platform"), "{reason}");
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn exit_without_output_or_code_is_still_unavailable() {
        let probe = classify_whpx_probe(&ProbeExit::Exited(None), "", WHPX_SETTLE);
        match probe {
            HostProbe::Unavailable { reason } => {
                assert!(reason.contains("code unknown"), "{reason}");
                assert!(reason.contains("no error output"), "{reason}");
            }
            other => panic!("unexpected: {other:?}"),
        }
        assert!(matches!(
            classify_whpx_probe(&ProbeExit::WaitFailed("x".into()), "", WHPX_SETTLE),
            HostProbe::Unavailable { .. }
        ));
    }

    #[test]
    fn long_stderr_is_capped() {
        let stderr = "e".repeat(5000);
        let probe = classify_whpx_probe(&ProbeExit::Exited(Some(1)), &stderr, WHPX_SETTLE);
        match probe {
            HostProbe::Unavailable { reason } => assert!(reason.chars().count() < 700),
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn whpx_probe_of_missing_binary_is_unavailable() {
        let version = crate::version::QemuVersion {
            major: 11,
            minor: 1,
            patch: 0,
        };
        let runtime = QemuRuntime {
            source: crate::runtime::RuntimeSource::CommandLine,
            dir: "/nonexistent/avm".into(),
            system_x86_64: "/nonexistent/avm/qemu-system-x86_64".into(),
            img: "/nonexistent/avm/qemu-img".into(),
            version,
            img_version: version,
            notes: Vec::new(),
        };
        assert!(matches!(
            probe_whpx(&runtime, Duration::from_millis(100)),
            HostProbe::Unavailable { .. }
        ));
    }
}
