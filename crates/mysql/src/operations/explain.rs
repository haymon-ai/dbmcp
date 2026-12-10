//! Logic of the `explain` tool.

use dbmcp_policy::Access;
use dbmcp_server::truncate::{Finished, caps, finish};
use dbmcp_server::types::{ExplainResponse, resolve_timeout};
use dbmcp_sql::validation::{validate_read, validate_single_statement};
use dbmcp_sql::{SqlError, dialect};
use dbmcp_truncate::Window;
use dbmcp_types::{database, privacy};

use crate::MysqlBackend;
use crate::error::ToolError;
use crate::queries;

impl MysqlBackend {
    /// Returns the execution plan for a query.
    ///
    /// The inner query must be a single statement, and read-only when
    /// `analyze` is true. The plan is always fetched so the database
    /// rejects writes, in every mode. With column rules, the plan of a
    /// statement touching a ruled relation is pruned to value-free keys,
    /// and `analyze` on one is rejected (on `MariaDB`, any `analyze`).
    ///
    /// # Errors
    ///
    /// Returns an invalid-params error if [`resolve_timeout`] rejects `timeout`.
    /// Returns [`SqlError::MultiStatement`] if the query holds more than
    /// one statement.
    /// Returns [`SqlError::ExecutableCommentBlocked`] if the query holds a
    /// `/*! … */` or `/*M! … */` comment.
    /// Returns [`SqlError::UnreadableCharacter`] if the query holds a
    /// character or comment the server reads otherwise.
    /// Returns [`SqlError::ModeDependent`] under a session `sql_mode` or
    /// client charset that lexes quotes and escapes otherwise.
    /// Returns [`SqlError::ReadOnlyViolation`] if `analyze` is true and
    /// the query is a write statement.
    /// Returns [`SqlError::ColumnPolicy`] if `analyze` is true on `MariaDB`
    /// while column rules exist.
    /// Returns [`SqlError::Query`] if the backend reports an error, including
    /// a plain `EXPLAIN` of a write statement.
    ///
    /// [`SqlError::ExecutableCommentBlocked`]: dbmcp_sql::SqlError::ExecutableCommentBlocked
    /// [`SqlError::ModeDependent`]: dbmcp_sql::SqlError::ModeDependent
    /// [`SqlError::MultiStatement`]: dbmcp_sql::SqlError::MultiStatement
    /// [`SqlError::Query`]: dbmcp_sql::SqlError::Query
    /// [`SqlError::ReadOnlyViolation`]: dbmcp_sql::SqlError::ReadOnlyViolation
    /// [`SqlError::UnreadableCharacter`]: dbmcp_sql::SqlError::UnreadableCharacter
    pub async fn explain(
        &self,
        database: Option<String>,
        query: String,
        analyze: bool,
        timeout: Option<u64>,
    ) -> Result<ExplainResponse, ToolError> {
        if analyze {
            let _ = validate_read(&query, dialect(self.config.backend))?;
        } else {
            validate_single_statement(&query, dialect(self.config.backend))?;
        }

        // The planner cannot parse MariaDB's `ANALYZE` statement, so it cannot tell ruled relations apart.
        if analyze && self.config.backend == database::Backend::Mariadb && self.policy.is_some() {
            return Err(SqlError::ColumnPolicy(
                "column policy: ANALYZE is denied on MariaDB while column rules exist; explain without ANALYZE".into(),
                Some(privacy::Gate::ExplainAnalyze),
            )
            .into());
        }

        let timeout = resolve_timeout(timeout, self.config.query_timeout, self.config.max_query_timeout)?;

        let explain_sql = queries::explain::statement(&query, analyze, self.config.backend);

        // ANALYZE executes the statement, and planning alone can run user functions.
        let caps = caps(self.config.max_cell_chars, self.config.max_response_chars);
        let mut window = Window::new(0, None, caps);
        let rows = self
            .execute(&explain_sql, Access::Read, timeout, database.as_deref(), &mut window)
            .await?
            .rows;
        let Finished { rows, truncation, .. } = finish(rows, &window, caps, None);

        Ok(ExplainResponse { rows, truncation })
    }
}
