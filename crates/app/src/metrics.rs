//! [`Metrics`]: the call observer that feeds `dbmcp-telemetry`.
//!
//! [`lifecycle`](crate::lifecycle) installs it on the server, so `dbmcp-mcp`
//! needs no telemetry dependency. Every routed call is counted and timed; a
//! successful one also records its result's chars, and a refused one whose
//! error names a column-rule gate counts that refusal by gate.

use dbmcp_mcp::{CallObserver, CallRecord};

/// Records every tool call and client handshake in `dbmcp-telemetry`.
pub(crate) struct Metrics;

impl CallObserver for Metrics {
    fn on_call(&self, record: &CallRecord<'_>) {
        let tool = record.tool;
        if let Some(gate) = record.gate {
            dbmcp_telemetry::record_refusal(tool.into(), gate);
        }
        if let Some(chars) = record.chars {
            dbmcp_telemetry::tool_output(tool.into(), chars, record.truncated);
        }
        dbmcp_telemetry::tool_call(
            tool.into(),
            record.outcome.error_type(),
            record.client,
            record.protocol,
            record.duration,
        );
    }

    fn on_initialized(&self) {
        dbmcp_telemetry::connected();
    }
}
