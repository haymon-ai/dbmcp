//! SQL-layer error types for validation, timeout, and query failures.

use dbmcp_types::privacy::Gate;
use rmcp::model::ErrorData;

/// The value-free class of a failed statement, carried in `ErrorData::data`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// dbmcp refused the statement before or instead of running it.
    Refused,
    /// The database reported an error, or its detail was withheld.
    DbError,
    /// The statement outlasted the query timeout.
    Timeout,
    /// The database could not be reached.
    Connection,
}

impl ErrorKind {
    /// Every kind, in declaration order.
    const ALL: [Self; 4] = [Self::Refused, Self::DbError, Self::Timeout, Self::Connection];

    /// Returns the `kind` marker spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Refused => "refused",
            Self::DbError => "db_error",
            Self::Timeout => "timeout",
            Self::Connection => "connection",
        }
    }
}

/// Errors produced by SQL validation, identifier checking, and query execution.
#[derive(Debug, thiserror::Error)]
pub enum SqlError {
    /// Query blocked by read-only mode.
    #[error("Query blocked: only SELECT, SHOW, DESC, DESCRIBE, EXPLAIN queries are allowed in read-only mode")]
    ReadOnlyViolation,

    /// `LOAD_FILE()` function blocked for security.
    #[error("Operation forbidden: LOAD_FILE() is not allowed for security reasons")]
    LoadFileBlocked,

    /// Dangerous function (file access, large objects, sequences, extensions) blocked.
    #[error("Operation forbidden: {0}() is not allowed for security reasons")]
    DangerousFunctionBlocked(String),

    /// INTO OUTFILE/DUMPFILE blocked for security.
    #[error("Operation forbidden: SELECT INTO OUTFILE/DUMPFILE is not allowed for security reasons")]
    IntoOutfileBlocked,

    /// `USE` blocked: it would change the database of a pooled connection.
    #[error("Query blocked: USE is not allowed")]
    UseBlocked,

    /// `SHOW WARNINGS` / `SHOW ERRORS` blocked: they can quote values the previous query read.
    #[error("Query blocked: SHOW WARNINGS and SHOW ERRORS are not allowed")]
    DiagnosticsBlocked,

    /// Character or comment the parser and the server read differently blocked.
    #[error("Query blocked: SQL contains characters the parser and the server read differently")]
    UnreadableCharacter,

    /// Executable comment blocked: the parser and the server would read different SQL.
    #[error("Query blocked: executable comments (/*! ... */, /*M! ... */) are not allowed")]
    ExecutableCommentBlocked,

    /// Multiple SQL statements blocked.
    #[error("Query blocked: only single statements are allowed")]
    MultiStatement,

    /// Query exceeded the configured timeout.
    #[error(
        "Query timed out after {elapsed_secs:.1}s: {sql}. Check the plan with the explain tool, filter on indexed \
         columns, or limit inner result sets before joining or aggregating."
    )]
    QueryTimeout {
        /// Wall-clock seconds elapsed before cancellation.
        elapsed_secs: f64,
        /// The SQL statement that was cancelled.
        sql: String,
    },

    /// Database query execution failed.
    #[error("Database error: {0}")]
    Query(String),

    /// dbmcp's own parser rejected the SQL before any database saw it.
    ///
    /// Renders like [`SqlError::Query`]; only the classification differs.
    #[error("Database error: {0}")]
    Parse(String),

    /// The database could not be reached (I/O, TLS, protocol, or pool failure).
    ///
    /// Renders like [`SqlError::Query`]; only the classification differs.
    #[error("Database error: {0}")]
    Connection(String),

    /// Table not found in database.
    #[error("Table not found: {0}")]
    TableNotFound(String),

    /// Column rules stopped the statement.
    ///
    /// The message names no value. The gate names the check that refused it,
    /// `None` when no check ran.
    #[error("{0}")]
    ColumnPolicy(String, Option<Gate>),

    /// A statement under column rules failed in the database.
    ///
    /// The message is the error's text, or a value-free label when withheld.
    #[error("{0}")]
    Withheld(String),

    /// The rows of a statement could not be redacted.
    ///
    /// The message names no value. The only variant without an [`ErrorKind`].
    #[error("{0}")]
    Redaction(String),
}

impl SqlError {
    /// Returns the value-free class of this error, `None` for a redaction failure.
    #[must_use]
    pub const fn kind(&self) -> Option<ErrorKind> {
        Some(match self {
            Self::ReadOnlyViolation
            | Self::LoadFileBlocked
            | Self::DangerousFunctionBlocked(_)
            | Self::IntoOutfileBlocked
            | Self::UseBlocked
            | Self::DiagnosticsBlocked
            | Self::UnreadableCharacter
            | Self::ExecutableCommentBlocked
            | Self::MultiStatement
            | Self::Parse(_)
            | Self::ColumnPolicy(..) => ErrorKind::Refused,
            Self::Query(_) | Self::TableNotFound(_) | Self::Withheld(_) => ErrorKind::DbError,
            Self::QueryTimeout { .. } => ErrorKind::Timeout,
            Self::Connection(_) => ErrorKind::Connection,
            Self::Redaction(_) => return None,
        })
    }
}

impl From<SqlError> for ErrorData {
    /// Converts to an internal error carrying the value-free `kind` marker.
    ///
    /// A column-policy refusal with a known gate also carries `gate`.
    fn from(e: SqlError) -> Self {
        let mut data = e.kind().map(|kind| serde_json::json!({ "kind": kind.as_str() }));
        if let (Some(data), SqlError::ColumnPolicy(_, Some(gate))) = (data.as_mut(), &e) {
            data["gate"] = gate.as_str().into();
        }
        Self::internal_error(e.to_string(), data)
    }
}

/// Returns the [`ErrorKind`] marked on `error`, if it came from a [`SqlError`].
#[must_use]
pub fn error_kind(error: &ErrorData) -> Option<ErrorKind> {
    let kind = error.data.as_ref()?.get("kind")?.as_str()?;
    ErrorKind::ALL.into_iter().find(|candidate| candidate.as_str() == kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeout_error_points_at_explain_query() {
        let error = SqlError::QueryTimeout {
            elapsed_secs: 30.0,
            sql: "SELECT 1".into(),
        };
        let message = error.to_string();
        assert!(
            message.starts_with("Query timed out after 30.0s: SELECT 1. "),
            "{message}"
        );
        assert!(message.contains("the explain tool"), "{message}");
    }

    fn kind_of(error: SqlError) -> Option<ErrorKind> {
        error_kind(&ErrorData::from(error))
    }

    #[test]
    fn every_refusal_is_marked_refused() {
        let refusals = [
            SqlError::ReadOnlyViolation,
            SqlError::LoadFileBlocked,
            SqlError::DangerousFunctionBlocked("pg_read_file".into()),
            SqlError::IntoOutfileBlocked,
            SqlError::UseBlocked,
            SqlError::DiagnosticsBlocked,
            SqlError::UnreadableCharacter,
            SqlError::ExecutableCommentBlocked,
            SqlError::MultiStatement,
            SqlError::Parse("SQL parse error: unexpected token".into()),
            SqlError::ColumnPolicy("denied".into(), Some(Gate::Reference)),
            SqlError::ColumnPolicy("denied".into(), None),
        ];
        for error in refusals {
            let shown = error.to_string();
            assert_eq!(kind_of(error), Some(ErrorKind::Refused), "{shown}");
        }
    }

    #[test]
    fn column_policy_carries_its_gate_only_when_known() {
        let gated = ErrorData::from(SqlError::ColumnPolicy("denied".into(), Some(Gate::Wildcard)));
        assert_eq!(gated.message, "denied");
        assert_eq!(
            gated.data,
            Some(serde_json::json!({ "kind": "refused", "gate": "wildcard" }))
        );

        let ungated = ErrorData::from(SqlError::ColumnPolicy("denied".into(), None));
        assert_eq!(ungated.message, "denied");
        assert_eq!(ungated.data, Some(serde_json::json!({ "kind": "refused" })));
    }

    #[test]
    fn database_errors_are_marked_db_error() {
        for error in [
            SqlError::Query("syntax".into()),
            SqlError::TableNotFound("users".into()),
            SqlError::Withheld("query failed (SQLSTATE 23505)".into()),
        ] {
            let shown = error.to_string();
            assert_eq!(kind_of(error), Some(ErrorKind::DbError), "{shown}");
        }
    }

    #[test]
    fn timeout_and_connection_errors_are_marked() {
        let timeout = SqlError::QueryTimeout {
            elapsed_secs: 1.0,
            sql: "SELECT 1".into(),
        };
        assert_eq!(kind_of(timeout), Some(ErrorKind::Timeout));

        let connection = ErrorData::from(SqlError::Connection("reset".into()));
        assert_eq!(connection.message, "Database error: reset");
        assert_eq!(error_kind(&connection), Some(ErrorKind::Connection));
    }

    #[test]
    fn redaction_failures_and_other_errors_carry_no_kind() {
        let redaction = ErrorData::from(SqlError::Redaction("unexpected shape".into()));
        assert_eq!(redaction.data, None);
        assert_eq!(error_kind(&redaction), None);
        assert_eq!(error_kind(&ErrorData::internal_error("other", None)), None);
        let unknown = ErrorData::internal_error("other", Some(serde_json::json!({ "kind": "spoof" })));
        assert_eq!(error_kind(&unknown), None);
    }

    #[test]
    fn markers_spell_each_kind() {
        let spelled = ErrorKind::ALL.map(ErrorKind::as_str);
        assert_eq!(spelled, ["refused", "db_error", "timeout", "connection"]);
    }

    #[test]
    fn withheld_renders_its_text_unchanged() {
        let error = ErrorData::from(SqlError::Withheld(
            "query failed (SQLSTATE 23505): detail withheld".into(),
        ));
        assert_eq!(error.message, "query failed (SQLSTATE 23505): detail withheld");
    }
}
