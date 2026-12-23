// SPDX-License-Identifier: Apache-2.0

//! The A-VM desktop application (Phase 5, ADR-0031): a thin client of
//! `avmd`. Every action the window takes is one `avmd` method, forwarded by
//! [`bridge::Bridge`]; nothing here orchestrates VMs or tests.

pub mod agents;
pub mod app;
pub mod bridge;
pub mod console;
pub mod events;
pub mod folders;
pub mod older;
pub mod report;
pub mod suites;
mod updates;
