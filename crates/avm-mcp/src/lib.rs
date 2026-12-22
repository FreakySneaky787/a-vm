// SPDX-License-Identifier: Apache-2.0

//! A-VM's MCP server (ADR-0026): newline-delimited JSON-RPC on stdin and
//! stdout, tools only. Every tool is one or a few `avmd` calls made as
//! `ClientKind::Mcp`; this crate holds no VM or test logic.
//!
//! Two protocol eras are served (ADR-0026):
//! - MCP 2026-07-28: stateless. Every request names its protocol version
//!   and the client's capabilities in `_meta`; `server/discover` describes
//!   the server; results carry `resultType` and `serverInfo`.
//! - MCP 2025-11-25 and 2025-06-18: the client opens with `initialize`,
//!   which selects these semantics for the rest of the process.

pub mod avmd;
pub mod protocol;
mod schema;
pub mod server;
pub mod setup;
pub mod tools;

pub use avmd::{Avmd, AvmdError, AvmdLink, SideCall};
pub use server::{Detached, Server, Session, serve};
