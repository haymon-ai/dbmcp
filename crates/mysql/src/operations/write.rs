//! Logic of the `write` tool.

use dbmcp_policy::{Access, Enforced};
use dbmcp_server::truncate::{Finished, caps, finish};
use dbmcp_server::types::{PinnedWriteRequest, WriteResponse};
use dbmcp_sql::Dialect;
use dbmcp_sql::validation::validate_write;
use dbmcp_truncate::Window;
use sqlparser::ast::{ObjectType, Statement};
use sqlparser::parser::Parser;

use crate::MysqlBackend;
use crate::error::ToolError;

impl MysqlBackend {
    /// Executes a write SQL query.
    ///
    /// Rejects `USE`: it would change the database of the pooled connection
    /// for later queries.
    ///
    /// # Errors
    ///
    /// Returns [`SqlError::Parse`] for SQL the tokenizer cannot read,
    /// [`SqlError::UnreadableCharacter`] for SQL the server reads
    /// otherwise, [`SqlError::UseBlocked`] for `USE`,
    /// [`SqlError::ReadOnlyViolation`] in read-only mode, or [`SqlError`]
    /// if the query fails. With column rules, also
    /// [`SqlError::MultiStatement`], [`SqlError::ExecutableCommentBlocked`],
    /// the policy's rejection, or a withheld database error.
    ///
    /// [`SqlError`]: dbmcp_sql::SqlError
    /// [`SqlError::ExecutableCommentBlocked`]: dbmcp_sql::SqlError::ExecutableCommentBlocked
    /// [`SqlError::MultiStatement`]: dbmcp_sql::SqlError::MultiStatement
    /// [`SqlError::Parse`]: dbmcp_sql::SqlError::Parse
    /// [`SqlError::ReadOnlyViolation`]: dbmcp_sql::SqlError::ReadOnlyViolation
    /// [`SqlError::UnreadableCharacter`]: dbmcp_sql::SqlError::UnreadableCharacter
    /// [`SqlError::UseBlocked`]: dbmcp_sql::SqlError::UseBlocked
    pub async fn write(
        &self,
        PinnedWriteRequest { query }: PinnedWriteRequest,
        database: Option<String>,
    ) -> Result<WriteResponse, ToolError> {
        validate_write(&query, self.dialect)?;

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

/// Names the database a `DROP DATABASE` (or `DROP SCHEMA`) statement drops.
///
/// Its cached pool must go: idle sessions would keep a dropped default
/// database, and a recreated database of that name would fail with
/// "No database selected".
fn dropped_database(sql: &str) -> Option<String> {
    let statements = Parser::parse_sql(Dialect::Mysql.parser(), sql).ok()?;
    let [
        Statement::Drop {
            object_type: ObjectType::Database | ObjectType::Schema,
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
    name.0.last()?.as_ident().map(|ident| ident.value.clone())
}

#[cfg(test)]
mod tests {
    use super::dropped_database;

    #[test]
    fn names_the_dropped_database() {
        assert_eq!(dropped_database("DROP DATABASE tmp").as_deref(), Some("tmp"));
        assert_eq!(dropped_database("DROP SCHEMA IF EXISTS `Tmp`").as_deref(), Some("Tmp"));
    }

    #[test]
    fn ignores_other_statements() {
        assert_eq!(dropped_database("DROP TABLE tmp"), None);
        assert_eq!(dropped_database("CREATE DATABASE tmp"), None);
        assert_eq!(dropped_database("not sql"), None);
    }
}
