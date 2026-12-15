//! `SQLite` source: composes a [`SqliteConnection`] with privacy and mode.
//!
//! Pools live in [`SqliteConnection`]; tool logic lives in
//! [`operations`](crate::operations), its MCP tools and instructions in
//! [`mcp`](crate::mcp).

use dbmcp_policy::{Access, Enforced, Privacy};
use dbmcp_source::{Mode, Source};
use dbmcp_sql::Connection;
use dbmcp_truncate::Window;
use dbmcp_types::database;

use crate::connection::SqliteConnection;
use crate::error::ToolError;

/// `SQLite` file-based source.
///
/// Composes one `SqliteConnection` (which owns the pool and
/// the pool initialization logic) with the privacy and mode it serves.
#[derive(Clone)]
pub struct SqliteSource {
    pub(crate) config: database::Config,
    pub(crate) connection: SqliteConnection,
    pub(crate) privacy: Privacy,
    pub(crate) mode: Mode,
}

impl std::fmt::Debug for SqliteSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqliteSource")
            .field("readonly", &self.config.readonly)
            .field("privacy", &self.privacy)
            .field("connection", &self.connection)
            .finish_non_exhaustive()
    }
}

impl SqliteSource {
    /// Creates a new `SQLite` source.
    ///
    /// Constructs the `SqliteConnection` (which builds the
    /// lazy pool) and stores `mode`. No file I/O happens here.
    #[must_use]
    pub fn new(database: &database::Config, privacy: Privacy, mode: Mode) -> Self {
        Self {
            config: database.clone(),
            connection: SqliteConnection::new(database),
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
    /// mode, the [`SqlError`] of a failed statement, [`RedactionError`]
    /// when redaction fails, or the errors of [`enforce`](Self::enforce).
    ///
    /// [`SqlError`]: dbmcp_sql::SqlError
    /// [`SqlError::ReadonlyViolation`]: dbmcp_sql::SqlError::ReadonlyViolation
    /// [`RedactionError`]: dbmcp_policy::RedactionError
    pub(crate) async fn execute(
        &self,
        sql: &str,
        access: Access,
        timeout_secs: u64,
        window: &mut Window,
    ) -> Result<Enforced, ToolError> {
        if let Some(ruled) = self.privacy.ruled() {
            return self.enforce(ruled, sql, access, timeout_secs, window).await;
        }
        let (rows_affected, last_insert_id) = match access {
            Access::Read => {
                self.connection
                    .read_json(sql, None, timeout_secs, |row| window.push(row))
                    .await?;
                (0, None)
            }
            Access::Write => {
                self.connection
                    .execute_json(sql, None, timeout_secs, |row| window.push(row))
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

impl Source for SqliteSource {
    fn mode(&self) -> Mode {
        self.mode
    }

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
    use dbmcp_mcp::{Features, ToolManager};
    use dbmcp_policy::EnforceError;
    use dbmcp_source::Timeout;
    use dbmcp_sql::SqlError;
    use dbmcp_types::privacy;

    use super::*;
    use std::assert_matches;

    /// Builds the source with the mode `serve` derives from `database` and `privacy`.
    fn new_source(database: &database::Config, privacy: Privacy) -> SqliteSource {
        let mode = Mode {
            readonly: database.readonly,
            pinned: database.name.is_some(),
            rules: privacy.ruled().is_some(),
            masking: privacy.masks(),
            timeout: Timeout::offered(database.query_timeout, database.max_query_timeout),
        };
        SqliteSource::new(database, privacy, mode)
    }

    fn source(readonly: bool) -> SqliteSource {
        source_with(readonly, None)
    }

    fn source_with(readonly: bool, privacy: Option<&privacy::Config>) -> SqliteSource {
        new_source(
            &database::Config {
                backend: database::Backend::Sqlite,
                name: Some(":memory:".into()),
                readonly,
                ..database::Config::default()
            },
            Privacy::from_config(privacy).expect("privacy builds"),
        )
    }

    fn window() -> Window {
        Window::new(0, None, dbmcp_truncate::Caps::default())
    }

    async fn execute_email(source: &SqliteSource) -> Result<Enforced, ToolError> {
        let mut window = window();
        source
            .execute(
                "SELECT 'jane.doe@example.com' AS email",
                Access::Read,
                source.config.query_timeout,
                &mut window,
            )
            .await
    }

    #[tokio::test]
    async fn execute_redacts_rows_without_rules() {
        let enforced = execute_email(&source_with(false, Some(&privacy::Config::default())))
            .await
            .expect("read runs");
        assert_eq!(enforced.rows.len(), 1);
        let email = enforced.rows[0]["email"].as_str().expect("email is text");
        assert!(email.starts_with("<EMAIL_ADDRESS"), "not redacted: {email}");
        assert_eq!((enforced.rows_affected, enforced.last_insert_id), (0, None));
    }

    #[tokio::test]
    async fn execute_passes_rows_through_with_privacy_off() {
        let enforced = execute_email(&source(false)).await.expect("read runs, not refused");
        assert_eq!(
            enforced.rows,
            vec![serde_json::json!({ "email": "jane.doe@example.com" })]
        );
    }

    #[tokio::test]
    async fn execute_refuses_writes_in_readonly_mode() {
        let source = source(true);
        let mut window = window();
        let error = source
            .execute(
                "CREATE TABLE t (a INTEGER)",
                Access::Write,
                source.config.query_timeout,
                &mut window,
            )
            .await
            .expect_err("write refused");
        assert_matches!(
            error,
            ToolError::Statement(EnforceError::Sql(SqlError::ReadonlyViolation)),
            "{error}"
        );
    }

    fn tool_names(tools: &ToolManager<SqliteSource>) -> Vec<String> {
        let mut names: Vec<String> = tools
            .list_all()
            .into_iter()
            .map(|tool| tool.name.into_owned())
            .collect();
        names.sort();
        names
    }

    #[tokio::test]
    async fn router_exposes_four_tools_in_read_write_mode() {
        assert_eq!(
            tool_names(&source(false).tools()),
            ["explain", "objects", "read", "write"]
        );
    }

    #[tokio::test]
    async fn router_hides_write_in_readonly_mode() {
        assert_eq!(tool_names(&source(true).tools()), ["explain", "objects", "read"]);
    }

    #[tokio::test]
    async fn objects_annotations() {
        let tools = source(false).tools();
        let tool = tools.get("objects").expect("objects registered");

        let annotations = tool.annotations.as_ref().expect("annotations present");
        assert_eq!(annotations.read_only_hint, Some(true));
        assert_eq!(annotations.destructive_hint, Some(false));
        assert_eq!(annotations.idempotent_hint, Some(true));
        assert_eq!(annotations.open_world_hint, Some(false));
    }
}
