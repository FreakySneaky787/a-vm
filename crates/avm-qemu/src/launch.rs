// SPDX-License-Identifier: Apache-2.0

//! QEMU command-line construction and process supervision.
//!
//! Arguments are built as a vector and passed to the OS directly; no shell is
//! involved. Values embedded in QEMU option strings (`key=value,...`) are
//! escaped so a comma in a path cannot inject additional options.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use avm_domain::testnet::OUTSIDE_MAC;
use avm_domain::{Accelerator, DiskBus, NicModel};

use crate::runtime::QemuRuntime;

/// Everything needed to start one x86-64 guest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchSpec {
    /// Guest name shown by QEMU. Restricted to `[A-Za-z0-9_-]`.
    pub name: String,
    pub accelerator: Accelerator,
    pub memory_mib: u32,
    pub vcpus: u32,
    /// Writable qcow2 system disk (for disposable runs: the overlay).
    pub system_disk: Option<PathBuf>,
    /// Optional read-only provisioning medium (e.g. a cloud-init NoCloud seed).
    pub seed: Option<SeedMedia>,
    /// How [`LaunchSpec::seed`] is attached to the guest.
    pub seed_bus: SeedBus,
    /// File that receives the guest's first serial port output.
    pub serial_log: PathBuf,
    /// Continue an existing [`LaunchSpec::serial_log`] instead of starting
    /// it afresh.
    pub append_serial: bool,
    /// UNIX socket path on which QEMU serves QMP (server side, no wait).
    pub qmp_socket: Option<PathBuf>,
    /// UNIX socket path for the QEMU Guest Agent virtio-serial channel.
    pub qga_socket: Option<PathBuf>,
    /// UNIX socket path for a second serial port (`ttyS1`), a two-way
    /// line for a serial console login (ISO templates).
    pub shell_socket: Option<PathBuf>,
    /// Forward `127.0.0.1:<port>` on the host to guest port 22.
    /// Only the loopback address is ever used.
    pub ssh_forward_port: Option<u16>,
    /// User-mode NAT with `restrict=on`: the guest reaches nothing outside
    /// the VM (no internet, no host services); the SSH forward still works.
    /// Template builds use it to prove they need no network (ADR-0020).
    pub restrict_network: bool,
    /// The card on the private network of a test with several VMs.
    pub test_nic: Option<TestNic>,
    /// UEFI firmware; `None` boots with QEMU's default BIOS.
    pub uefi: Option<UefiLaunch>,
    /// swtpm control socket for an emulated TPM 2.0 (CRB interface).
    pub tpm_socket: Option<PathBuf>,
    pub disk_bus: DiskBus,
    /// Network card on user-mode NAT; `None` attaches no network at all.
    pub nic_model: Option<NicModel>,
    /// Read-only CD-ROM images on the AHCI controller, in order.
    pub cdroms: Vec<PathBuf>,
    /// Boot the first CD-ROM before the system disk (OS installation).
    pub boot_from_cdrom: bool,
    /// Enable Hyper-V enlightenments for Windows guests.
    pub hyperv: bool,
    /// Attach a standard VGA adapter (headless otherwise). Windows needs a
    /// display adapter; it also enables QMP screendumps for diagnostics.
    pub vga: bool,
    /// UNIX socket path on which QEMU serves the VGA display over VNC
    /// (ADR-0013). Never a TCP port: `avmd` relays it to authenticated
    /// clients. Needs [`LaunchSpec::vga`].
    pub vnc_socket: Option<PathBuf>,
    /// Make QEMU exit when its parent process dies (`-run-with
    /// exit-with-parent=on`, Linux, QEMU >= 9.1). Set by [`QemuProcess::spawn`].
    pub exit_with_parent: bool,
    /// Attach QMP with `-object monitor-qmp` (QEMU >= 11.1, where `-mon` is
    /// deprecated) instead of `-mon`. Set by [`QemuProcess::spawn`].
    pub qmp_monitor_object: bool,
}

/// A read-only provisioning medium presented to the guest as a virtio disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeedMedia {
    /// A prebuilt raw image file (e.g. an ISO-9660 seed).
    Iso(PathBuf),
    /// A host directory exposed as a FAT volume by QEMU's `vvfat` driver.
    /// Needs no image tool on the host; the files must exist before QEMU
    /// starts, because `vvfat` reads the directory once at startup.
    FatDir { dir: PathBuf, label: String },
}

/// Device that presents [`LaunchSpec::seed`] to the guest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeedBus {
    /// virtio-blk disk (Linux guests have the driver built in).
    Virtio,
    /// Removable USB mass-storage device on an xHCI controller. Windows Setup
    /// needs no extra driver for it and searches removable media for
    /// `autounattend.xml`.
    UsbRemovable,
}

/// UEFI firmware files for one VM. `vars` must be a per-VM writable copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UefiLaunch {
    pub code: PathBuf,
    pub code_format: String,
    pub vars: PathBuf,
    pub vars_format: String,
    /// Secure Boot builds need SMM and a secure pflash.
    pub secure_boot: bool,
}

/// The id of the user-mode network backend the card is attached to.
const NETDEV_ID: &str = "net0";
const TEST_NETDEV_ID: &str = "net1";

fn nic_qemu_name(model: NicModel) -> &'static str {
    match model {
        NicModel::VirtioNet => "virtio-net-pci",
        NicModel::E1000e => "e1000e",
    }
}

/// A second network card whose frames QEMU serves on a local socket
/// (ADR-0041). The switch in `avm-vm` carries them to the other VMs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestNic {
    pub socket: PathBuf,
    pub mac: String,
}

impl LaunchSpec {
    /// A spec with conservative defaults: BIOS, virtio disk and NIC, no
    /// control sockets, no forwards.
    pub fn new(
        name: &str,
        accelerator: Accelerator,
        memory_mib: u32,
        vcpus: u32,
        serial_log: PathBuf,
    ) -> Self {
        LaunchSpec {
            name: name.to_owned(),
            accelerator,
            memory_mib,
            vcpus,
            system_disk: None,
            seed: None,
            seed_bus: SeedBus::Virtio,
            serial_log,
            append_serial: false,
            qmp_socket: None,
            qga_socket: None,
            shell_socket: None,
            ssh_forward_port: None,
            restrict_network: false,
            test_nic: None,
            uefi: None,
            tpm_socket: None,
            disk_bus: DiskBus::Virtio,
            nic_model: Some(NicModel::VirtioNet),
            cdroms: Vec::new(),
            boot_from_cdrom: false,
            hyperv: false,
            vga: false,
            vnc_socket: None,
            exit_with_parent: false,
            qmp_monitor_object: false,
        }
    }
}

/// Whether a guest-initiated reboot makes QEMU exit instead of resetting
/// the VM in place. Callers that expect guest reboots (e.g. an OS
/// installation) must start QEMU again with the same disks and UEFI vars.
///
/// Under WHPX (QEMU 11.1.0 for Windows) a VM reset is broken: the VM pauses
/// with "WHPX: Unexpected VP exit code 4" (and with `kernel-irqchip=off` the
/// firmware never restarts). Exiting on reboot turns that hang into a clean
/// process exit the controller can act on.
pub fn guest_reboot_exits(accelerator: Accelerator) -> bool {
    accelerator == Accelerator::Whpx
}

/// Escapes a value for QEMU's `key=value,key=value` option syntax.
pub fn escape_option_value(value: &str) -> String {
    value.replace(',', ",,")
}

fn path_value(path: &Path) -> Result<String, String> {
    path.to_str()
        .map(escape_option_value)
        .ok_or_else(|| format!("path is not valid UTF-8: {}", path.display()))
}

/// Builds the QEMU argument vector for `spec`.
pub fn build_args(spec: &LaunchSpec) -> Result<Vec<String>, String> {
    if spec.name.is_empty()
        || !spec
            .name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(format!("invalid guest name: {:?}", spec.name));
    }
    if spec.memory_mib == 0 || spec.vcpus == 0 {
        return Err("memory and vCPU count must be greater than zero".to_owned());
    }

    let mut cpu = match spec.accelerator {
        Accelerator::Kvm => "host".to_owned(),
        // WHPX cannot virtualize VMX: with `max` or `host` the first vCPU
        // run fails ("WHPX: Unexpected VP exit code 4") and the VM pauses.
        // Verified with QEMU 11.1.0 on an Intel Windows 11 host.
        Accelerator::Whpx => "max,-vmx".to_owned(),
        Accelerator::Tcg => "max".to_owned(),
    };
    if spec.hyperv {
        cpu.push_str(",hv_relaxed,hv_vapic,hv_spinlocks=0x1fff,hv_time");
    }
    let secure_boot = spec.uefi.as_ref().is_some_and(|u| u.secure_boot);
    let machine = if secure_boot { "q35,smm=on" } else { "q35" };

    let mut args: Vec<String> = vec![
        "-name".into(),
        format!("guest={}", spec.name),
        "-no-user-config".into(),
        "-nodefaults".into(),
        "-machine".into(),
        machine.into(),
        "-accel".into(),
        spec.accelerator.as_str().into(),
        "-cpu".into(),
        cpu,
        "-m".into(),
        spec.memory_mib.to_string(),
        "-smp".into(),
        spec.vcpus.to_string(),
        "-display".into(),
        "none".into(),
        "-chardev".into(),
        format!(
            "file,id=serial0,path={}{}",
            path_value(&spec.serial_log)?,
            if spec.append_serial { ",append=on" } else { "" }
        ),
        "-serial".into(),
        "chardev:serial0".into(),
    ];
    if let Some(shell) = &spec.shell_socket {
        args.push("-chardev".into());
        args.push(format!(
            "socket,id=serial1,path={},server=on,wait=off",
            path_value(shell)?
        ));
        args.push("-serial".into());
        args.push("chardev:serial1".into());
    }
    if guest_reboot_exits(spec.accelerator) {
        args.push("-action".into());
        args.push("reboot=shutdown".into());
    }
    if spec.exit_with_parent {
        args.push("-run-with".into());
        args.push("exit-with-parent=on".into());
    }

    if let Some(qmp) = &spec.qmp_socket {
        args.push("-chardev".into());
        args.push(format!(
            "socket,id=qmp0,path={},server=on,wait=off",
            path_value(qmp)?
        ));
        if spec.qmp_monitor_object {
            args.push("-object".into());
            args.push("monitor-qmp,id=qmpmon0,chardev=qmp0".into());
        } else {
            args.push("-mon".into());
            args.push("chardev=qmp0,mode=control".into());
        }
    }

    if let Some(uefi) = &spec.uefi {
        for format in [&uefi.code_format, &uefi.vars_format] {
            if format != "raw" && format != "qcow2" {
                return Err(format!("unsupported firmware format {format:?}"));
            }
        }
        if uefi.secure_boot {
            args.push("-global".into());
            args.push("driver=cfi.pflash01,property=secure,value=on".into());
        }
        args.push("-drive".into());
        args.push(format!(
            "if=pflash,unit=0,readonly=on,format={},file={}",
            uefi.code_format,
            path_value(&uefi.code)?
        ));
        args.push("-drive".into());
        args.push(format!(
            "if=pflash,unit=1,format={},file={}",
            uefi.vars_format,
            path_value(&uefi.vars)?
        ));
    }

    if let Some(tpm) = &spec.tpm_socket {
        args.push("-chardev".into());
        args.push(format!("socket,id=chrtpm,path={}", path_value(tpm)?));
        args.push("-tpmdev".into());
        args.push("emulator,id=tpm0,chardev=chrtpm".into());
        args.push("-device".into());
        args.push("tpm-crb,tpmdev=tpm0".into());
    }

    // The q35 AHCI controller has six ports (ide.0 .. ide.5).
    let sata_ports_needed = spec.cdroms.len()
        + usize::from(spec.disk_bus == DiskBus::Sata && spec.system_disk.is_some());
    if sata_ports_needed > 6 {
        return Err("too many SATA devices (max 6)".to_owned());
    }
    let mut next_port = 0;
    let disk_bootindex = if spec.boot_from_cdrom && !spec.cdroms.is_empty() {
        1
    } else {
        0
    };

    if let Some(disk) = &spec.system_disk {
        args.push("-drive".into());
        args.push(format!(
            "if=none,id=disk0,format=qcow2,file={}",
            path_value(disk)?
        ));
        args.push("-device".into());
        match spec.disk_bus {
            DiskBus::Virtio => args.push(format!(
                "virtio-blk-pci,drive=disk0,bootindex={disk_bootindex}"
            )),
            DiskBus::Sata => {
                args.push(format!(
                    "ide-hd,drive=disk0,bus=ide.{next_port},bootindex={disk_bootindex}"
                ));
                next_port += 1;
            }
        }
    }

    for (i, cd) in spec.cdroms.iter().enumerate() {
        args.push("-drive".into());
        args.push(format!(
            "if=none,id=cd{i},media=cdrom,readonly=on,file={}",
            path_value(cd)?
        ));
        args.push("-device".into());
        // Booting from the disk, the CD-ROMs come right after it: an empty
        // disk falls through to an installer ISO, and once the guest is
        // installed the disk boots itself, with the ISO still attached
        // (as VirtualBox and virt-install do).
        let boot = if spec.boot_from_cdrom {
            if i == 0 {
                ",bootindex=0".to_owned()
            } else {
                String::new()
            }
        } else {
            let after = usize::from(spec.system_disk.is_some());
            format!(",bootindex={}", after + i)
        };
        args.push(format!("ide-cd,drive=cd{i},bus=ide.{next_port}{boot}"));
        next_port += 1;
    }

    match &spec.seed {
        None => {}
        Some(SeedMedia::Iso(image)) => {
            args.push("-drive".into());
            args.push(format!(
                "if=none,id=seed0,format=raw,readonly=on,file={}",
                path_value(image)?
            ));
        }
        Some(SeedMedia::FatDir { dir, label }) => {
            if label.is_empty()
                || label.len() > 11
                || !label
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            {
                return Err(format!("invalid FAT volume label {label:?}"));
            }
            args.push("-blockdev".into());
            args.push(format!(
                "driver=vvfat,node-name=seed0,dir={},label={label},read-only=on",
                path_value(dir)?
            ));
        }
    }
    let mut xhci = false;
    if spec.seed.is_some() {
        match spec.seed_bus {
            SeedBus::Virtio => {
                args.push("-device".into());
                args.push("virtio-blk-pci,drive=seed0".into());
            }
            SeedBus::UsbRemovable => {
                args.push("-device".into());
                args.push("qemu-xhci,id=xhci0".into());
                xhci = true;
                args.push("-device".into());
                args.push("usb-storage,bus=xhci0.0,drive=seed0,removable=on".into());
            }
        }
    }

    if let Some(qga) = &spec.qga_socket {
        args.push("-chardev".into());
        args.push(format!(
            "socket,id=qga0,path={},server=on,wait=off",
            path_value(qga)?
        ));
        args.push("-device".into());
        args.push("virtio-serial-pci,id=vserial0".into());
        args.push("-device".into());
        args.push("virtserialport,bus=vserial0.0,chardev=qga0,name=org.qemu.guest_agent.0".into());
    }

    if spec.vga {
        args.push("-device".into());
        args.push("VGA".into());
    }
    if let Some(vnc) = &spec.vnc_socket {
        if !spec.vga {
            return Err("a VNC console needs a display adapter (vga)".to_owned());
        }
        // `-display none` stays: QEMU opens no window, VNC is an extra
        // display that only listens on this socket.
        args.push("-vnc".into());
        args.push(format!("unix:{}", path_value(vnc)?));
        // An absolute pointer, so the guest's cursor lands where the viewer
        // clicks; the default PS/2 mouse only moves relatively and drifts.
        if !xhci {
            args.push("-device".into());
            args.push("qemu-xhci,id=xhci0".into());
        }
        args.push("-device".into());
        args.push("usb-tablet,bus=xhci0.0".into());
    }

    // User-mode NAT or no network. The only possible host listener is an SSH
    // forward bound to the loopback address. The card is a `-device` of its
    // own: QEMU 11.1 gives a `-nic user,model=virtio-net-pci` card no MSI-X
    // vectors, so it falls back to a level-triggered INTx line, which WHPX
    // loses under sustained load and the guest network stops for good.
    if spec.restrict_network && spec.nic_model.is_none() {
        return Err("a restricted network needs a network card".to_owned());
    }
    match (spec.nic_model, spec.ssh_forward_port) {
        (None, Some(_)) => return Err("an SSH forward needs a network card".to_owned()),
        (None, None) => {
            args.push("-nic".into());
            args.push("none".into());
        }
        (Some(model), port) => {
            let mut netdev = format!("user,id={NETDEV_ID}");
            if spec.restrict_network {
                netdev.push_str(",restrict=on");
            }
            if let Some(port) = port {
                netdev.push_str(&format!(",hostfwd=tcp:127.0.0.1:{port}-:22"));
            }
            args.push("-netdev".into());
            args.push(netdev);
            args.push("-device".into());
            // With a second card the guest needs to know which is which.
            let mac = match &spec.test_nic {
                Some(_) => format!(",mac={OUTSIDE_MAC}"),
                None => String::new(),
            };
            args.push(format!("{},netdev={NETDEV_ID}{mac}", nic_qemu_name(model)));
        }
    }
    if let Some(nic) = &spec.test_nic {
        let Some(model) = spec.nic_model else {
            return Err("a test network needs the first network card, too".to_owned());
        };
        args.push("-netdev".into());
        args.push(format!(
            "stream,id={TEST_NETDEV_ID},server=on,addr.type=unix,addr.path={}",
            escape_option_value(&nic.socket.to_string_lossy())
        ));
        args.push("-device".into());
        args.push(format!(
            "{},netdev={TEST_NETDEV_ID},mac={}",
            nic_qemu_name(model),
            nic.mac
        ));
    }

    Ok(args)
}

/// A running QEMU process. The process is killed when this value is dropped,
/// so a failing caller never leaves an orphaned VM behind. If the controller
/// itself dies, QEMU exits too: via `-run-with exit-with-parent` on Linux and
/// via a kill-on-close Job Object on Windows (ADR-0009).
#[derive(Debug)]
pub struct QemuProcess {
    child: Option<Child>,
    /// Dropped after `Drop::drop` has killed and reaped the child.
    #[cfg(windows)]
    _job: crate::job::KillOnCloseJob,
}

impl QemuProcess {
    /// Starts `qemu-system-x86_64` for `spec`. QEMU's own stdout/stderr go to
    /// `process_log`.
    pub fn spawn(
        runtime: &QemuRuntime,
        spec: &LaunchSpec,
        process_log: &Path,
    ) -> Result<Self, String> {
        let mut spec = spec.clone();
        // Without this, QEMU outlives a killed controller (Drop does not run
        // on signals) and keeps the guest running as an orphan.
        spec.exit_with_parent =
            cfg!(target_os = "linux") && (runtime.version.major, runtime.version.minor) >= (9, 1);
        // QEMU 11.1 turned monitors into objects and deprecated `-mon`;
        // older runtimes (down to MIN_QEMU_VERSION) only know `-mon`.
        spec.qmp_monitor_object = (runtime.version.major, runtime.version.minor) >= (11, 1);
        let args = build_args(&spec)?;
        let log = File::create(process_log)
            .map_err(|e| format!("cannot create {}: {e}", process_log.display()))?;
        let log_err = log
            .try_clone()
            .map_err(|e| format!("cannot clone log handle: {e}"))?;
        let mut command = Command::new(&runtime.system_x86_64);
        command
            .args(&args)
            .stdin(Stdio::null())
            .stdout(log)
            .stderr(log_err);
        #[cfg(windows)]
        {
            // `avmd` has no console; without this flag Windows would open a
            // console window for every VM it starts.
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let child = command
            .spawn()
            .map_err(|e| format!("failed to start {}: {e}", runtime.system_x86_64.display()))?;
        #[cfg(windows)]
        let mut child = child;
        #[cfg(windows)]
        let _job = crate::job::contain_or_kill(&mut child)?;
        Ok(QemuProcess {
            child: Some(child),
            #[cfg(windows)]
            _job,
        })
    }

    pub fn id(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }

    /// Returns the exit status if QEMU has already exited.
    pub fn try_wait(&mut self) -> Result<Option<ExitStatus>, String> {
        match self.child.as_mut() {
            Some(child) => child.try_wait().map_err(|e| e.to_string()),
            None => Err("process already reaped".to_owned()),
        }
    }

    /// Waits up to `timeout` for QEMU to exit on its own.
    pub fn wait_timeout(&mut self, timeout: Duration) -> Result<Option<ExitStatus>, String> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.try_wait()? {
                return Ok(Some(status));
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Forcefully terminates QEMU and reaps it.
    pub fn kill(&mut self) -> Result<ExitStatus, String> {
        let mut child = self.child.take().ok_or("process already reaped")?;
        if let Ok(Some(status)) = child.try_wait() {
            return Ok(status);
        }
        child.kill().map_err(|e| format!("kill failed: {e}"))?;
        child.wait().map_err(|e| format!("wait failed: {e}"))
    }
}

impl Drop for QemuProcess {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> LaunchSpec {
        let mut s = LaunchSpec::new(
            "avm-test",
            Accelerator::Kvm,
            1024,
            2,
            PathBuf::from("/run/avm/serial.log"),
        );
        s.system_disk = Some(PathBuf::from("/run/avm/disk.qcow2"));
        s.seed = Some(SeedMedia::Iso(PathBuf::from("/run/avm/seed.iso")));
        s
    }

    fn windows_spec() -> LaunchSpec {
        let mut s = spec();
        s.seed = None;
        s.uefi = Some(UefiLaunch {
            code: PathBuf::from("/fw/CODE.secboot.qcow2"),
            code_format: "qcow2".into(),
            vars: PathBuf::from("/run/avm/VARS.qcow2"),
            vars_format: "qcow2".into(),
            secure_boot: true,
        });
        s.tpm_socket = Some(PathBuf::from("/run/avm/tpm.sock"));
        s.disk_bus = DiskBus::Sata;
        s.nic_model = Some(NicModel::E1000e);
        s.cdroms = vec![
            PathBuf::from("/iso/win11.iso"),
            PathBuf::from("/run/avm/setup.iso"),
        ];
        s.boot_from_cdrom = true;
        s.hyperv = true;
        s.vga = true;
        s
    }

    #[test]
    fn builds_windows_11_arguments() {
        let args = build_args(&windows_spec()).unwrap();
        assert_eq!(value_after(&args, "-machine"), ["q35,smm=on"]);
        assert_eq!(
            value_after(&args, "-cpu"),
            ["host,hv_relaxed,hv_vapic,hv_spinlocks=0x1fff,hv_time"]
        );
        assert_eq!(
            value_after(&args, "-global"),
            ["driver=cfi.pflash01,property=secure,value=on"]
        );
        assert_eq!(
            value_after(&args, "-drive"),
            [
                "if=pflash,unit=0,readonly=on,format=qcow2,file=/fw/CODE.secboot.qcow2",
                "if=pflash,unit=1,format=qcow2,file=/run/avm/VARS.qcow2",
                "if=none,id=disk0,format=qcow2,file=/run/avm/disk.qcow2",
                "if=none,id=cd0,media=cdrom,readonly=on,file=/iso/win11.iso",
                "if=none,id=cd1,media=cdrom,readonly=on,file=/run/avm/setup.iso",
            ]
        );
        assert_eq!(
            value_after(&args, "-device"),
            [
                "tpm-crb,tpmdev=tpm0",
                "ide-hd,drive=disk0,bus=ide.0,bootindex=1",
                "ide-cd,drive=cd0,bus=ide.1,bootindex=0",
                "ide-cd,drive=cd1,bus=ide.2",
                "VGA",
                "e1000e,netdev=net0",
            ]
        );
        assert_eq!(
            value_after(&args, "-tpmdev"),
            ["emulator,id=tpm0,chardev=chrtpm"]
        );
        assert_eq!(value_after(&args, "-netdev"), ["user,id=net0"]);
    }

    #[test]
    fn exit_with_parent_is_opt_in() {
        let mut s = spec();
        assert!(!build_args(&s).unwrap().contains(&"-run-with".to_owned()));
        s.exit_with_parent = true;
        assert_eq!(
            value_after(&build_args(&s).unwrap(), "-run-with"),
            ["exit-with-parent=on"]
        );
    }

    #[test]
    fn qmp_monitor_object_replaces_mon() {
        let mut s = spec();
        s.qmp_socket = Some(PathBuf::from("/run/avm/qmp.sock"));
        let legacy = build_args(&s).unwrap();
        assert_eq!(value_after(&legacy, "-mon"), ["chardev=qmp0,mode=control"]);
        assert!(!legacy.contains(&"-object".to_owned()));
        s.qmp_monitor_object = true;
        let args = build_args(&s).unwrap();
        assert!(!args.contains(&"-mon".to_owned()));
        assert_eq!(
            value_after(&args, "-object"),
            ["monitor-qmp,id=qmpmon0,chardev=qmp0"]
        );
        assert_eq!(
            value_after(&args, "-chardev")[1],
            "socket,id=qmp0,path=/run/avm/qmp.sock,server=on,wait=off"
        );
    }

    #[test]
    fn booting_from_disk_falls_through_to_the_cdroms() {
        let mut s = windows_spec();
        s.boot_from_cdrom = false;
        let args = build_args(&s).unwrap();
        let devices = value_after(&args, "-device");
        assert!(devices.contains(&"ide-hd,drive=disk0,bus=ide.0,bootindex=0"));
        assert!(devices.contains(&"ide-cd,drive=cd0,bus=ide.1,bootindex=1"));
        assert!(devices.contains(&"ide-cd,drive=cd1,bus=ide.2,bootindex=2"));
        // Without a disk, the first CD-ROM comes first.
        s.system_disk = None;
        let args = build_args(&s).unwrap();
        assert!(value_after(&args, "-device").contains(&"ide-cd,drive=cd0,bus=ide.0,bootindex=0"));
    }

    #[test]
    fn installed_windows_boots_from_disk() {
        let mut s = windows_spec();
        s.cdroms.clear();
        s.boot_from_cdrom = false;
        let args = build_args(&s).unwrap();
        assert!(
            value_after(&args, "-device").contains(&"ide-hd,drive=disk0,bus=ide.0,bootindex=0")
        );
    }

    #[test]
    fn rejects_unknown_firmware_format_and_too_many_cdroms() {
        let mut s = windows_spec();
        if let Some(u) = s.uefi.as_mut() {
            u.vars_format = "vmdk".into();
        }
        assert!(build_args(&s).is_err());
        let mut s = windows_spec();
        s.cdroms = vec![PathBuf::from("/x.iso"); 6];
        assert!(build_args(&s).is_err());
    }

    fn value_after<'a>(args: &'a [String], flag: &str) -> Vec<&'a str> {
        args.windows(2)
            .filter(|w| w[0] == flag)
            .map(|w| w[1].as_str())
            .collect()
    }

    #[test]
    fn builds_kvm_arguments() {
        let args = build_args(&spec()).unwrap();
        assert_eq!(value_after(&args, "-accel"), ["kvm"]);
        assert_eq!(value_after(&args, "-cpu"), ["host"]);
        assert_eq!(value_after(&args, "-m"), ["1024"]);
        assert_eq!(value_after(&args, "-smp"), ["2"]);
        assert!(args.contains(&"-nodefaults".to_string()));
        assert_eq!(
            value_after(&args, "-drive"),
            [
                "if=none,id=disk0,format=qcow2,file=/run/avm/disk.qcow2",
                "if=none,id=seed0,format=raw,readonly=on,file=/run/avm/seed.iso"
            ]
        );
    }

    #[test]
    fn tcg_uses_portable_cpu_model() {
        let mut s = spec();
        s.accelerator = Accelerator::Tcg;
        let args = build_args(&s).unwrap();
        assert_eq!(value_after(&args, "-accel"), ["tcg"]);
        assert_eq!(value_after(&args, "-cpu"), ["max"]);
    }

    #[test]
    fn fat_dir_seed_uses_read_only_vvfat_with_label() {
        let mut s = spec();
        s.seed = Some(SeedMedia::FatDir {
            dir: PathBuf::from("C:\\run,avm\\seed"),
            label: "cidata".into(),
        });
        let args = build_args(&s).unwrap();
        assert_eq!(
            value_after(&args, "-blockdev"),
            ["driver=vvfat,node-name=seed0,dir=C:\\run,,avm\\seed,label=cidata,read-only=on"]
        );
        assert!(value_after(&args, "-device").contains(&"virtio-blk-pci,drive=seed0"));
        // Only the system disk uses -drive.
        assert_eq!(value_after(&args, "-drive").len(), 1);
    }

    #[test]
    fn usb_seed_is_a_removable_xhci_disk() {
        let mut s = windows_spec();
        s.seed = Some(SeedMedia::FatDir {
            dir: PathBuf::from("/run/avm/setup"),
            label: "AVMSETUP".into(),
        });
        s.seed_bus = SeedBus::UsbRemovable;
        let args = build_args(&s).unwrap();
        let devices = value_after(&args, "-device");
        assert!(devices.contains(&"qemu-xhci,id=xhci0"));
        assert!(devices.contains(&"usb-storage,bus=xhci0.0,drive=seed0,removable=on"));
        assert!(
            !devices
                .iter()
                .any(|d| d.starts_with("virtio-blk-pci,drive=seed0"))
        );
        assert_eq!(
            value_after(&args, "-blockdev"),
            ["driver=vvfat,node-name=seed0,dir=/run/avm/setup,label=AVMSETUP,read-only=on"]
        );
    }

    #[test]
    fn fat_dir_seed_rejects_bad_labels() {
        for label in ["", "twelve-chars", "a,b", "a=b"] {
            let mut s = spec();
            s.seed = Some(SeedMedia::FatDir {
                dir: PathBuf::from("/run/avm/seed"),
                label: label.into(),
            });
            assert!(build_args(&s).is_err(), "label {label:?} accepted");
        }
    }

    #[test]
    fn whpx_masks_nested_vmx() {
        let mut s = windows_spec();
        s.accelerator = Accelerator::Whpx;
        let args = build_args(&s).unwrap();
        assert_eq!(value_after(&args, "-accel"), ["whpx"]);
        assert_eq!(
            value_after(&args, "-cpu"),
            ["max,-vmx,hv_relaxed,hv_vapic,hv_spinlocks=0x1fff,hv_time"]
        );
    }

    #[test]
    fn only_whpx_exits_on_guest_reboot() {
        let mut s = windows_spec();
        for accel in [Accelerator::Kvm, Accelerator::Tcg] {
            s.accelerator = accel;
            assert!(!guest_reboot_exits(accel));
            assert!(value_after(&build_args(&s).unwrap(), "-action").is_empty());
        }
        s.accelerator = Accelerator::Whpx;
        assert!(guest_reboot_exits(Accelerator::Whpx));
        assert_eq!(
            value_after(&build_args(&s).unwrap(), "-action"),
            ["reboot=shutdown"]
        );
    }

    #[test]
    fn commas_in_paths_cannot_inject_options() {
        let mut s = spec();
        s.system_disk = Some(PathBuf::from("/tmp/evil,format=raw,file=/etc/shadow"));
        let args = build_args(&s).unwrap();
        assert_eq!(
            value_after(&args, "-drive")[0],
            "if=none,id=disk0,format=qcow2,file=/tmp/evil,,format=raw,,file=/etc/shadow"
        );
    }

    #[test]
    fn rejects_bad_names_and_sizes() {
        let mut s = spec();
        s.name = "a b".into();
        assert!(build_args(&s).is_err());
        let mut s = spec();
        s.memory_mib = 0;
        assert!(build_args(&s).is_err());
    }

    #[test]
    fn no_host_ports_are_forwarded_by_default() {
        let args = build_args(&spec()).unwrap();
        assert!(!args.iter().any(|a| a.contains("hostfwd")));
    }

    #[test]
    fn ssh_forward_binds_loopback_only() {
        let mut s = spec();
        s.ssh_forward_port = Some(40022);
        let args = build_args(&s).unwrap();
        assert_eq!(
            value_after(&args, "-netdev"),
            ["user,id=net0,hostfwd=tcp:127.0.0.1:40022-:22"]
        );
        assert!(
            value_after(&args, "-device").contains(&"virtio-net-pci,netdev=net0"),
            "the card must be a -device of its own (MSI-X)"
        );
        assert!(value_after(&args, "-nic").is_empty());
    }

    #[test]
    fn the_test_network_is_a_second_card_on_a_local_socket() {
        let mut s = spec();
        s.ssh_forward_port = Some(40022);
        s.test_nic = Some(TestNic {
            socket: PathBuf::from("/run/a,b/net.sock"),
            mac: "52:54:00:d5:4d:0b".into(),
        });
        let args = build_args(&s).unwrap();
        assert_eq!(
            value_after(&args, "-netdev"),
            [
                "user,id=net0,hostfwd=tcp:127.0.0.1:40022-:22",
                "stream,id=net1,server=on,addr.type=unix,addr.path=/run/a,,b/net.sock"
            ]
        );
        let devices = value_after(&args, "-device");
        // The guest tells its cards apart by these addresses.
        assert!(devices.contains(&"virtio-net-pci,netdev=net0,mac=52:54:00:12:34:56"));
        assert!(devices.contains(&"virtio-net-pci,netdev=net1,mac=52:54:00:d5:4d:0b"));
        // The first card is the way in: there is no test network without it.
        s.ssh_forward_port = None;
        s.nic_model = None;
        assert!(build_args(&s).is_err());
    }

    #[test]
    fn restricted_network_keeps_the_ssh_forward() {
        let mut s = spec();
        s.restrict_network = true;
        s.ssh_forward_port = Some(40022);
        let args = build_args(&s).unwrap();
        assert_eq!(
            value_after(&args, "-netdev"),
            ["user,id=net0,restrict=on,hostfwd=tcp:127.0.0.1:40022-:22"]
        );
        s.ssh_forward_port = None;
        s.nic_model = None;
        assert!(build_args(&s).is_err());
    }

    #[test]
    fn control_channels_use_unix_sockets() {
        let mut s = spec();
        s.qmp_socket = Some(PathBuf::from("/run/avm/qmp.sock"));
        s.qga_socket = Some(PathBuf::from("/run/avm/qga.sock"));
        let args = build_args(&s).unwrap();
        assert_eq!(
            value_after(&args, "-chardev"),
            [
                "file,id=serial0,path=/run/avm/serial.log",
                "socket,id=qmp0,path=/run/avm/qmp.sock,server=on,wait=off",
                "socket,id=qga0,path=/run/avm/qga.sock,server=on,wait=off",
            ]
        );
        assert_eq!(value_after(&args, "-mon"), ["chardev=qmp0,mode=control"]);
        assert!(
            !args
                .iter()
                .any(|a| a.contains("tcp:") && !a.contains("127.0.0.1"))
        );
    }

    #[test]
    fn a_shell_socket_is_a_second_serial_port() {
        let plain = build_args(&spec()).unwrap();
        let mut s = spec();
        s.shell_socket = Some(PathBuf::from("/run/avm/sh.sock"));
        let args = build_args(&s).unwrap();
        assert_eq!(
            value_after(&args, "-chardev"),
            [
                "file,id=serial0,path=/run/avm/serial.log",
                "socket,id=serial1,path=/run/avm/sh.sock,server=on,wait=off",
            ]
        );
        assert_eq!(
            value_after(&args, "-serial"),
            ["chardev:serial0", "chardev:serial1"]
        );
        // Without it nothing changes.
        assert!(!plain.iter().any(|a| a.contains("serial1")));
    }

    #[test]
    fn disk_is_optional() {
        let mut s = spec();
        s.system_disk = None;
        s.seed = None;
        let args = build_args(&s).unwrap();
        assert!(value_after(&args, "-drive").is_empty());
    }
    #[test]
    fn vnc_listens_only_on_a_unix_socket_and_needs_vga() {
        let mut s = windows_spec();
        assert!(!build_args(&s).unwrap().iter().any(|a| a == "-vnc"));
        s.vnc_socket = Some(PathBuf::from("/run/avm/vnc,1.sock"));
        let args = build_args(&s).unwrap();
        assert_eq!(value_after(&args, "-vnc"), ["unix:/run/avm/vnc,,1.sock"]);
        assert_eq!(value_after(&args, "-display"), ["none"], "no window");
        // A console gets an absolute pointer on an xHCI controller…
        let devices = value_after(&args, "-device");
        assert!(devices.contains(&"qemu-xhci,id=xhci0"));
        assert!(devices.contains(&"usb-tablet,bus=xhci0.0"));
        // …which it shares with a USB seed volume.
        s.seed = Some(SeedMedia::FatDir {
            dir: PathBuf::from("C:\\seed"),
            label: "cidata".into(),
        });
        s.seed_bus = SeedBus::UsbRemovable;
        let args = build_args(&s).unwrap();
        let devices = value_after(&args, "-device");
        assert!(devices.contains(&"usb-tablet,bus=xhci0.0"));
        assert_eq!(
            devices
                .iter()
                .filter(|d| d.starts_with("qemu-xhci"))
                .count(),
            1
        );
        s.vga = false;
        assert!(build_args(&s).unwrap_err().contains("display adapter"));
    }

    #[test]
    fn the_serial_log_starts_afresh_unless_told() {
        let mut s = LaunchSpec::new("s", Accelerator::Kvm, 512, 1, PathBuf::from("/s.log"));
        let chardev =
            |s: &LaunchSpec| value_after(&build_args(s).unwrap(), "-chardev")[0].to_owned();
        assert_eq!(chardev(&s), "file,id=serial0,path=/s.log");
        s.append_serial = true;
        assert_eq!(chardev(&s), "file,id=serial0,path=/s.log,append=on");
    }
}
