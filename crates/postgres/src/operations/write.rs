//! Logic of the `write` tool.

use dbmcp_policy::{Access, Enforced};
use dbmcp_server::truncate::{Finished, caps, finish};
use dbmcp_server::types::{PinnedWriteRequest, WriteResponse};
use dbmcp_sql::Dialect;
use dbmcp_sql::validation::validate_write;
use dbmcp_truncate::Window;
use sqlparser::ast::{ObjectType, Statement};
use sqlparser::parser::Parser;

use crate::PostgresBackend;
use crate::error::ToolError;

impl PostgresBackend {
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
    pub async fn write(
        &self,
        PinnedWriteRequest { query }: PinnedWriteRequest,
        database: Option<String>,
    ) -> Result<WriteResponse, ToolError> {
        validate_write(&query, Dialect::Postgres)?;
        let database = database.as_deref();
        let caps = caps(self.config.max_cell_chars, self.config.max_response_chars);
        let mut window = Window::new(0, None, caps);
        let Enforced {
            rows,
            rows_affected,
            last_insert_id,
        } = self
            .execute(&query, Access::Write, self.config.query_timeout, database, &mut window)
            .await?;
        if let Some(name) = dropped_database(&query) {
            self.connection.invalidate(&name).await;
        }
        let Finished { rows, truncation, .. } = finish(rows, &window, caps, None);

        Ok(WriteResponse {
            rows,
            rows_affected,
            last_insert_id,
            truncation,
        })
    }
}

/// Names the database a `DROP DATABASE` statement drops, folded as the server does.
///
/// Its cached pool must go, so a recreated database of that name gets
/// fresh connections.
fn dropped_database(sql: &str) -> Option<String> {
    let statements = Parser::parse_sql(Dialect::Postgres.parser(), sql).ok()?;
    let [
        Statement::Drop {
            object_type: ObjectType::Database,
            names,
            ..
        },
    ] = statements.as_slice()
    else {
        return None;
    };
    let [name] = names.as_slice() else {
        return None;
    };
    let ident = name.0.last()?.as_ident()?;
    Some(if ident.quote_style.is_some() {
        ident.value.clone()
    } else {
        ident.value.to_lowercase()
    })
}

#[cfg(test)]
mod tests {
    use super::dropped_database;

    #[test]
    fn names_the_dropped_database() {
        assert_eq!(dropped_database("DROP DATABASE Tmp").as_deref(), Some("tmp"));
        assert_eq!(
            dropped_database(r#"DROP DATABASE IF EXISTS "Tmp""#).as_deref(),
            Some("Tmp")
        );
    }

    #[test]
    fn ignores_other_statements() {
        assert_eq!(dropped_database("DROP TABLE tmp"), None);
        assert_eq!(dropped_database("DROP SCHEMA tmp"), None);
        assert_eq!(dropped_database("not sql"), None);
    }
}
