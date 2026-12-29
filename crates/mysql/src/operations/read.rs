//! Logic of the `read` tool.

use dbmcp_mcp::validate::resolve_timeout;
use dbmcp_policy::Access;
use dbmcp_source::truncate::finish;
use dbmcp_source::types::{ReadRequest, ReadResponse};
use dbmcp_sql::pagination::{Fetch, paginate};
use dbmcp_sql::validation::validate_read;

use crate::MysqlSource;
use crate::ToolError;

impl MysqlSource {
    /// Executes a read-only SQL query, paginating `SELECT` result rows.
    ///
    /// Validates that the query is read-only and runs it in a read-only
    /// transaction, so the database rejects writes the validator misses.
    /// `SELECT` rows come back in pages ([`paginate`]); `SHOW`, `DESCRIBE`
    /// and `EXPLAIN` in one.
    ///
    /// # Errors
    ///
    /// Returns an invalid-params error if [`resolve_timeout`] rejects `timeout`.
    /// Returns [`SqlError::ReadonlyViolation`] if the query is not
    /// read-only, [`SqlError::UseBlocked`] for `USE`,
    /// [`SqlError::DiagnosticsBlocked`] for `SHOW WARNINGS` / `SHOW ERRORS`,
    /// [`SqlError::ExecutableCommentBlocked`] for `/*! … */` / `/*M! … */`,
    /// [`SqlError::UnreadableCharacter`] for SQL the server reads otherwise,
    /// [`SqlError::ModeDependent`] under a session `sql_mode` or client charset
    /// that lexes quotes and escapes otherwise, or
    /// [`SqlError::Query`] if the backend reports an error. With column
    /// rules, also the policy's rejection or a withheld database error.
    ///
    /// [`SqlError::DiagnosticsBlocked`]: dbmcp_sql::SqlError::DiagnosticsBlocked
    /// [`SqlError::ExecutableCommentBlocked`]: dbmcp_sql::SqlError::ExecutableCommentBlocked
    /// [`SqlError::ModeDependent`]: dbmcp_sql::SqlError::ModeDependent
    /// [`SqlError::Query`]: dbmcp_sql::SqlError::Query
    /// [`SqlError::ReadonlyViolation`]: dbmcp_sql::SqlError::ReadonlyViolation
    /// [`SqlError::UnreadableCharacter`]: dbmcp_sql::SqlError::UnreadableCharacter
    /// [`SqlError::UseBlocked`]: dbmcp_sql::SqlError::UseBlocked
    pub async fn read(
        &self,
        ReadRequest { query, cursor, timeout }: ReadRequest,
        database: Option<String>,
    ) -> Result<ReadResponse, ToolError> {
        let kind = validate_read(&query, self.dialect)?;

        let timeout = resolve_timeout(timeout, self.config.query_timeout, self.config.max_query_timeout)?;

        let start = cursor.map_or_default(|c| c.offset);
        let Fetch { sql, skip, take, page } = paginate(&query, self.dialect, kind, self.config.page_size, start);
        let mut window = self.window(skip, take);
        let rows = self
            .execute(&sql, Access::Read, timeout, database.as_deref(), &mut window)
            .await?
            .rows;
        Ok(finish(rows, &window, page).into())
    }
}
