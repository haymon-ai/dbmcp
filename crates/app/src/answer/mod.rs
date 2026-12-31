//! Reports a failed start on stderr and, under stdio, to the waiting MCP client.

mod report;
mod respond;
mod send;

pub use send::refuse;
pub(crate) use send::{Answer, Stage, report_early};
