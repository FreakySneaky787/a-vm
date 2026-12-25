// SPDX-License-Identifier: Apache-2.0

//! Domain types shared by all A-VM components.
//!
//! This crate is free of I/O except for reading compile-time host
//! identifiers. Anything that touches processes, devices or files lives in
//! backend crates such as `avm-qemu`.

pub mod accel;
pub mod encoding;
pub mod host;
pub mod host_resources;
pub mod lifecycle;
pub mod png;
pub mod report;
pub mod run;
pub mod testnet;
pub mod units;
pub mod vm;

pub use accel::{
    Accelerator, AcceleratorReport, AcceleratorSelectionError, HostProbe, select_accelerator,
};
pub use host::{HostArch, HostError, HostInfo, HostOs};
pub use lifecycle::{ClientKind, LifecycleOp, VmState};
pub use run::{RunMode, RunState, StepResult, TargetState};
pub use units::{format_size, parse_size};
pub use vm::{
    BootDevice, ConfigIssue, ConfigParseError, DiskBus, DiskConfig, Display, Firmware,
    GuestAgentSource, GuestConfig, GuestOs, GuestProfile, HostSupport, KernelEdit, LiveIso,
    MAX_READY_TEXT_CHARS, Network, NicModel, Validation, VmConfig, WIN11_UNSUPPORTED_LABEL,
};
