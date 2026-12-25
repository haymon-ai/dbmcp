//! Reports a failed start on stderr and, under stdio, to the waiting MCP client.

mod report;
mod respond;
mod send;

pub(crate) use send::{Answer, Answered, report_early};
