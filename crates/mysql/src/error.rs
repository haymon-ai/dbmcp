//! The error a tool call returns, and its MCP wire form.

use dbmcp_policy::{EnforceError, RedactionError, RuleBlocked};
use dbmcp_server::marked_error;
use dbmcp_sql::{ErrorKind, SqlError};
use dbmcp_types::privacy::Gate;
use rmcp::model::ErrorData;

/// Error a tool call returns: a failed or blocked statement or an MCP-level error.
#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    /// The statement failed or was refused, or its rows could not be redacted.
    #[error(transparent)]
    Statement(#[from] EnforceError),
    /// An error already in wire form, such as a rejected parameter.
    #[error("{}", .0.message)]
    Mcp(#[from] ErrorData),
}

impl From<SqlError> for ToolError {
    fn from(error: SqlError) -> Self {
        Self::Statement(error.into())
    }
}

impl From<RuleBlocked> for ToolError {
    fn from(error: RuleBlocked) -> Self {
        Self::Statement(error.into())
    }
}

impl From<RedactionError> for ToolError {
    fn from(error: RedactionError) -> Self {
        Self::Statement(error.into())
    }
}

impl From<ToolError> for ErrorData {
    /// Converts to the wire error, marking a statement's value-free `kind` and `gate`.
    fn from(error: ToolError) -> Self {
        match error {
            ToolError::Mcp(error) => error,
            ToolError::Statement(error) => marked_error(
                error.to_string(),
                error.kind().map(ErrorKind::as_str),
                error.gate().map(Gate::as_str),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use dbmcp_policy::{RedactionError, RuleBlocked};
    use dbmcp_sql::SqlError;
    use dbmcp_types::privacy::Gate;
    use rmcp::model::{ErrorCode, ErrorData};
    use serde_json::json;

    use super::ToolError;

    fn wire(error: impl Into<ToolError>) -> ErrorData {
        ErrorData::from(error.into())
    }

    #[test]
    fn a_gated_refusal_carries_kind_and_gate() {
        let error = wire(RuleBlocked::new("denied", Gate::Wildcard));
        assert_eq!(error.code, ErrorCode::INTERNAL_ERROR);
        assert_eq!(error.message, "denied");
        assert_eq!(error.data, Some(json!({ "kind": "refused", "gate": "wildcard" })));
    }

    #[test]
    fn an_ungated_error_carries_its_kind_only() {
        let error = wire(SqlError::Connection("reset".into()));
        assert_eq!(error.code, ErrorCode::INTERNAL_ERROR);
        assert_eq!(error.message, "Database error: reset");
        assert_eq!(error.data, Some(json!({ "kind": "connection" })));
    }

    #[test]
    fn a_redaction_failure_carries_no_data() {
        let error = wire(RedactionError::Internal("unexpected shape".into()));
        assert_eq!(error.code, ErrorCode::INTERNAL_ERROR);
        assert_eq!(error.message, "PII redaction internal failure: unexpected shape");
        assert_eq!(error.data, None);
    }

    #[test]
    fn a_rejected_parameter_passes_through_unchanged() {
        let params = ErrorData::invalid_params("timeout 11s exceeds the maximum of 10s", None);
        let error = ToolError::from(params.clone());
        assert_eq!(error.to_string(), "timeout 11s exceeds the maximum of 10s");
        assert_eq!(ErrorData::from(error), params);
    }
}
