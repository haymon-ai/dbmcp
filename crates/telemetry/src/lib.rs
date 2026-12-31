//! OTLP usage metrics for dbmcp: instruments, resource, and export pipeline.
//!
//! [`start`] builds a meter provider from the resolved telemetry settings and
//! keeps its instruments process-wide; no global meter provider is installed,
//! so no other crate can add data to the stream. Every recording function is a
//! no-op until [`start`] succeeds; [`tool_call`] and [`connected`] ask for a
//! throttled early export. The caller counts the start with [`started`], once
//! it knows its sources.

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

pub use instruments::{
    ExitReason, ReloadError, Server, ToolCall, connected, record_catalog_rounds, record_refusal, record_reload,
    tool_call, tool_output,
};
pub use telemetry::{Telemetry, start, started};
