//! `SQLite` handler: composes a [`SqliteConnection`] with the MCP tool router.
//!
//! Pools live in [`SqliteConnection`]; tool logic lives in
//! [`operations`](crate::operations).

use dbmcp_policy::{Access, Enforced};
use dbmcp_privacy::{MaybeRedact, Redactor};
use dbmcp_server::{PoolFuture, Pools, Server, ToolHandler, ToolRouterExt, ToolSpec, server_info};
use dbmcp_sql::{Connection, SqlError};
use dbmcp_truncate::Window;
use dbmcp_types::{database, privacy};
use rmcp::ServerHandler;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::model::{ErrorData, ServerConfig};

use crate::connection::SqliteConnection;
use crate::tools::{ExplainTool, ObjectsTool, ReadTool, WriteTool};

/// Backend-specific description for `SQLite`.
const DESCRIPTION: &str = "The privacy first MCP server for SQL databases.";

/// Backend-specific instructions for `SQLite` in read-write mode.
const INSTRUCTIONS: &str = include_str!("../assets/instructions/default.md");

/// Backend-specific instructions for `SQLite` in read-only mode.
const INSTRUCTIONS_READ_ONLY: &str = include_str!("../assets/instructions/read-only.md");

/// Declarative tool table: `(tool, pinned, read_only)`.
///
/// `SQLite` has no `database` field, so no tool is pinned.
const TOOLS: &[ToolSpec<SqliteHandler>] = &[
    ToolSpec::tool::<ObjectsTool>(false, false),
    ToolSpec::tool::<ReadTool>(false, false),
    ToolSpec::tool::<ExplainTool>(false, false),
    ToolSpec::tool::<WriteTool>(false, true),
];

/// `SQLite` file-based database handler.
///
/// Composes one `SqliteConnection` (which owns the pool and
/// the pool initialization logic) with the per-backend MCP tool router.
///
/// Serve it through [`Server`]: its own [`ServerHandler`] impl only
/// supplies `get_info`, so served directly it lists and calls no tools.
#[derive(Clone)]
pub struct SqliteHandler {
    pub(crate) config: database::Config,
    pub(crate) connection: SqliteConnection,
    pub(crate) redactor: Option<Redactor>,
    /// PII settings with column rules; `None` without rules.
    pub(crate) policy: Option<privacy::Config>,
    tool_router: ToolRouter<Self>,
}

impl std::fmt::Debug for SqliteHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqliteHandler")
            .field("read_only", &self.config.read_only)
            .field("redact_pii", &self.redactor.is_some())
            .field("column_rules", &self.policy.is_some())
            .field("connection", &self.connection)
            .finish_non_exhaustive()
    }
}

impl SqliteHandler {
    /// Creates a new `SQLite` handler.
    ///
    /// Constructs the `SqliteConnection` (which builds the
    /// lazy pool) and the MCP tool router. No file I/O happens here.
    /// # Errors
    ///
    /// Returns the [`dbmcp_privacy::RedactorInitError`] from
    /// [`dbmcp_privacy::Redactor::from_config`] (fail-closed startup).
    pub fn new(
        database: &database::Config,
        privacy: Option<&privacy::Config>,
    ) -> Result<Self, dbmcp_privacy::RedactorInitError> {
        let policy = privacy.filter(|privacy| !privacy.rules.is_empty()).cloned();
        Ok(Self {
            config: database.clone(),
            connection: SqliteConnection::new(database, policy.is_some()),
            redactor: Redactor::from_config(privacy)?,
            policy,
            tool_router: ToolRouter::from_specs(TOOLS, database.read_only, false),
        })
    }

    /// Runs one query-tool statement into `window`, returning the kept rows redacted.
    ///
    /// With column rules this is [`enforce`](Self::enforce); without them
    /// the window holds rows as JSON objects. A read reports no write counts.
    ///
    /// # Errors
    ///
    /// Returns [`SqlError::ReadOnlyViolation`] for a write in read-only
    /// mode, the [`SqlError`] of a failed statement, [`SqlError::Redaction`]
    /// when redaction fails, or the errors of [`enforce`](Self::enforce).
    pub(crate) async fn execute(
        &self,
        sql: &str,
        access: Access,
        timeout_secs: u64,
        window: &mut Window,
    ) -> Result<Enforced, ErrorData> {
        if let Some(policy) = &self.policy {
            return self.enforce(policy, sql, access, timeout_secs, window).await;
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
        let rows = self
            .redactor
            .redact_rows(std::mem::take(&mut window.items))
            .await
            .map_err(|error| SqlError::Redaction(error.to_string()))?;
        Ok(Enforced {
            rows,
            rows_affected,
            last_insert_id,
        })
    }
}

impl From<SqliteHandler> for Server {
    /// Wraps a [`SqliteHandler`] in the type-erased MCP server.
    fn from(handler: SqliteHandler) -> Self {
        Self::new(handler)
    }
}

impl ToolHandler for SqliteHandler {
    fn tool_router(&self) -> &ToolRouter<Self> {
        &self.tool_router
    }

    fn redact_error(&self, message: &str) -> String {
        self.redactor.redact_message(message)
    }
}

impl Pools for SqliteHandler {
    fn ping(&self) -> PoolFuture<'_, bool> {
        Box::pin(async move { self.connection.ping().await.is_ok() })
    }

    fn shutdown(&self) -> PoolFuture<'_, ()> {
        Box::pin(async move { self.connection.shutdown().await })
    }
}

impl ServerHandler for SqliteHandler {
    fn get_info(&self) -> ServerConfig {
        let mut info = server_info();
        info.server_info.description = Some(DESCRIPTION.into());
        info.instructions = Some(if self.config.read_only {
            INSTRUCTIONS_READ_ONLY.into()
        } else {
            INSTRUCTIONS.into()
        });
        info
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn handler(read_only: bool) -> SqliteHandler {
        handler_with(read_only, None)
    }

    fn handler_with(read_only: bool, privacy: Option<&privacy::Config>) -> SqliteHandler {
        SqliteHandler::new(
            &database::Config {
                backend: database::Backend::Sqlite,
                name: Some(":memory:".into()),
                read_only,
                ..database::Config::default()
            },
            privacy,
        )
        .expect("handler builds in test")
    }

    fn window() -> Window {
        Window::new(0, None, dbmcp_truncate::Caps::default())
    }

    async fn execute_email(handler: &SqliteHandler) -> Result<Enforced, ErrorData> {
        let mut window = window();
        handler
            .execute(
                "SELECT 'jane.doe@example.com' AS email",
                Access::Read,
                handler.config.query_timeout,
                &mut window,
            )
            .await
    }

    #[tokio::test]
    async fn execute_redacts_rows_without_rules() {
        let enforced = execute_email(&handler_with(false, Some(&privacy::Config::default())))
            .await
            .expect("read runs");
        assert_eq!(enforced.rows.len(), 1);
        let email = enforced.rows[0]["email"].as_str().expect("email is text");
        assert!(email.starts_with("<EMAIL_ADDRESS"), "not redacted: {email}");
        assert_eq!((enforced.rows_affected, enforced.last_insert_id), (0, None));
    }

    #[tokio::test]
    async fn execute_passes_rows_through_with_privacy_off() {
        let enforced = execute_email(&handler(false)).await.expect("read runs, not refused");
        assert_eq!(
            enforced.rows,
            vec![serde_json::json!({ "email": "jane.doe@example.com" })]
        );
    }

    #[tokio::test]
    async fn execute_refuses_writes_in_read_only_mode() {
        let handler = handler(true);
        let mut window = window();
        let error = handler
            .execute(
                "CREATE TABLE t (a INTEGER)",
                Access::Write,
                handler.config.query_timeout,
                &mut window,
            )
            .await
            .expect_err("write refused");
        assert_eq!(error, ErrorData::from(SqlError::ReadOnlyViolation));
    }

    fn tool_names(router: &ToolRouter<SqliteHandler>) -> Vec<String> {
        let mut names: Vec<String> = router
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
            tool_names(&handler(false).tool_router),
            ["explain", "objects", "read", "write"]
        );
    }

    #[tokio::test]
    async fn router_hides_write_in_read_only_mode() {
        assert_eq!(tool_names(&handler(true).tool_router), ["explain", "objects", "read"]);
    }

    #[tokio::test]
    async fn instructions_match_read_only_mode() {
        let read_write = handler(false).get_info().instructions.expect("instructions present");
        assert!(read_write.contains("`write`"));
        let read_only = handler(true).get_info().instructions.expect("instructions present");
        assert!(!read_only.contains("`write`"));
    }

    #[tokio::test]
    async fn objects_annotations() {
        let router = handler(false).tool_router;
        let tool = router.get("objects").expect("objects registered");

        let annotations = tool.annotations.as_ref().expect("annotations present");
        assert_eq!(annotations.read_only_hint, Some(true));
        assert_eq!(annotations.destructive_hint, Some(false));
        assert_eq!(annotations.idempotent_hint, Some(true));
        assert_eq!(annotations.open_world_hint, Some(false));
    }
}
