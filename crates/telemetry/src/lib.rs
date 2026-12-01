//! OTLP usage metrics for dbmcp: instruments, resource, and export pipeline.
//!
//! [`start`] builds a meter provider from the resolved telemetry settings and
//! keeps its instruments process-wide; no global meter provider is installed,
//! so no other crate can add data to the stream. Recording ([`tool_call`])
//! and [`connected`] are no-ops until [`start`] succeeds; both ask for an
//! early export, at most one per window: 30 seconds after the first,
//! doubling with each export up to the export interval.

mod client;
#[cfg(test)]
mod collector;
mod instruments;
mod log;
mod resource;
mod sample;
mod telemetry;
mod throttle;

pub use instruments::{Outcome, Server, connected, tool_call};
pub use telemetry::{Telemetry, start};
