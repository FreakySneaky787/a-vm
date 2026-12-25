// SPDX-License-Identifier: Apache-2.0

//! VM supervision (Phase 1 slice 5, ADR-0016).
//!
//! - [`Backend`] and [`Machine`] are the virtualization backend interface
//!   (`ARCHITECTURE.md` §2.5), shaped by what the supervisor needs.
//!   [`QemuBackend`] is the only implementation; all QEMU details stay
//!   behind it and in `avm-qemu`.
//! - [`supervisor`] runs one thread per running VM. The thread owns the
//!   machine, applies client requests, turns backend events into
//!   [`VmState`](avm_domain::VmState) changes and reports each change to a
//!   [`Sink`].

pub mod bootkeys;
pub mod bootmenu;
pub mod keytext;
mod machine;
mod qemu;
pub mod serialline;
pub mod supervisor;
pub mod switch;

pub use machine::{
    Backend, InputEvent, LaunchRequest, LogFile, Machine, MachineEvent, POINTER_MAX, SetupVolume,
};
pub use qemu::{QemuBackend, vnc_socket};
pub use supervisor::{Command, Reply, Sink, Update};
