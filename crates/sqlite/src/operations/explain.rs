//! Logic of the `explain` tool.

use dbmcp_policy::Access;
use dbmcp_server::truncate::{Finished, caps, finish};
use dbmcp_server::types::ExplainResponse;
use dbmcp_sql::Dialect;
use dbmcp_sql::validation::validate_explain;
use dbmcp_truncate::Window;

use crate::SqliteBackend;
use crate::error::ToolError;
use crate::queries;
use crate::types::ExplainRequest;

impl SqliteBackend {
    /// Returns the execution plan for a query.
    ///
    /// Always uses `EXPLAIN QUERY PLAN` — `SQLite` does not support
    /// `EXPLAIN ANALYZE`. With column rules, the plan of a statement
    /// touching a ruled relation is pruned to value-free keys.
    ///
    /// # Errors
    ///
    /// Returns [`SqlError::MultiStatement`] if the query holds more than
    /// one statement.
    /// Returns [`SqlError::PragmaBlocked`] if the query is a `PRAGMA`.
    /// Returns [`SqlError::UnreadableCharacter`] if the query holds a NUL byte.
    /// Returns [`SqlError::Query`] if the backend reports an error.
    ///
    /// [`SqlError::MultiStatement`]: dbmcp_sql::SqlError::MultiStatement
    /// [`SqlError::PragmaBlocked`]: dbmcp_sql::SqlError::PragmaBlocked
    /// [`SqlError::Query`]: dbmcp_sql::SqlError::Query
    /// [`SqlError::UnreadableCharacter`]: dbmcp_sql::SqlError::UnreadableCharacter
    pub async fn explain(&self, ExplainRequest { query }: ExplainRequest) -> Result<ExplainResponse, ToolError> {
        validate_explain(&query, Dialect::Sqlite, false)?;

        let explain_sql = queries::explain::statement(&query);

        let caps = caps(self.config.max_cell_chars, self.config.max_response_chars);
        let mut window = Window::new(0, None, caps);
        let rows = self
            .execute(&explain_sql, Access::Read, self.config.query_timeout, &mut window)
            .await?
            .rows;
        let Finished { rows, truncation, .. } = finish(rows, &window, caps, None);

        Ok(ExplainResponse { rows, truncation })
    }
}
