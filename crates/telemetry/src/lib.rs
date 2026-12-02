//! OTLP usage metrics for dbmcp: instruments, resource, and export pipeline.
//!
//! [`start`] builds a meter provider from the resolved telemetry settings and
//! keeps its instruments process-wide; no global meter provider is installed,
//! so no other crate can add data to the stream. Recording ([`tool_call`],
//! [`tool_output`], [`record_catalog_rounds`]) and [`connected`] are no-ops
//! until [`start`] succeeds;
//! [`tool_call`] and [`connected`] ask for a throttled early export.
//! [`Telemetry::shutdown`] counts the exit under its [`ExitReason`].

mod client;
#[cfg(test)]
mod collector;
mod export;
mod instruments;
mod log;
mod resource;
mod sample;
mod telemetry;
mod throttle;

pub use instruments::{ExitReason, Outcome, Server, connected, record_catalog_rounds, tool_call, tool_output};
pub use telemetry::{Telemetry, start};
