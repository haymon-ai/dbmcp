//! Logic of the `explain` tool.

use dbmcp_mcp::validate::resolve_timeout;
use dbmcp_policy::Access;
use dbmcp_source::truncate::{Finished, caps, finish};
use dbmcp_source::types::{ExplainRequest, ExplainResponse};
use dbmcp_sql::Dialect;
use dbmcp_sql::validation::validate_explain;
use dbmcp_truncate::Window;

use crate::PostgresSource;
use crate::queries;
use dbmcp_backend::ToolError;

impl PostgresSource {
    /// Returns the execution plan for a query.
    ///
    /// The inner query must be a single statement, and read-only when
    /// `analyze` is true. The plan is always fetched so the database
    /// rejects writes, in every mode. With column rules, the plan of a
    /// statement touching a ruled relation is pruned to value-free keys,
    /// and `analyze` on one is rejected.
    ///
    /// # Errors
    ///
    /// Returns an invalid-params error if [`resolve_timeout`] rejects `timeout`.
    /// Returns [`SqlError::MultiStatement`] if the query holds more than
    /// one statement.
    /// Returns [`SqlError::ReadonlyViolation`] if `analyze` is true and
    /// the query is a write statement.
    /// Returns [`SqlError::ModeDependent`] while `standard_conforming_strings`
    /// is off.
    /// Returns [`SqlError::UnreadableCharacter`] if the query holds a NUL byte.
    /// Returns [`SqlError::Query`] if the backend reports an error.
    ///
    /// [`SqlError::ModeDependent`]: dbmcp_sql::SqlError::ModeDependent
    /// [`SqlError::MultiStatement`]: dbmcp_sql::SqlError::MultiStatement
    /// [`SqlError::Query`]: dbmcp_sql::SqlError::Query
    /// [`SqlError::ReadonlyViolation`]: dbmcp_sql::SqlError::ReadonlyViolation
    /// [`SqlError::UnreadableCharacter`]: dbmcp_sql::SqlError::UnreadableCharacter
    pub async fn explain(
        &self,
        ExplainRequest {
            query,
            analyze,
            timeout,
        }: ExplainRequest,
        database: Option<String>,
    ) -> Result<ExplainResponse, ToolError> {
        validate_explain(&query, Dialect::Postgres, analyze)?;

        let timeout = resolve_timeout(timeout, self.config.query_timeout, self.config.max_query_timeout)?;

        let explain_sql = queries::explain::statement(&query, analyze);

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
