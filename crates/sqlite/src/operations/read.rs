//! Logic of the `read` tool.

use dbmcp_mcp::validate::resolve_timeout;
use dbmcp_policy::Access;
use dbmcp_source::truncate::{Finished, caps, finish};
use dbmcp_source::types::ReadResponse;
use dbmcp_sql::Dialect;
use dbmcp_sql::pagination::{Fetch, paginate};
use dbmcp_sql::validation::validate_read;
use dbmcp_truncate::Window;

use crate::SqliteSource;
use crate::error::ToolError;
use crate::types::ReadRequest;

impl SqliteSource {
    /// Executes a read-only SQL query, paginating `SELECT` result rows.
    ///
    /// Validates that the query is read-only and runs it under
    /// `query_only`, so `SQLite` rejects writes the validator misses.
    /// `SELECT` rows come back in pages ([`paginate`]); `EXPLAIN` in one.
    /// A malformed `cursor` is rejected by the serde deserializer before
    /// this method is called, which rmcp reports as a tool result with
    /// `isError: true`.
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
        let caps = caps(self.config.max_cell_chars, self.config.max_response_chars);
        let mut window = Window::new(skip, take, caps);
        let rows = self.execute(&sql, Access::Read, timeout, &mut window).await?.rows;
        let Finished {
            rows,
            next_cursor,
            truncation,
        } = finish(rows, &window, caps, page);
        Ok(ReadResponse {
            rows,
            next_cursor,
            truncation,
        })
    }
}
