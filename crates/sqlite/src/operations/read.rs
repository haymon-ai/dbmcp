//! Logic of the `read` tool.

use dbmcp_policy::Access;
use dbmcp_server::truncate::{Finished, caps, finish};
use dbmcp_server::types::{ReadResponse, resolve_timeout};
use dbmcp_sql::Dialect;
use dbmcp_sql::StatementKind;
use dbmcp_sql::pagination::{Fetch, paginate};
use dbmcp_sql::validation::validate_read;
use dbmcp_truncate::Window;

use crate::SqliteBackend;
use crate::error::ToolError;
use crate::types::ReadRequest;

impl SqliteBackend {
    /// Executes a read-only SQL query, paginating `SELECT` result rows.
    ///
    /// Validates that the query is read-only and runs it under
    /// `query_only`, so `SQLite` rejects writes the validator misses. It
    /// then dispatches on the classified [`StatementKind`]: `Select` gets
    /// the page window spliced into its own top-level `LIMIT`/`OFFSET`, or
    /// runs unchanged with the page cut client-side when it cannot be spliced;
    /// `NonSelect` (`EXPLAIN` under the `SQLite` dialect) is executed as-is
    /// and returned in a single page. A malformed `cursor` is rejected by the serde deserializer
    /// before this method is called, which rmcp reports as a tool result
    /// with `isError: true`.
    ///
    /// # Errors
    ///
    /// Returns an invalid-params error if [`resolve_timeout`] rejects `timeout`.
    /// Returns [`SqlError::ReadOnlyViolation`] if the query is not
    /// read-only, [`SqlError::UseBlocked`] for `USE`,
    /// [`SqlError::DiagnosticsBlocked`] for `SHOW WARNINGS` / `SHOW ERRORS`, or
    /// [`SqlError::Query`] if the backend reports an error. With column
    /// rules, also the policy's rejection or a withheld database error.
    ///
    /// [`SqlError::DiagnosticsBlocked`]: dbmcp_sql::SqlError::DiagnosticsBlocked
    /// [`SqlError::Query`]: dbmcp_sql::SqlError::Query
    /// [`SqlError::ReadOnlyViolation`]: dbmcp_sql::SqlError::ReadOnlyViolation
    /// [`SqlError::UseBlocked`]: dbmcp_sql::SqlError::UseBlocked
    pub async fn read(&self, ReadRequest { query, cursor, timeout }: ReadRequest) -> Result<ReadResponse, ToolError> {
        let kind = validate_read(&query, Dialect::Sqlite)?;
        let timeout = resolve_timeout(timeout, self.config.query_timeout, self.config.max_query_timeout)?;

        let start = cursor.map_or_default(|c| c.offset);
        let Fetch { sql, skip, take } = paginate(&query, Dialect::Sqlite, kind, self.config.page_size, start);
        let caps = caps(self.config.max_cell_chars, self.config.max_response_chars);
        let mut window = Window::new(skip, take, caps);
        let rows = self.execute(&sql, Access::Read, timeout, &mut window).await?.rows;
        let page = matches!(kind, StatementKind::Select).then_some((start, self.config.page_size));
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
