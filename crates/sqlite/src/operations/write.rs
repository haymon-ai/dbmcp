//! Logic of the `write` tool.

use dbmcp_policy::{Access, Enforced};
use dbmcp_source::truncate::{Finished, finish};
use dbmcp_source::types::{WriteRequest, WriteResponse};
use dbmcp_sql::Dialect;
use dbmcp_sql::validation::validate_write;

use crate::SqliteSource;
use crate::ToolError;

impl SqliteSource {
    /// Executes a write SQL query.
    ///
    /// # Errors
    ///
    /// Returns [`SqlError::ReadonlyViolation`] in read-only mode,
    /// [`SqlError::UnreadableCharacter`] for a NUL byte or a space the
    /// tokenizer reads as a letter, [`SqlError::AttachBlocked`] for `ATTACH`
    /// or `DETACH`, [`SqlError::Parse`] for SQL the tokenizer cannot read,
    /// or [`SqlError`] if the query fails. With column rules, also the
    /// policy's rejection or a withheld database error.
    ///
    /// [`SqlError`]: dbmcp_sql::SqlError
    /// [`SqlError::AttachBlocked`]: dbmcp_sql::SqlError::AttachBlocked
    /// [`SqlError::Parse`]: dbmcp_sql::SqlError::Parse
    /// [`SqlError::ReadonlyViolation`]: dbmcp_sql::SqlError::ReadonlyViolation
    /// [`SqlError::UnreadableCharacter`]: dbmcp_sql::SqlError::UnreadableCharacter
    pub async fn write(&self, WriteRequest { query }: WriteRequest) -> Result<WriteResponse, ToolError> {
        validate_write(&query, Dialect::Sqlite)?;
        let mut window = self.window(0, None);
        let Enforced {
            rows,
            rows_affected,
            last_insert_id,
        } = self
            .execute(&query, Access::Write, self.config.query_timeout, &mut window)
            .await?;
        let Finished { rows, truncation, .. } = finish(rows, &window, None);

        Ok(WriteResponse {
            rows,
            rows_affected,
            last_insert_id,
            truncation,
        })
    }
}
