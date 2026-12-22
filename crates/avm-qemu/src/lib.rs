// SPDX-License-Identifier: Apache-2.0

//! QEMU backend adapter.
//!
//! All QEMU-specific knowledge (binary names, version output, accelerator
//! listing) stays in this crate. Processes are always started with structured
//! argument vectors, never through a shell.

pub mod accel;
pub mod firmware;
pub mod image;
pub mod install;
pub mod ipc;
#[cfg(windows)]
pub mod job;
pub mod launch;
pub mod manifest;
mod process;
pub mod qmp;
pub mod runtime;
pub mod select;
pub mod tpm;
pub mod version;
pub mod vmspec;

pub use qmp::{QmpClient, QmpError, QmpEvent, connect_local};

pub use firmware::{UefiFirmware, descriptor_dirs, find_uefi_firmware, firmware_for};
pub use image::{
    ImageInfo, convert_to_qcow2, create_disk, create_overlay, create_overlay_sized, create_qcow2,
    image_info, parse_image_info, qcow2_virtual_size, resize_qcow2, sha512_file,
};
// Device enums live in the domain model (VmConfig); re-exported for callers.
pub use avm_domain::{DiskBus, NicModel};
pub use launch::{
    LaunchSpec, QemuProcess, SeedBus, SeedMedia, UefiLaunch, build_args, escape_option_value,
    guest_reboot_exits,
};
pub use manifest::{
    RuntimeEntry, RuntimeManifest, RuntimeProvenance, check_version, code_set_digest,
    host_platform, verify_install, verify_runtime,
};
pub use tpm::SwtpmProcess;
pub use vmspec::{VmResources, launch_spec_for};

pub use accel::{
    AcceleratorError, detect_accelerator, list_qemu_accelerators, parse_accel_help, probe_host,
    probe_kvm_device,
};
pub use runtime::{QemuRuntime, RuntimeError, RuntimeSource, executable_name, resolve_runtime};
pub use select::{
    RUNTIME_MANIFEST_JSON, RuntimeCache, RuntimeCandidate, RuntimeCheck, RuntimeInfo,
    RuntimeSearch, discover_runtimes, find_in_path, locate_runtime, managed_entry,
    resolve_verified_runtime, same_dir,
};
pub use version::{MIN_QEMU_VERSION, QemuVersion};
