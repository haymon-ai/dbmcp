//! Value-free SQL error types: [`SqlError`] and its [`ErrorKind`].

/// The value-free class of a failed statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// dbmcp refused the statement before or instead of running it.
    ///
    /// The message holds no database text; tool routing returns it unredacted.
    Refused,
    /// The database reported an error, or its detail was withheld.
    DbError,
    /// The statement outlasted the query timeout.
    Timeout,
    /// The database could not be reached.
    Connection,
}

impl ErrorKind {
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
    ReadonlyViolation,

    /// `LOAD_FILE()` function blocked for security.
    #[error("Operation forbidden: LOAD_FILE() is not allowed for security reasons")]
    LoadFileBlocked,

    /// Dangerous function (file access, large objects, sequences, extensions) blocked.
    ///
    /// Holds the function name from the caller's SQL.
    #[error("Operation forbidden: {0}() is not allowed for security reasons")]
    DangerousFunctionBlocked(String),

    /// Name after a dot that PostgreSQL may run as a function call (attribute notation).
    ///
    /// Holds the name from the caller's SQL.
    #[error(
        "Operation forbidden: .{name} may call {name}() through attribute notation, which is not allowed \
         for security reasons. If {name} is a column, select it without a qualifier; if it is a field of a \
         composite x, read it with to_jsonb(x) ->> '{key}'.",
        name = .0,
        key = .0.replace('\'', "''")
    )]
    AttributeNotationBlocked(String),

    /// Dotted name ending in `.nextval`, which MariaDB runs as `NEXTVAL()` under `sql_mode=ORACLE`.
    #[error(
        "Operation forbidden: .nextval may call NEXTVAL() on MariaDB under sql_mode=ORACLE, which is not allowed \
         for security reasons. If nextval is a column, select it without a qualifier, or rename it in a derived \
         table: SELECT x.v FROM (SELECT nextval AS v FROM t) x."
    )]
    SequenceNotationBlocked,

    /// INTO OUTFILE/DUMPFILE blocked for security.
    #[error("Operation forbidden: SELECT INTO OUTFILE/DUMPFILE is not allowed for security reasons")]
    IntoOutfileBlocked,

    /// Row-locking clause (`FOR UPDATE`, `FOR SHARE`) blocked: it locks rows and needs `UPDATE` privilege.
    #[error("Query blocked: row-locking clauses (FOR UPDATE, FOR SHARE) are not allowed")]
    LockClauseBlocked,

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

    /// `PRAGMA` blocked: not a listed read, or under `explain`, since `SQLite` applies pragmas while preparing.
    #[error("Query blocked: this PRAGMA is not allowed")]
    PragmaBlocked,

    /// `ATTACH` / `DETACH` blocked: `ATTACH` opens any file the process can reach.
    #[error("Query blocked: ATTACH and DETACH are not allowed")]
    AttachBlocked,

    /// `VACUUM INTO` blocked: it writes a copy of the database to any file the process can write.
    #[error("Query blocked: VACUUM INTO is not allowed")]
    VacuumIntoBlocked,

    /// Multiple SQL statements blocked.
    #[error("Query blocked: only single statements are allowed")]
    MultiStatement,

    /// A session setting makes the server read quotes or escapes unlike the parser.
    ///
    /// Holds the setting, such as `sql_mode NO_BACKSLASH_ESCAPES is set`.
    #[error(
        "Query blocked: {0}, so the server reads quotes and escapes differently from the validator; \
         turn the setting off for dbmcp's connections (server, database, or user default, or database.charset)"
    )]
    ModeDependent(String),

    /// Query exceeded the configured timeout.
    #[error(
        "Query timed out after {elapsed_secs:.1}s: {sql}. Check the plan with this source's explain tool, filter on indexed \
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
    /// Renders like [`SqlError::Query`]; only the classification differs. Holds
    /// only dbmcp's parser message, never a database error.
    #[error("Database error: {0}")]
    Parse(String),

    /// The database could not be reached (I/O, TLS, protocol, or pool failure).
    ///
    /// Renders like [`SqlError::Query`]; only the classification differs.
    #[error("Database error: {0}")]
    Connection(String),

    /// A statement under column rules failed in the database.
    ///
    /// The message is the error's text, or a value-free label when withheld.
    #[error("{0}")]
    Withheld(String),
}

impl SqlError {
    /// Returns the value-free class of this error.
    #[must_use]
    pub const fn kind(&self) -> ErrorKind {
        match self {
            // Refusals skip redaction: list a variant here only if its text holds no database text.
            Self::ReadonlyViolation
            | Self::LoadFileBlocked
            | Self::DangerousFunctionBlocked(_)
            | Self::AttributeNotationBlocked(_)
            | Self::SequenceNotationBlocked
            | Self::IntoOutfileBlocked
            | Self::LockClauseBlocked
            | Self::UseBlocked
            | Self::DiagnosticsBlocked
            | Self::UnreadableCharacter
            | Self::ExecutableCommentBlocked
            | Self::PragmaBlocked
            | Self::AttachBlocked
            | Self::VacuumIntoBlocked
            | Self::MultiStatement
            | Self::ModeDependent(_)
            | Self::Parse(_) => ErrorKind::Refused,
            Self::Query(_) | Self::Withheld(_) => ErrorKind::DbError,
            Self::QueryTimeout { .. } => ErrorKind::Timeout,
            Self::Connection(_) => ErrorKind::Connection,
        }
    }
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
        assert!(message.contains("this source's explain tool"), "{message}");
    }

    #[test]
    fn attribute_notation_hint_is_a_valid_literal() {
        let message = SqlError::AttributeNotationBlocked("pg_ls_a'b".into()).to_string();
        assert!(message.contains("to_jsonb(x) ->> 'pg_ls_a''b'"), "{message}");
    }

    #[test]
    fn every_refusal_is_marked_refused() {
        let refusals = [
            SqlError::ReadonlyViolation,
            SqlError::LoadFileBlocked,
            SqlError::DangerousFunctionBlocked("pg_read_file".into()),
            SqlError::AttributeNotationBlocked("pg_read_file".into()),
            SqlError::SequenceNotationBlocked,
            SqlError::IntoOutfileBlocked,
            SqlError::LockClauseBlocked,
            SqlError::UseBlocked,
            SqlError::DiagnosticsBlocked,
            SqlError::UnreadableCharacter,
            SqlError::ExecutableCommentBlocked,
            SqlError::PragmaBlocked,
            SqlError::AttachBlocked,
            SqlError::VacuumIntoBlocked,
            SqlError::MultiStatement,
            SqlError::ModeDependent("sql_mode ANSI_QUOTES is set".into()),
            SqlError::Parse("SQL parse error: unexpected token".into()),
        ];
        for error in refusals {
            let shown = error.to_string();
            assert_eq!(error.kind(), ErrorKind::Refused, "{shown}");
        }
    }

    #[test]
    fn database_errors_are_marked_db_error() {
        for error in [
            SqlError::Query("syntax".into()),
            SqlError::Withheld("query failed (SQLSTATE 23505)".into()),
        ] {
            let shown = error.to_string();
            assert_eq!(error.kind(), ErrorKind::DbError, "{shown}");
        }
    }

    #[test]
    fn timeout_and_connection_errors_are_marked() {
        let timeout = SqlError::QueryTimeout {
            elapsed_secs: 1.0,
            sql: "SELECT 1".into(),
        };
        assert_eq!(timeout.kind(), ErrorKind::Timeout);

        let connection = SqlError::Connection("reset".into());
        assert_eq!(connection.to_string(), "Database error: reset");
        assert_eq!(connection.kind(), ErrorKind::Connection);
    }

    #[test]
    fn markers_spell_each_kind() {
        let spelled = [
            ErrorKind::Refused,
            ErrorKind::DbError,
            ErrorKind::Timeout,
            ErrorKind::Connection,
        ]
        .map(ErrorKind::as_str);
        assert_eq!(spelled, ["refused", "db_error", "timeout", "connection"]);
    }

    #[test]
    fn withheld_renders_its_text_unchanged() {
        let error = SqlError::Withheld("query failed (SQLSTATE 23505): detail withheld".into());
        assert_eq!(error.to_string(), "query failed (SQLSTATE 23505): detail withheld");
    }
}
