// SPDX-License-Identifier: Apache-2.0

//! Maps a backend-independent [`VmConfig`] onto a QEMU [`LaunchSpec`].
//!
//! This is the single gate between a stored VM definition and a QEMU
//! process: it runs both validation stages and refuses to build a spec while
//! any error remains. Per-run resources that the controller allocates
//! (sockets, logs, the per-VM UEFI vars copy, the swtpm socket) are passed in
//! as [`VmResources`] and must match the configured firmware.

use std::path::PathBuf;

use avm_domain::{BootDevice, Display, Firmware, HostSupport, Network, Validation, VmConfig};

use crate::launch::{LaunchSpec, SeedBus, SeedMedia, TestNic, UefiLaunch};

/// Volume label of a cloud-init NoCloud seed (`avm_guest::cloudinit::SEED_LABEL`).
pub const CLOUD_INIT_LABEL: &str = "cidata";

/// Per-run resources allocated by the controller for one VM start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmResources {
    pub serial_log: PathBuf,
    /// Continue an existing serial log (a relaunch for a guest reboot).
    pub append_serial: bool,
    pub qmp_socket: Option<PathBuf>,
    pub qga_socket: Option<PathBuf>,
    /// A second serial port for a serial console login (ISO templates).
    pub shell_socket: Option<PathBuf>,
    /// Loopback-only SSH forward, used by guest integration (Phase 2).
    pub ssh_forward_port: Option<u16>,
    /// No outside access on the NAT network (`restrict=on`).
    pub restrict_network: bool,
    /// The card on a test's private network.
    pub test_nic: Option<TestNic>,
    /// Resolved UEFI firmware with a per-VM writable vars copy. Required for
    /// [`Firmware::Uefi`] (non-secure) and [`Firmware::UefiSecureBootTpm`]
    /// (Secure Boot build); must be absent for [`Firmware::Bios`].
    pub uefi: Option<UefiLaunch>,
    /// Control socket of the VM's swtpm. Required exactly for
    /// [`Firmware::UefiSecureBootTpm`].
    pub tpm_socket: Option<PathBuf>,
    /// A host directory shown read-only as a removable USB FAT volume with
    /// this label: the answer file of a Windows template build.
    pub setup_volume: Option<(PathBuf, String)>,
    /// VNC socket of the VM's display (ADR-0013). Only for
    /// [`Display::Vga`].
    pub vnc_socket: Option<PathBuf>,
}

impl VmResources {
    /// Resources with only a serial log; everything else absent.
    pub fn new(serial_log: PathBuf) -> Self {
        VmResources {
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
            vnc_socket: None,
            setup_volume: None,
        }
    }
}

fn describe(errors: &Validation) -> String {
    errors
        .errors
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("; ")
}

/// Builds the launch spec for `config` on `host`. Fails if the configuration
/// or the host check reports an error, or if `resources` do not match the
/// configured firmware. Warnings are not reported here; callers show them
/// from [`VmConfig::validate`] and [`VmConfig::check_host`].
pub fn launch_spec_for(
    config: &VmConfig,
    host: &HostSupport,
    resources: VmResources,
) -> Result<LaunchSpec, String> {
    let mut checks = config.validate();
    checks.merge(config.check_host(host));
    if !checks.is_ok() {
        return Err(format!(
            "VM {:?} cannot start: {}",
            config.name,
            describe(&checks)
        ));
    }

    let secure = resources.uefi.as_ref().map(|u| u.secure_boot);
    match (config.firmware, secure, resources.tpm_socket.is_some()) {
        (Firmware::Bios, None, false)
        | (Firmware::Uefi, Some(false), false)
        | (Firmware::UefiSecureBootTpm, Some(true), true) => {}
        (firmware, secure, tpm) => {
            return Err(format!(
                "resources do not match firmware {firmware:?}: uefi={}, tpm socket={tpm}",
                match secure {
                    None => "none",
                    Some(false) => "non-secure",
                    Some(true) => "secure-boot",
                }
            ));
        }
    }

    let mut spec = LaunchSpec::new(
        &config.name,
        host.accelerator,
        config.memory_mib,
        config.vcpus,
        resources.serial_log,
    );
    spec.append_serial = resources.append_serial;
    spec.qmp_socket = resources.qmp_socket;
    spec.qga_socket = resources.qga_socket;
    spec.shell_socket = resources.shell_socket;
    spec.ssh_forward_port = resources.ssh_forward_port;
    spec.restrict_network = resources.restrict_network;
    spec.test_nic = resources.test_nic;
    spec.uefi = resources.uefi;
    spec.tpm_socket = resources.tpm_socket;
    if let Some(disk) = &config.system_disk {
        spec.system_disk = Some(disk.path.clone());
        spec.disk_bus = disk.bus;
    }
    spec.cdroms = config.cdroms.clone();
    spec.boot_from_cdrom = config.boot == BootDevice::Cdrom;
    spec.nic_model = match config.network {
        Network::None => None,
        Network::Nat { nic } => Some(nic),
    };
    spec.vga = config.display == Display::Vga;
    spec.vnc_socket = resources.vnc_socket;
    spec.hyperv = config.hyperv_enlightenments;
    // A guest's cloud-init seed is a host directory shown read-only as a FAT
    // volume (`vvfat`), so no image tool is needed on either host.
    if let Some(dir) = config.guest.as_ref().and_then(|g| g.seed_dir.as_ref()) {
        spec.seed = Some(SeedMedia::FatDir {
            dir: dir.clone(),
            label: CLOUD_INIT_LABEL.to_owned(),
        });
        spec.seed_bus = SeedBus::Virtio;
    }
    // Windows Setup reads its answer file from removable media and has no
    // virtio driver, so the setup folder is a USB volume.
    if let Some((dir, label)) = resources.setup_volume {
        if spec.seed.is_some() {
            return Err("a VM cannot have a cloud-init seed and a setup volume".to_owned());
        }
        spec.seed = Some(SeedMedia::FatDir { dir, label });
        spec.seed_bus = SeedBus::UsbRemovable;
    }
    Ok(spec)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch::build_args;
    use avm_domain::{
        Accelerator, DiskBus, DiskConfig, GuestOs, HostOs, NicModel, WIN11_UNSUPPORTED_LABEL,
    };

    fn abs(name: &str) -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(format!(r"C:\vms\{name}"))
        } else {
            PathBuf::from(format!("/vms/{name}"))
        }
    }

    fn with_disk(mut c: VmConfig) -> VmConfig {
        c.system_disk = Some(DiskConfig {
            path: abs(&format!("{}.qcow2", c.name)),
            bus: VmConfig::default_disk_bus(c.guest_os),
        });
        c
    }

    fn uefi(secure_boot: bool) -> UefiLaunch {
        UefiLaunch {
            code: abs("code.fd"),
            code_format: "raw".into(),
            vars: abs("vars.fd"),
            vars_format: "raw".into(),
            secure_boot,
        }
    }

    fn linux_host() -> HostSupport {
        HostSupport::from_platform(HostOs::Linux, Accelerator::Kvm, true)
    }

    fn windows_host() -> HostSupport {
        HostSupport::from_platform(HostOs::Windows, Accelerator::Whpx, true)
    }

    fn values_after<'a>(args: &'a [String], flag: &str) -> Vec<&'a str> {
        args.windows(2)
            .filter(|w| w[0] == flag)
            .map(|w| w[1].as_str())
            .collect()
    }

    #[test]
    fn guest_seed_becomes_a_read_only_cidata_volume() {
        let mut config = with_disk(VmConfig::with_defaults("debian", GuestOs::Linux));
        config.guest = Some(avm_domain::GuestConfig {
            profile: avm_domain::GuestProfile::Linux,
            user: "avm".into(),
            seed_dir: Some(abs("seed")),
            agentless: false,
        });
        config.firmware = avm_domain::Firmware::Bios;
        let spec = launch_spec_for(&config, &linux_host(), VmResources::new(abs("s.log"))).unwrap();
        assert_eq!(
            spec.seed,
            Some(SeedMedia::FatDir {
                dir: abs("seed"),
                label: "cidata".into()
            })
        );
        let args = build_args(&spec).unwrap();
        let blockdev = values_after(&args, "-blockdev");
        assert_eq!(blockdev.len(), 1);
        assert!(blockdev[0].starts_with("driver=vvfat,node-name=seed0,"));
        assert!(blockdev[0].ends_with(",label=cidata,read-only=on"));
        assert!(values_after(&args, "-device").contains(&"virtio-blk-pci,drive=seed0"));

        // Without a seed directory, nothing is attached.
        config.guest.as_mut().unwrap().seed_dir = None;
        let spec = launch_spec_for(&config, &linux_host(), VmResources::new(abs("s.log"))).unwrap();
        assert_eq!(spec.seed, None);
    }

    #[test]
    fn linux_guest_on_kvm() {
        let config = with_disk(VmConfig::with_defaults("debian", GuestOs::Linux));
        let mut res = VmResources::new(abs("serial.log"));
        res.uefi = Some(uefi(false));
        let spec = launch_spec_for(&config, &linux_host(), res).unwrap();
        assert_eq!(spec.disk_bus, DiskBus::Virtio);
        assert!(!spec.vga && !spec.hyperv && !spec.boot_from_cdrom);

        let args = build_args(&spec).unwrap();
        assert_eq!(values_after(&args, "-machine"), ["q35"]);
        assert_eq!(values_after(&args, "-cpu"), ["host"]);
        assert_eq!(values_after(&args, "-m"), ["2048"]);
        assert_eq!(values_after(&args, "-smp"), ["2"]);
        assert_eq!(values_after(&args, "-netdev"), ["user,id=net0"]);
        assert!(values_after(&args, "-device").contains(&"virtio-net-pci,netdev=net0"));
        assert!(
            values_after(&args, "-device")
                .iter()
                .any(|d| d.starts_with("virtio-blk-pci,drive=disk0,bootindex=0"))
        );
        assert!(!args.iter().any(|a| a == "VGA"));
        assert!(!args.iter().any(|a| a == "-tpmdev"));
    }

    #[test]
    fn a_setup_volume_is_a_removable_usb_disk() {
        let mut config = with_disk(VmConfig::with_defaults("build", GuestOs::Windows11));
        config.firmware = Firmware::Uefi;
        let mut res = VmResources::new(abs("serial.log"));
        res.uefi = Some(uefi(false));
        res.setup_volume = Some((abs("setup"), "AVMSETUP".into()));
        let args = build_args(&launch_spec_for(&config, &windows_host(), res).unwrap()).unwrap();
        let devices = values_after(&args, "-device");
        assert!(devices.contains(&"usb-storage,bus=xhci0.0,drive=seed0,removable=on"));
        assert!(
            values_after(&args, "-blockdev")
                .iter()
                .any(|b| b.contains("driver=vvfat") && b.contains("label=AVMSETUP"))
        );

        // Never together with a cloud-init seed: there is one seed slot.
        config.guest = Some(avm_domain::GuestConfig {
            profile: avm_domain::GuestProfile::Windows,
            user: "avm".into(),
            seed_dir: Some(abs("seed")),
            agentless: false,
        });
        let mut res = VmResources::new(abs("serial.log"));
        res.uefi = Some(uefi(false));
        res.setup_volume = Some((abs("setup"), "AVMSETUP".into()));
        assert!(launch_spec_for(&config, &windows_host(), res).is_err());
    }

    #[test]
    fn windows11_full_profile_on_linux() {
        let config = with_disk(VmConfig::with_defaults("win11", GuestOs::Windows11));
        let mut res = VmResources::new(abs("serial.log"));
        res.uefi = Some(uefi(true));
        res.tpm_socket = Some(abs("tpm.sock"));
        let args = build_args(&launch_spec_for(&config, &linux_host(), res).unwrap()).unwrap();
        assert_eq!(values_after(&args, "-machine"), ["q35,smm=on"]);
        assert_eq!(
            values_after(&args, "-cpu"),
            ["host,hv_relaxed,hv_vapic,hv_spinlocks=0x1fff,hv_time"]
        );
        assert!(values_after(&args, "-device").contains(&"e1000e,netdev=net0"));
        let devices = values_after(&args, "-device");
        assert!(devices.contains(&"tpm-crb,tpmdev=tpm0"));
        assert!(devices.contains(&"VGA"));
        assert!(devices.iter().any(|d| d.starts_with("ide-hd,drive=disk0")));
    }

    #[test]
    fn windows11_full_profile_is_refused_on_windows_hosts() {
        let config = with_disk(VmConfig::with_defaults("win11", GuestOs::Windows11));
        let mut res = VmResources::new(abs("serial.log"));
        res.uefi = Some(uefi(true));
        res.tpm_socket = Some(abs("tpm.sock"));
        let err = launch_spec_for(&config, &windows_host(), res).unwrap_err();
        assert!(
            err.contains("SMM") && err.contains("no TPM backend"),
            "{err}"
        );
    }

    #[test]
    fn windows11_without_tpm_on_whpx() {
        let mut config = with_disk(VmConfig::with_defaults("win11", GuestOs::Windows11));
        config.firmware = Firmware::Uefi;
        assert_eq!(
            config.validate().warnings[0].message,
            WIN11_UNSUPPORTED_LABEL
        );
        let mut res = VmResources::new(abs("serial.log"));
        res.uefi = Some(uefi(false));
        let args = build_args(&launch_spec_for(&config, &windows_host(), res).unwrap()).unwrap();
        assert_eq!(values_after(&args, "-machine"), ["q35"]);
        assert!(values_after(&args, "-cpu")[0].starts_with("max,-vmx,hv_relaxed"));
        assert!(!args.iter().any(|a| a == "-tpmdev"));
    }

    #[test]
    fn resources_must_match_the_firmware() {
        let linux = with_disk(VmConfig::with_defaults("debian", GuestOs::Linux));
        let cases: [(Option<UefiLaunch>, Option<PathBuf>); 4] = [
            (None, None),                        // UEFI firmware missing
            (Some(uefi(true)), None),            // Secure Boot build for a non-secure VM
            (Some(uefi(false)), Some(abs("t"))), // TPM socket without the TPM profile
            (Some(uefi(true)), Some(abs("t"))),  // full profile resources
        ];
        for (uefi_res, tpm) in cases {
            let mut res = VmResources::new(abs("serial.log"));
            res.uefi = uefi_res;
            res.tpm_socket = tpm;
            let err = launch_spec_for(&linux, &linux_host(), res).unwrap_err();
            assert!(err.contains("resources do not match firmware"), "{err}");
        }

        let mut bios = linux.clone();
        bios.firmware = Firmware::Bios;
        let mut res = VmResources::new(abs("serial.log"));
        res.uefi = Some(uefi(false));
        assert!(launch_spec_for(&bios, &linux_host(), res).is_err());
        assert!(launch_spec_for(&bios, &linux_host(), VmResources::new(abs("serial.log"))).is_ok());
    }

    #[test]
    fn invalid_configs_never_reach_qemu() {
        let mut config = with_disk(VmConfig::with_defaults("x", GuestOs::Linux));
        config.name = "bad,name=x".into();
        config.firmware = Firmware::Bios;
        let err =
            launch_spec_for(&config, &linux_host(), VmResources::new(abs("s.log"))).unwrap_err();
        assert!(err.contains("name:"), "{err}");
    }

    #[test]
    fn live_iso_without_network() {
        let mut config = VmConfig::with_defaults("live", GuestOs::Other);
        config.cdroms = vec![abs("live.iso")];
        config.boot = BootDevice::Cdrom;
        config.network = Network::None;
        let spec = launch_spec_for(&config, &linux_host(), VmResources::new(abs("s.log"))).unwrap();
        assert!(spec.boot_from_cdrom);
        let args = build_args(&spec).unwrap();
        assert_eq!(values_after(&args, "-nic"), ["none"]);
        assert!(
            values_after(&args, "-device")
                .iter()
                .any(|d| d.starts_with("ide-cd,drive=cd0") && d.ends_with("bootindex=0"))
        );
        assert!(!args.iter().any(|a| a.contains("disk0")));
    }

    #[test]
    fn ssh_forward_needs_a_network() {
        let mut spec = LaunchSpec::new("x", Accelerator::Kvm, 512, 1, abs("s.log"));
        spec.nic_model = None;
        spec.ssh_forward_port = Some(2222);
        assert!(build_args(&spec).unwrap_err().contains("network card"));
        spec.nic_model = Some(NicModel::VirtioNet);
        assert_eq!(
            values_after(&build_args(&spec).unwrap(), "-netdev"),
            ["user,id=net0,hostfwd=tcp:127.0.0.1:2222-:22"]
        );
    }
}
