//! `PostgreSQL` backend: composes a [`PostgresConnection`] with the MCP tool router.
//!
//! Pools live in [`PostgresConnection`]; tool logic lives in
//! [`operations`](crate::operations).

use dbmcp_policy::{Access, Enforced};
use dbmcp_privacy::{MaybeRedact, Redactor};
use dbmcp_server::{Backend, ToolRouterExt, ToolSpec};
use dbmcp_sql::{Connection, SqlError};
use dbmcp_truncate::Window;
use dbmcp_types::{database, privacy};
use rmcp::handler::server::router::tool::ToolRouter;

use crate::connection::PostgresConnection;
use crate::error::ToolError;

use crate::tools::{ExplainTool, ObjectsTool, ReadTool, WriteTool};

/// Backend-specific instructions for `PostgreSQL` in read-write mode.
const INSTRUCTIONS: &str = include_str!("../assets/instructions/default.md");

/// Backend-specific instructions for `PostgreSQL` in read-only mode.
const INSTRUCTIONS_READ_ONLY: &str = include_str!("../assets/instructions/read-only.md");

/// Backend-specific instructions when a database name is pinned.
const INSTRUCTIONS_PINNED: &str = include_str!("../assets/instructions/default.pinned.md");

/// Backend-specific instructions for read-only mode with a pinned database.
const INSTRUCTIONS_READ_ONLY_PINNED: &str = include_str!("../assets/instructions/read-only.pinned.md");

/// Declarative tool table: `(tool, pinned, read_only)`.
///
/// Each tool registers as `Tool<true>` when pinned, else `Tool<false>`.
const TOOLS: &[ToolSpec<PostgresBackend>] = &[
    ToolSpec::tool::<ObjectsTool<true>>(true, false),
    ToolSpec::tool::<ObjectsTool<false>>(false, false),
    ToolSpec::tool::<ReadTool<true>>(true, false),
    ToolSpec::tool::<ReadTool<false>>(false, false),
    ToolSpec::tool::<ExplainTool<true>>(true, false),
    ToolSpec::tool::<ExplainTool<false>>(false, false),
    ToolSpec::tool::<WriteTool<true>>(true, true),
    ToolSpec::tool::<WriteTool<false>>(false, true),
];

/// `PostgreSQL` database backend.
///
/// Composes one `PostgresConnection` (which owns every pool
/// and the pool initialization logic) with the per-backend MCP tool
/// router.
#[derive(Clone)]
pub struct PostgresBackend {
    pub(crate) config: database::Config,
    pub(crate) connection: PostgresConnection,
    pub(crate) redactor: Option<Redactor>,
    /// PII settings with column rules; `None` without rules.
    pub(crate) policy: Option<privacy::Config>,
    tool_router: ToolRouter<Self>,
}

impl std::fmt::Debug for PostgresBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PostgresBackend")
            .field("read_only", &self.config.read_only)
            .field("redact_pii", &self.redactor.is_some())
            .field("column_rules", &self.policy.is_some())
            .field("connection", &self.connection)
            .finish_non_exhaustive()
    }
}

impl PostgresBackend {
    /// Creates a new `PostgreSQL` backend.
    ///
    /// Constructs the `PostgresConnection` (which builds the
    /// lazy default pool and the per-database pool cache) and the MCP
    /// tool router. No network I/O happens here.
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
            connection: PostgresConnection::new(database, policy.is_some()),
            redactor: Redactor::from_config(privacy)?,
            policy,
            tool_router: ToolRouter::from_specs(TOOLS, database.read_only, database.name.is_some()),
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
    /// mode, [`SqlError::ModeDependent`] for a read while
    /// `standard_conforming_strings` is off, the [`SqlError`] of a failed
    /// statement, [`SqlError::Redaction`]
    /// when redaction fails, or the errors of [`enforce`](Self::enforce).
    pub(crate) async fn execute(
        &self,
        sql: &str,
        access: Access,
        timeout_secs: u64,
        database: Option<&str>,
        window: &mut Window,
    ) -> Result<Enforced, ToolError> {
        if let Some(policy) = &self.policy {
            return self.enforce(policy, sql, access, timeout_secs, database, window).await;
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

impl Backend for PostgresBackend {
    fn instructions(&self) -> &'static str {
        match (self.config.read_only, self.config.name.is_some()) {
            (false, false) => INSTRUCTIONS,
            (true, false) => INSTRUCTIONS_READ_ONLY,
            (false, true) => INSTRUCTIONS_PINNED,
            (true, true) => INSTRUCTIONS_READ_ONLY_PINNED,
        }
    }

    fn tool_router(&self) -> &ToolRouter<Self> {
        &self.tool_router
    }

    async fn redact_error(&self, message: &str) -> String {
        self.redactor.redact_message(message).await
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
    use super::*;

    fn base_config() -> database::Config {
        database::Config {
            backend: database::Backend::Postgres,
            host: "pg.example.com".into(),
            port: 5433,
            user: "pgadmin".into(),
            password: Some("pgpass".into()),
            name: None,
            ..database::Config::default()
        }
    }

    fn backend(read_only: bool) -> PostgresBackend {
        PostgresBackend::new(
            &database::Config {
                read_only,
                ..base_config()
            },
            None,
        )
        .expect("backend builds in test")
    }

    /// Backend whose config pins a specific database name.
    fn pinned_backend(read_only: bool) -> PostgresBackend {
        PostgresBackend::new(
            &database::Config {
                read_only,
                name: Some("mydb".into()),
                ..base_config()
            },
            None,
        )
        .expect("backend builds in test")
    }

    #[tokio::test]
    async fn backend_exposes_connection_default_db() {
        let backend = PostgresBackend::new(
            &database::Config {
                name: Some("mydb".into()),
                ..base_config()
            },
            None,
        )
        .expect("backend builds in test");
        assert_eq!(backend.connection.default_database_name(), "mydb");
    }

    fn tool_names(router: &ToolRouter<PostgresBackend>) -> Vec<String> {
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
        for router in [backend(false).tool_router, pinned_backend(false).tool_router] {
            assert_eq!(tool_names(&router), ["explain", "objects", "read", "write"]);
        }
    }

    #[tokio::test]
    async fn router_hides_write_in_read_only_mode() {
        for router in [backend(true).tool_router, pinned_backend(true).tool_router] {
            assert_eq!(tool_names(&router), ["explain", "objects", "read"]);
        }
    }

    #[tokio::test]
    async fn objects_is_read_only_and_write_destructive() {
        let router = backend(false).tool_router;
        let objects = router.get("objects").expect("objects registered");
        let annotations = objects.annotations.as_ref().expect("annotations present");
        assert_eq!(annotations.read_only_hint, Some(true));
        let write = router.get("write").expect("write registered");
        let annotations = write.annotations.as_ref().expect("annotations present");
        assert_eq!(annotations.destructive_hint, Some(true));
    }

    #[tokio::test]
    async fn instructions_name_only_registered_tools() {
        for (read_only, instructions) in [
            (false, backend(false).instructions()),
            (true, backend(true).instructions()),
            (false, pinned_backend(false).instructions()),
            (true, pinned_backend(true).instructions()),
        ] {
            assert!(instructions.contains("`objects`"));
            assert_eq!(instructions.contains("`write`"), !read_only);
        }
    }
}
