//! Logic of the `write` tool.

use dbmcp_policy::{Access, Enforced};
use dbmcp_server::truncate::{Truncation, caps};
use dbmcp_server::types::WriteResponse;
use dbmcp_truncate::{Window, fit};
use rmcp::model::ErrorData;

use crate::SqliteHandler;
use crate::types::WriteRequest;

impl SqliteHandler {
    /// Executes a write SQL query.
    ///
    /// # Errors
    ///
    /// Returns [`SqlError::ReadOnlyViolation`] in read-only mode, or
    /// [`SqlError`] if the query fails. With column rules, also the
    /// policy's rejection or a withheld database error.
    ///
    /// [`SqlError`]: dbmcp_sql::SqlError
    /// [`SqlError::ReadOnlyViolation`]: dbmcp_sql::SqlError::ReadOnlyViolation
    pub async fn write(&self, WriteRequest { query }: WriteRequest) -> Result<WriteResponse, ErrorData> {
        let caps = caps(self.config.max_cell_chars, self.config.max_response_chars);
        let mut window = Window::new(0, None, caps);
        let Enforced {
            rows,
            rows_affected,
            last_insert_id,
        } = self
            .execute(&query, Access::Write, self.config.query_timeout, &mut window)
            .await?;
        let fitted = fit(rows, caps);

        Ok(WriteResponse {
            rows: fitted.items,
            rows_affected,
            last_insert_id,
            truncation: Truncation::new(fitted.cut, fitted.dropped.saturating_add(window.rest)),
        })
    }
}
