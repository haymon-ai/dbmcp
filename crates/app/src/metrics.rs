//! [`Metrics`]: the call observer feeding `dbmcp-telemetry`.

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
