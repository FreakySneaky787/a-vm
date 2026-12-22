// SPDX-License-Identifier: Apache-2.0

//! Integration tests against a real QEMU installation.
//!
//! Ignored by default. Run with:
//!
//! ```text
//! AVM_TEST_QEMU_DIR=/usr/bin cargo test -p avm-qemu -- --ignored
//! ```

use std::path::{Path, PathBuf};

use avm_domain::{Accelerator, HostInfo, HostOs};
use avm_qemu::{
    MIN_QEMU_VERSION, RuntimeSource, detect_accelerator, list_qemu_accelerators, resolve_runtime,
};

fn qemu_dir() -> PathBuf {
    std::env::var_os("AVM_TEST_QEMU_DIR")
        .map(PathBuf::from)
        .expect("set AVM_TEST_QEMU_DIR to the directory containing qemu-system-x86_64 and qemu-img")
}

#[test]
#[ignore = "requires a QEMU installation (AVM_TEST_QEMU_DIR)"]
fn resolves_real_runtime() {
    let runtime = resolve_runtime(&qemu_dir(), RuntimeSource::Environment).unwrap();
    assert!(runtime.version >= MIN_QEMU_VERSION);
    assert!(runtime.img_version >= MIN_QEMU_VERSION);
}

#[test]
#[ignore = "requires a QEMU installation (AVM_TEST_QEMU_DIR)"]
fn real_qemu_lists_tcg() {
    let runtime = resolve_runtime(&qemu_dir(), RuntimeSource::Environment).unwrap();
    let accels = list_qemu_accelerators(&runtime).unwrap();
    assert!(accels.contains(&Accelerator::Tcg), "got {accels:?}");
}

#[test]
#[ignore = "requires a QEMU installation (AVM_TEST_QEMU_DIR)"]
fn selects_an_accelerator_on_this_host() {
    let host = HostInfo::detect().unwrap();
    let runtime = resolve_runtime(&qemu_dir(), RuntimeSource::Environment).unwrap();
    let report = detect_accelerator(host.os, &runtime).unwrap();
    // Hardware acceleration is only reported when it is actually usable.
    if report.hardware_accelerated() {
        assert_eq!(report.selected, Accelerator::preferred_for(host.os));
        if host.os == HostOs::Linux {
            assert_eq!(report.selected, Accelerator::Kvm);
        }
    } else {
        assert_eq!(report.selected, Accelerator::Tcg);
    }
}

#[test]
#[ignore = "requires a QEMU installation (AVM_TEST_QEMU_DIR)"]
fn qmp_reports_running_and_quits_cleanly() {
    use std::time::Duration;

    use avm_qemu::{LaunchSpec, QemuProcess, connect_local};

    let runtime = resolve_runtime(&qemu_dir(), RuntimeSource::Environment).unwrap();
    let dir = std::env::temp_dir().join(format!("avm-qmp-it-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let qmp_socket = dir.join("qmp.sock");
    let mut spec = LaunchSpec::new(
        "avm-qmp-it",
        Accelerator::Tcg,
        64,
        1,
        dir.join("serial.log"),
    );
    spec.qmp_socket = Some(qmp_socket.clone());
    // An unconnected guest agent channel must not delay startup (ADR-0008).
    let qga_socket = dir.join("qga.sock");
    spec.qga_socket = Some(qga_socket.clone());
    let mut qemu = QemuProcess::spawn(&runtime, &spec, &dir.join("qemu.log")).unwrap();
    let qmp = connect_local(&qmp_socket, Duration::from_secs(10)).unwrap();
    assert_eq!(qmp.qemu_version(), Some(runtime.version.to_string()));
    // A second session after the first one closed must work (reconnect).
    drop(qmp);
    let mut qmp = connect_local(&qmp_socket, Duration::from_secs(10)).unwrap();
    assert_eq!(qmp.query_status().unwrap(), "running");
    // The guest agent socket accepts a connection while QEMU runs.
    drop(avm_qemu::ipc::connect(&qga_socket).unwrap());

    // `quit` may close the socket before or after its reply arrives.
    let _ = qmp.execute("quit", None, Duration::from_secs(5));
    let status = qemu.wait_timeout(Duration::from_secs(10)).unwrap();
    assert!(status.is_some(), "QEMU did not exit after quit");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
#[ignore = "requires a QEMU installation (AVM_TEST_QEMU_DIR)"]
fn accelerated_vm_keeps_running() {
    use std::time::Duration;

    use avm_qemu::{LaunchSpec, QemuProcess, connect_local};

    let host = HostInfo::detect().unwrap();
    let runtime = resolve_runtime(&qemu_dir(), RuntimeSource::Environment).unwrap();
    let report = detect_accelerator(host.os, &runtime).unwrap();
    let dir = std::env::temp_dir().join(format!("avm-accel-it-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let qmp_socket = dir.join("qmp.sock");
    // The CPU model chosen by `build_args` for the selected accelerator must
    // survive actually running vCPUs (SeaBIOS, no disk), not only startup.
    let mut spec = LaunchSpec::new(
        "avm-accel-it",
        report.selected,
        256,
        2,
        dir.join("serial.log"),
    );
    spec.qmp_socket = Some(qmp_socket.clone());
    spec.hyperv = true;
    let mut qemu = QemuProcess::spawn(&runtime, &spec, &dir.join("qemu.log")).unwrap();
    let mut qmp = connect_local(&qmp_socket, Duration::from_secs(10)).unwrap();
    std::thread::sleep(Duration::from_secs(2));
    let status = qmp.query_status().unwrap();
    let log = std::fs::read_to_string(dir.join("qemu.log")).unwrap_or_default();
    assert_eq!(status, "running", "accelerator {}: {log}", report.selected);

    let _ = qmp.execute("quit", None, Duration::from_secs(5));
    assert!(
        qemu.wait_timeout(Duration::from_secs(10))
            .unwrap()
            .is_some()
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The Windows 11 `bypass` profile (ADR-0010): UEFI firmware without SMM,
/// selected the way the Phase 0 driver selected it, runs under the host's accelerator,
/// and the firmware sees a `vvfat` folder attached as a removable USB disk.
#[test]
#[ignore = "requires a QEMU installation (AVM_TEST_QEMU_DIR)"]
fn non_smm_uefi_sees_usb_vvfat_volume() {
    use std::time::{Duration, Instant};

    use avm_qemu::{
        LaunchSpec, QemuProcess, SeedBus, SeedMedia, UefiLaunch, connect_local, descriptor_dirs,
        find_uefi_firmware,
    };

    let host = HostInfo::detect().unwrap();
    let runtime = resolve_runtime(&qemu_dir(), RuntimeSource::Environment).unwrap();
    let report = detect_accelerator(host.os, &runtime).unwrap();
    let machine = format!("pc-q35-{}.{}", runtime.version.major, runtime.version.minor);
    let fw = find_uefi_firmware(
        &descriptor_dirs(&runtime.dir),
        &machine,
        &[],
        &["requires-smm"],
    )
    .unwrap();
    assert!(!fw.requires_smm());

    let dir = std::env::temp_dir().join(format!("avm-uefi-usb-it-{}", std::process::id()));
    let setup = dir.join("setup");
    std::fs::create_dir_all(&setup).unwrap();
    std::fs::write(setup.join("autounattend.xml"), "<unattend/>").unwrap();
    let vars = dir.join(format!("VARS.{}", fw.vars_format));
    std::fs::copy(&fw.vars_template, &vars).unwrap();
    let mut perms = std::fs::metadata(&vars).unwrap().permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    perms.set_readonly(false);
    std::fs::set_permissions(&vars, perms).unwrap();

    let serial_log = dir.join("serial.log");
    let qmp_socket = dir.join("qmp.sock");
    let mut spec = LaunchSpec::new(
        "avm-uefi-usb-it",
        report.selected,
        1024,
        2,
        serial_log.clone(),
    );
    spec.qmp_socket = Some(qmp_socket.clone());
    spec.uefi = Some(UefiLaunch {
        code: fw.code.clone(),
        code_format: fw.code_format.clone(),
        vars,
        vars_format: fw.vars_format.clone(),
        secure_boot: false,
    });
    spec.seed = Some(SeedMedia::FatDir {
        dir: setup,
        label: "AVMSETUP".into(),
    });
    spec.seed_bus = SeedBus::UsbRemovable;
    spec.hyperv = true;
    spec.vga = true;
    let mut qemu = QemuProcess::spawn(&runtime, &spec, &dir.join("qemu.log")).unwrap();
    let mut qmp = connect_local(&qmp_socket, Duration::from_secs(10)).unwrap();

    // With no bootable disk, OVMF's boot manager tries each device and logs
    // the USB disk on the serial console.
    let deadline = Instant::now() + Duration::from_secs(60);
    let seen = loop {
        let serial =
            String::from_utf8_lossy(&std::fs::read(&serial_log).unwrap_or_default()).into_owned();
        if serial.contains("USB HARDDRIVE") {
            break true;
        }
        if Instant::now() >= deadline || qemu.try_wait().unwrap().is_some() {
            break false;
        }
        std::thread::sleep(Duration::from_millis(500));
    };
    let status = qmp.query_status();
    let log = std::fs::read_to_string(dir.join("qemu.log")).unwrap_or_default();
    let _ = qmp.execute("quit", None, Duration::from_secs(5));
    let _ = qemu.wait_timeout(Duration::from_secs(10));
    assert!(
        seen,
        "firmware did not report the USB disk; qemu.log: {log}"
    );
    assert_eq!(
        status.unwrap(),
        "running",
        "accelerator {}",
        report.selected
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Role of the re-executed test binary in `qemu_dies_with_a_killed_controller`.
const CONTROLLER_ENV: &str = "AVM_IT_CONTROLLER_DIR";

#[test]
#[ignore = "requires a QEMU installation (AVM_TEST_QEMU_DIR)"]
fn qemu_dies_with_a_killed_controller() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    if let Some(dir) = std::env::var_os(CONTROLLER_ENV) {
        return run_controller(PathBuf::from(dir));
    }

    // Re-run this test binary as a "controller" that starts QEMU, then kill
    // the controller hard (TerminateProcess / SIGKILL): no Drop runs, so only
    // the OS mechanism (Job Object / exit-with-parent) can stop QEMU.
    let dir = std::env::temp_dir().join(format!("avm-orphan-it-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut controller = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "qemu_dies_with_a_killed_controller",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CONTROLLER_ENV, &dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let stdout = BufReader::new(controller.stdout.take().unwrap());
    let qemu_pid: u32 = stdout
        .lines()
        .map_while(Result::ok)
        // libtest may print "test <name> ... " on the same line first.
        .find_map(|l| {
            l.split_once("QEMU_PID=")
                .map(|(_, pid)| pid.trim().parse().unwrap())
        })
        .expect("controller did not report a QEMU pid");
    assert!(
        pid_alive(qemu_pid),
        "QEMU {qemu_pid} not running before the kill"
    );

    controller.kill().unwrap();
    controller.wait().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while pid_alive(qemu_pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    let survived = pid_alive(qemu_pid);
    if survived {
        kill_pid(qemu_pid);
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(!survived, "QEMU {qemu_pid} outlived its killed controller");
}

fn run_controller(dir: PathBuf) {
    use std::io::Write;
    use std::time::Duration;

    use avm_qemu::{LaunchSpec, QemuProcess, connect_local};

    let runtime = resolve_runtime(&qemu_dir(), RuntimeSource::Environment).unwrap();
    let qmp_socket = dir.join("qmp.sock");
    let mut spec = LaunchSpec::new(
        "avm-orphan-it",
        Accelerator::Tcg,
        64,
        1,
        dir.join("serial.log"),
    );
    spec.qmp_socket = Some(qmp_socket.clone());
    let qemu = QemuProcess::spawn(&runtime, &spec, &dir.join("qemu.log")).unwrap();
    let mut qmp = connect_local(&qmp_socket, Duration::from_secs(10)).unwrap();
    assert_eq!(qmp.query_status().unwrap(), "running");
    println!("QEMU_PID={}", qemu.id().unwrap());
    std::io::stdout().flush().unwrap();
    // Wait to be killed. If that never happens, Drop cleans up after 60 s.
    std::thread::sleep(Duration::from_secs(60));
}

fn pid_alive(pid: u32) -> bool {
    if cfg!(windows) {
        let out = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).contains(&format!("\"{pid}\""))
    } else {
        Path::new(&format!("/proc/{pid}")).exists()
    }
}

fn kill_pid(pid: u32) {
    let pid = pid.to_string();
    let _ = if cfg!(windows) {
        std::process::Command::new("taskkill")
            .args(["/F", "/PID", &pid])
            .output()
    } else {
        std::process::Command::new("kill")
            .args(["-9", &pid])
            .output()
    };
}
