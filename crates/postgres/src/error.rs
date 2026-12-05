//! The error a tool call returns, and its MCP wire form.

use dbmcp_sql::SqlError;
use rmcp::model::ErrorData;
use serde_json::json;

/// Error a tool call returns: a failed statement or a rejected parameter.
#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    /// The statement failed or was refused.
    #[error(transparent)]
    Sql(#[from] SqlError),
    /// A parameter was rejected before any SQL ran.
    #[error("{}", .0.message)]
    Params(#[from] ErrorData),
}

impl From<ToolError> for ErrorData {
    /// Converts to the wire error, marking a statement's value-free `kind` and `gate`.
    fn from(error: ToolError) -> Self {
        match error {
            ToolError::Params(error) => error,
            ToolError::Sql(error) => {
                let data = error.kind().map(|kind| match error.gate() {
                    Some(gate) => json!({ "kind": kind.as_str(), "gate": gate.as_str() }),
                    None => json!({ "kind": kind.as_str() }),
                });
                Self::internal_error(error.to_string(), data)
            }
        }
    }
}

#[cfg(test)]
mod tests {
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
        let error = wire(SqlError::ColumnPolicy("denied".into(), Some(Gate::Wildcard)));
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
        let error = wire(SqlError::Redaction("unexpected shape".into()));
        assert_eq!(error.code, ErrorCode::INTERNAL_ERROR);
        assert_eq!(error.message, "unexpected shape");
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
