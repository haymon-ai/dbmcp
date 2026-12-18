//! MySQL/MariaDB source: composes a [`MysqlConnection`] with privacy and mode.
//!
//! Pools live in [`MysqlConnection`], tool logic in [`operations`](crate::operations),
//! MCP wiring in [`mcp`](crate::mcp).

use std::sync::Arc;

use dbmcp_policy::{Access, Enforced, Privacy};
use dbmcp_source::{Mode, Source};
use dbmcp_sql::support::Check;
use dbmcp_sql::{Connection, Dialect};
use dbmcp_truncate::Window;
use dbmcp_types::source;

use crate::connection::MysqlConnection;
use crate::error::ToolError;

/// MySQL/MariaDB source.
///
/// Composes one `MysqlConnection` (which owns the pool and
/// the pool initialization logic) with the privacy and mode it serves.
#[derive(Clone)]
pub struct MysqlSource {
    pub(crate) config: source::Config,
    pub(crate) dialect: Dialect,
    pub(crate) connection: MysqlConnection,
    pub(crate) privacy: Privacy,
    pub(crate) mode: Mode,
}

impl std::fmt::Debug for MysqlSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MysqlSource")
            .field("readonly", &self.config.readonly)
            .field("privacy", &self.privacy)
            .field("connection", &self.connection)
            .finish_non_exhaustive()
    }
}

impl MysqlSource {
    /// Creates a new `MySQL` source.
    ///
    /// Constructs the `MysqlConnection` (which builds the
    /// lazy pool) whose new connections report to `check`. No network I/O happens here.
    #[must_use]
    pub fn new(source: &source::Config, privacy: Privacy, mode: Mode, check: Arc<Check>) -> Self {
        let dialect = match source.backend {
            source::Backend::Mariadb => Dialect::Mariadb,
            _ => Dialect::Mysql,
        };
        Self {
            config: source.clone(),
            dialect,
            connection: MysqlConnection::new(source, check),
            privacy,
            mode,
        }
    }

    /// Runs one query-tool statement into `window`, returning the kept rows redacted.
    ///
    /// With column rules this is [`enforce`](Self::enforce); without them
    /// the window holds rows as JSON objects. A read reports no write counts.
    ///
    /// # Errors
    ///
    /// Returns [`SqlError::ReadonlyViolation`] for a write in read-only
    /// mode, [`SqlError::ModeDependent`] for a read under a session `sql_mode`
    /// or client charset that lexes quotes and escapes unlike the parser,
    /// the [`SqlError`] of a failed statement, [`RedactionError`]
    /// when redaction fails, or the errors of [`enforce`](Self::enforce).
    ///
    /// [`SqlError`]: dbmcp_sql::SqlError
    /// [`SqlError::ReadonlyViolation`]: dbmcp_sql::SqlError::ReadonlyViolation
    /// [`SqlError::ModeDependent`]: dbmcp_sql::SqlError::ModeDependent
    /// [`RedactionError`]: dbmcp_policy::RedactionError
    pub(crate) async fn execute(
        &self,
        sql: &str,
        access: Access,
        timeout_secs: u64,
        database: Option<&str>,
        window: &mut Window,
    ) -> Result<Enforced, ToolError> {
        if let Some(ruled) = self.privacy.ruled() {
            return self.enforce(ruled, sql, access, timeout_secs, database, window).await;
        }
        let (rows_affected, last_insert_id) = match access {
            Access::Read => {
                self.connection
                    .read_json(sql, database, timeout_secs, |row| window.push(row))
                    .await?;
                (0, None)
            }
            Access::Write => {
                self.connection
                    .execute_json(sql, database, timeout_secs, |row| window.push(row))
                    .await?
            }
        };
        let rows = self.privacy.redact_rows(std::mem::take(&mut window.items)).await?;
        Ok(Enforced {
            rows,
            rows_affected,
            last_insert_id,
        })
    }
}

impl Source for MysqlSource {
    async fn redact(&self, message: &str) -> String {
        self.privacy.redact_message(message).await
    }

    async fn ping(&self) -> bool {
        self.connection.ping().await.is_ok()
    }

    async fn shutdown(&self) {
        self.connection.shutdown().await;
    }
}

#[cfg(test)]
mod tests {
    use dbmcp_policy::EnforceError;
    use dbmcp_source::types::{ExplainRequest, WriteRequest};
    use dbmcp_sql::SqlError;
    use std::assert_matches;

    use super::*;

    #[tokio::test]
    async fn hint_guards_run_on_both_dialects() {
        for kind in [source::Backend::Mysql, source::Backend::Mariadb] {
            let source = MysqlSource::new(
                &source::Config {
                    backend: kind,
                    readonly: false,
                    ..source::Config::default()
                },
                Privacy::default(),
                Mode {
                    readonly: false,
                    pinned: false,
                    rules: false,
                    masking: false,
                    timeout: None,
                },
                Arc::default(),
            );
            let write = source
                .write(
                    WriteRequest {
                        query: "INSERT INTO t VALUES (1) --\u{a0}; USE mydb".into(),
                    },
                    None,
                )
                .await
                .expect_err("unreadable character rejected");
            assert_matches!(
                write,
                ToolError::Statement(EnforceError::Sql(SqlError::UnreadableCharacter)),
                "{kind:?}: {write}"
            );
            let explain = source
                .explain(
                    ExplainRequest {
                        query: "SELECT 1 /*!50000 , 2 */".into(),
                        ..ExplainRequest::default()
                    },
                    None,
                )
                .await
                .expect_err("executable comment rejected");
            assert_matches!(
                explain,
                ToolError::Statement(EnforceError::Sql(SqlError::ExecutableCommentBlocked)),
                "{kind:?}: {explain}"
            );
        }
    }
}
