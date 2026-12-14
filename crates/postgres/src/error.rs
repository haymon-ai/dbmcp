//! The error a tool call returns, and its MCP wire form.

use dbmcp_policy::{EnforceError, RedactionError, RuleBlocked};
use dbmcp_server::marked_error;
use dbmcp_sql::{ErrorKind, SqlError};
use rmcp::model::ErrorData;

/// Error a tool call returns: a failed or rule-blocked statement, failed redaction, or an MCP-level error.
#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    /// The statement failed or was refused.
    #[error(transparent)]
    Sql(#[from] SqlError),
    /// Column rules blocked the statement.
    #[error(transparent)]
    RuleBlocked(#[from] RuleBlocked),
    /// The statement ran, but its rows could not be redacted.
    #[error(transparent)]
    Redaction(#[from] RedactionError),
    /// An error already in wire form, such as a rejected parameter.
    #[error("{}", .0.message)]
    Mcp(#[from] ErrorData),
}

impl From<EnforceError> for ToolError {
    /// Keeps a failed statement, a rule-blocked one and a failed redaction apart.
    fn from(error: EnforceError) -> Self {
        match error {
            EnforceError::Sql(error) => Self::Sql(error),
            EnforceError::RuleBlocked(error) => Self::RuleBlocked(error),
            EnforceError::Redaction(error) => Self::Redaction(error),
        }
    }
}

impl From<ToolError> for ErrorData {
    /// Converts to the wire error, marking a statement's value-free `kind` and `gate`.
    fn from(error: ToolError) -> Self {
        match error {
            ToolError::Mcp(error) => error,
            ToolError::RuleBlocked(error) => marked_error(
                error.to_string(),
                Some(ErrorKind::Refused.as_str()),
                Some(error.gate().as_str()),
            ),
            ToolError::Redaction(error) => marked_error(error.to_string(), None, None),
            ToolError::Sql(error) => marked_error(error.to_string(), Some(error.kind().as_str()), None),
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
