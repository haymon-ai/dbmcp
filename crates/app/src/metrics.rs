//! [`Metrics`]: the call observer that feeds `dbmcp-telemetry`.
//!
//! [`lifecycle`](crate::lifecycle) installs it on the server, so `dbmcp-mcp`
//! needs no telemetry dependency. Every routed call is counted and timed; a
//! successful one also records its result's chars, and a refused one whose
//! error names a column-rule gate counts that refusal by gate.

use dbmcp_mcp::{CallObserver, CallRecord};
use dbmcp_telemetry::Outcome;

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
            counted(record.outcome),
            record.client,
            record.protocol,
            record.duration,
        );
    }

    fn on_initialized(&self) {
        dbmcp_telemetry::connected();
    }
}

/// The telemetry outcome a tool call counts as; a new variant fails to compile here.
const fn counted(outcome: dbmcp_mcp::Outcome) -> Outcome {
    use dbmcp_mcp::Outcome as Call;
    match outcome {
        Call::Ok => Outcome::Ok,
        Call::Refused => Outcome::Refused,
        Call::DbError => Outcome::DbError,
        Call::Timeout => Outcome::Timeout,
        Call::Connection => Outcome::Connection,
        Call::Invalid => Outcome::Invalid,
        Call::Cancelled => Outcome::Cancelled,
        Call::ToolError => Outcome::ToolError,
    }
}

#[cfg(test)]
mod tests {
    use dbmcp_mcp::Outcome as Call;

    use super::counted;

    #[test]
    fn every_call_outcome_counts_under_its_own_spelling() {
        for call in [
            Call::Ok,
            Call::Refused,
            Call::DbError,
            Call::Timeout,
            Call::Connection,
            Call::Invalid,
            Call::Cancelled,
            Call::ToolError,
        ] {
            assert_eq!(counted(call).error_type(), call.error_type(), "{call:?}");
        }
    }
}
