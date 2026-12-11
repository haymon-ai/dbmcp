//! Logic of the `write` tool.

use dbmcp_policy::{Access, Enforced};
use dbmcp_server::truncate::{Finished, caps, finish};
use dbmcp_server::types::WriteResponse;
use dbmcp_sql::Dialect;
use dbmcp_sql::validation::validate_write;
use dbmcp_truncate::Window;

use crate::SqliteBackend;
use crate::error::ToolError;
use crate::types::WriteRequest;

impl SqliteBackend {
    /// Executes a write SQL query.
    ///
    /// # Errors
    ///
    /// Returns [`SqlError::ReadOnlyViolation`] in read-only mode,
    /// [`SqlError::UnreadableCharacter`] for a NUL byte, or
    /// [`SqlError`] if the query fails. With column rules, also the
    /// policy's rejection or a withheld database error.
    ///
    /// [`SqlError`]: dbmcp_sql::SqlError
    /// [`SqlError::ReadOnlyViolation`]: dbmcp_sql::SqlError::ReadOnlyViolation
    /// [`SqlError::UnreadableCharacter`]: dbmcp_sql::SqlError::UnreadableCharacter
    pub async fn write(&self, WriteRequest { query }: WriteRequest) -> Result<WriteResponse, ToolError> {
        validate_write(&query, Dialect::Sqlite)?;
        let caps = caps(self.config.max_cell_chars, self.config.max_response_chars);
        let mut window = Window::new(0, None, caps);
        let Enforced {
            rows,
            rows_affected,
            last_insert_id,
        } = self
            .execute(&query, Access::Write, self.config.query_timeout, &mut window)
            .await?;
        let Finished { rows, truncation, .. } = finish(rows, &window, caps, None);

        Ok(WriteResponse {
            rows,
            rows_affected,
            last_insert_id,
            truncation,
        })
    }
}
