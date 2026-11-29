//! OTLP usage metrics for dbmcp: instruments, resource, and export pipeline.
//!
//! [`start`] builds a meter provider from the resolved telemetry settings and
//! keeps its instruments process-wide; no global meter provider is installed,
//! so no other crate can add data to the stream. Recording ([`tool_call`])
//! is a no-op until [`start`] succeeds.

mod client;
#[cfg(test)]
mod collector;
mod instruments;
mod log;
mod pipeline;
mod resource;
mod telemetry;

pub use instruments::{Outcome, Server, tool_call};
pub use telemetry::{Telemetry, start};
