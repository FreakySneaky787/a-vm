// SPDX-License-Identifier: Apache-2.0

//! The A-VM console bridge (Phase 1 slice 8, ADR-0013).
//!
//! QEMU serves VNC on an AF_UNIX socket in the VM's per-run directory, so no
//! TCP port exposes the guest display. `avmd` opens a [`bridge::Session`]
//! for a client that asked through the authenticated IPC connection: a
//! loopback listener on an ephemeral port, reachable only with a
//! single-use token, that serves a small viewer page with the pinned noVNC
//! library ([`novnc`]) and relays one WebSocket to the VNC socket.
//!
//! Plain blocking threads, like the rest of `avmd` (ADR-0014).

pub mod bridge;
pub mod http;
pub mod novnc;
pub mod websocket;

pub use bridge::{Session, SessionEnd, open_session, open_session_framed};
pub use novnc::{NOVNC_VERSION, NovncAssets, bundled_novnc_dir, default_novnc_dir, find_novnc_dir};
