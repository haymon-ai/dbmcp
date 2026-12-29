//! Logic of the `read` tool.

use dbmcp_mcp::validate::resolve_timeout;
use dbmcp_policy::Access;
use dbmcp_source::truncate::finish;
use dbmcp_source::types::{ReadRequest, ReadResponse};
use dbmcp_sql::Dialect;
use dbmcp_sql::pagination::{Fetch, paginate};
use dbmcp_sql::validation::validate_read;

use crate::SqliteSource;
use crate::ToolError;

impl SqliteSource {
    /// Executes a read-only SQL query, paginating `SELECT` result rows.
    ///
    /// Validates that the query is read-only and runs it under
    /// `query_only`, so `SQLite` rejects writes the validator misses.
    /// `SELECT` rows come back in pages ([`paginate`]); `EXPLAIN` in one.
    ///
    /// # Errors
    ///
    /// Returns an invalid-params error if [`resolve_timeout`] rejects `timeout`.
    /// Returns [`SqlError::ReadonlyViolation`] if the query is not
    /// read-only, [`SqlError::UseBlocked`] for `USE`,
    /// [`SqlError::DiagnosticsBlocked`] for `SHOW WARNINGS` / `SHOW ERRORS`,
    /// [`SqlError::PragmaBlocked`] for a `PRAGMA` outside the read allowlist,
    /// [`SqlError::UnreadableCharacter`] for a NUL byte, or
    /// [`SqlError::Query`] if the backend reports an error. With column
    /// rules, also the policy's rejection or a withheld database error.
    ///
    /// [`SqlError::DiagnosticsBlocked`]: dbmcp_sql::SqlError::DiagnosticsBlocked
    /// [`SqlError::PragmaBlocked`]: dbmcp_sql::SqlError::PragmaBlocked
    /// [`SqlError::Query`]: dbmcp_sql::SqlError::Query
    /// [`SqlError::ReadonlyViolation`]: dbmcp_sql::SqlError::ReadonlyViolation
    /// [`SqlError::UnreadableCharacter`]: dbmcp_sql::SqlError::UnreadableCharacter
    /// [`SqlError::UseBlocked`]: dbmcp_sql::SqlError::UseBlocked
    pub async fn read(&self, ReadRequest { query, cursor, timeout }: ReadRequest) -> Result<ReadResponse, ToolError> {
        let kind = validate_read(&query, Dialect::Sqlite)?;
        let timeout = resolve_timeout(timeout, self.config.query_timeout, self.config.max_query_timeout)?;

        let start = cursor.map_or_default(|c| c.offset);
        let Fetch { sql, skip, take, page } = paginate(&query, Dialect::Sqlite, kind, self.config.page_size, start);
        let mut window = self.window(skip, take);
        let rows = self.execute(&sql, Access::Read, timeout, &mut window).await?.rows;
        Ok(finish(rows, &window, page).into())
    }
}
