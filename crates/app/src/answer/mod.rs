//! Reports a failed start on stderr and to the waiting MCP client.
//!
//! When startup fails before a transport runs, the client still waits for
//! its handshake. [`Answer`] decides, from the error and the config known
//! at the failure, what to write to stderr and whether to answer the
//! handshake; it never answers when stdin is a terminal or the transport
//! is HTTP. The message it sends is built in `report`, the replies in
//! `respond`.

mod report;
mod respond;
mod send;

pub(crate) use send::{Answer, report, report_early};
