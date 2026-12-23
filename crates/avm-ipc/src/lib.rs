// SPDX-License-Identifier: Apache-2.0

//! IPC between A-VM clients (`avm`, later the desktop app and `avm-mcp`) and
//! the local controller `avmd` (ADR-0011, ADR-0014).
//!
//! - JSON-RPC 2.0, one UTF-8 JSON message per line, at most
//!   [`protocol::MAX_MESSAGE_BYTES`] bytes.
//! - One AF_UNIX socket per user in a user-only runtime directory
//!   ([`RunDir`]). Windows uses `socket2`, because Rust `std` has no Windows
//!   AF_UNIX type (ADR-0008).
//! - The first request must be `handshake` with the protocol version, the
//!   client kind and the instance token that `avmd` writes to a user-only
//!   file at startup.
//! - Connections are served by blocking threads, one per client: tokio has
//!   no AF_UNIX support on Windows (ADR-0014).

pub mod client;
pub mod framing;
#[cfg(windows)]
mod inherit;
pub mod protocol;
pub mod report;
pub mod rundir;
pub mod server;
pub mod token;
pub mod transport;

pub use client::{
    Client, ClientError, ClientIdentity, StartOptions, call_timeout, connect_or_start,
    release_order,
};
pub use protocol::{
    AgentInfo, HandshakeParams, HandshakeResult, Notification, Request, Response, RpcError,
};
pub use rundir::RunDir;
pub use server::{Handler, Notifier, Session};
pub use token::Token;
