//! `PostgreSQL` backend: composes a [`PostgresConnection`] with the MCP tool router.
//!
//! Pools live in [`PostgresConnection`]; tool logic lives in
//! [`operations`](crate::operations).

use dbmcp_policy::{Access, Enforced, Privacy};
use dbmcp_server::types::{
    PinnedExplainRequest, PinnedReadRequest, PinnedWriteRequest, UnpinnedExplainRequest, UnpinnedReadRequest,
    UnpinnedWriteRequest,
};
use dbmcp_server::{Backend, Mode, RouterExt};
use dbmcp_sql::{Connection, SqlError};
use dbmcp_truncate::Window;
use dbmcp_types::database;
use rmcp::handler::server::router::tool::ToolRouter;
use sailfish::TemplateSimple;

use crate::connection::PostgresConnection;
use crate::error::ToolError;

use crate::tools::{ExplainTool, ObjectsTool, ReadTool, WriteTool};
use crate::types::{PinnedObjectsRequest, UnpinnedObjectsRequest};

/// Server instructions for one mode, rendered from `templates/server/instructions.md`.
#[derive(TemplateSimple)]
#[template(path = "server/instructions.md")]
struct Instructions {
    mode: Mode,
}

fn build_instructions(mode: Mode) -> String {
    Instructions { mode }
        .render_once()
        .expect("instructions template renders")
}

/// Builds the tools for the server mode.
fn build_tools(mode: Mode) -> ToolRouter<PostgresBackend> {
    match (mode.readonly, mode.pinned) {
        (true, true) => ToolRouter::new()
            .register::<ObjectsTool, PinnedObjectsRequest>(mode)
            .register::<ReadTool, PinnedReadRequest>(mode)
            .register::<ExplainTool, PinnedExplainRequest>(mode),
        (false, true) => ToolRouter::new()
            .register::<ObjectsTool, PinnedObjectsRequest>(mode)
            .register::<ReadTool, PinnedReadRequest>(mode)
            .register::<ExplainTool, PinnedExplainRequest>(mode)
            .register::<WriteTool, PinnedWriteRequest>(mode),
        (true, false) => ToolRouter::new()
            .register::<ObjectsTool, UnpinnedObjectsRequest>(mode)
            .register::<ReadTool, UnpinnedReadRequest>(mode)
            .register::<ExplainTool, UnpinnedExplainRequest>(mode),
        (false, false) => ToolRouter::new()
            .register::<ObjectsTool, UnpinnedObjectsRequest>(mode)
            .register::<ReadTool, UnpinnedReadRequest>(mode)
            .register::<ExplainTool, UnpinnedExplainRequest>(mode)
            .register::<WriteTool, UnpinnedWriteRequest>(mode),
    }
}

/// `PostgreSQL` database backend.
///
/// Composes one `PostgresConnection` (which owns every pool
/// and the pool initialization logic) with the per-backend MCP tool
/// router.
#[derive(Clone)]
pub struct PostgresBackend {
    pub(crate) config: database::Config,
    pub(crate) connection: PostgresConnection,
    pub(crate) privacy: Privacy,
    instructions: String,
    tools: ToolRouter<Self>,
}

impl std::fmt::Debug for PostgresBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PostgresBackend")
            .field("read_only", &self.config.read_only)
            .field("privacy", &self.privacy)
            .field("connection", &self.connection)
            .finish_non_exhaustive()
    }
}

impl PostgresBackend {
    /// Creates a new `PostgreSQL` backend.
    ///
    /// Constructs the `PostgresConnection` (which builds the
    /// lazy default pool and the per-database pool cache) and the MCP
    /// tool router for `mode`. No network I/O happens here.
    ///
    /// # Panics
    ///
    /// Panics if an instruction or tool description template fails to render.
    #[must_use]
    pub fn new(database: &database::Config, privacy: Privacy, mode: Mode) -> Self {
        Self {
            config: database.clone(),
            connection: PostgresConnection::new(database),
            privacy,
            instructions: build_instructions(mode),
            tools: build_tools(mode),
        }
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
        let rows = self
            .privacy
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
    fn instructions(&self) -> &str {
        &self.instructions
    }

    fn tools(&self) -> &ToolRouter<Self> {
        &self.tools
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
    use super::*;
    use dbmcp_server::Timeout;

    /// Builds the backend with the mode `serve` derives from `database` and `privacy`.
    fn new_backend(database: &database::Config, privacy: Privacy) -> PostgresBackend {
        let mode = Mode {
            readonly: database.read_only,
            pinned: database.name.is_some(),
            rules: privacy.ruled().is_some(),
            masking: privacy.masks(),
            timeout: Timeout::offered(database.query_timeout, database.max_query_timeout),
        };
        PostgresBackend::new(database, privacy, mode)
    }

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
        new_backend(
            &database::Config {
                read_only,
                ..base_config()
            },
            Privacy::default(),
        )
    }

    /// Backend whose config pins a specific database name.
    fn pinned_backend(read_only: bool) -> PostgresBackend {
        new_backend(
            &database::Config {
                read_only,
                name: Some("mydb".into()),
                ..base_config()
            },
            Privacy::default(),
        )
    }

    #[tokio::test]
    async fn backend_exposes_connection_default_db() {
        let backend = new_backend(
            &database::Config {
                name: Some("mydb".into()),
                ..base_config()
            },
            Privacy::default(),
        );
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
        for router in [backend(false).tools, pinned_backend(false).tools] {
            assert_eq!(tool_names(&router), ["explain", "objects", "read", "write"]);
        }
    }

    #[tokio::test]
    async fn router_hides_write_in_read_only_mode() {
        for router in [backend(true).tools, pinned_backend(true).tools] {
            assert_eq!(tool_names(&router), ["explain", "objects", "read"]);
        }
    }

    #[tokio::test]
    async fn objects_is_read_only_and_write_destructive() {
        let router = backend(false).tools;
        let objects = router.get("objects").expect("objects registered");
        let annotations = objects.annotations.as_ref().expect("annotations present");
        assert_eq!(annotations.read_only_hint, Some(true));
        let write = router.get("write").expect("write registered");
        let annotations = write.annotations.as_ref().expect("annotations present");
        assert_eq!(annotations.destructive_hint, Some(true));
    }

    /// Every combination of the mode switches.
    fn modes() -> impl Iterator<Item = Mode> {
        (0..32_u8).map(|bits| Mode {
            readonly: bits & 1 != 0,
            pinned: bits & 2 != 0,
            rules: bits & 4 != 0,
            masking: bits & 8 != 0,
            timeout: (bits & 16 != 0).then_some(Timeout { default: 30, max: 120 }),
        })
    }

    #[test]
    fn texts_name_only_present_tools_and_parameters() {
        for mode in modes() {
            let instructions = build_instructions(mode);
            assert_eq!(
                instructions.contains("This server is read-only."),
                mode.readonly,
                "{mode:?}"
            );
            assert_eq!(
                instructions.contains("A masked value is final."),
                mode.masking,
                "{mode:?}"
            );
            let mut texts = vec![instructions];
            texts.extend(
                build_tools(mode)
                    .list_all()
                    .into_iter()
                    .filter_map(|tool| tool.description.map(std::borrow::Cow::into_owned)),
            );
            let named = |word: &str| texts.iter().any(|text| text.contains(word));
            assert_eq!(named("`write`"), !mode.readonly, "{mode:?}");
            assert_eq!(
                named("`database`") || named("kind=\"database\""),
                !mode.pinned,
                "{mode:?}"
            );
            assert_eq!(named("`timeout`"), mode.timeout.is_some(), "{mode:?}");
            assert_eq!(named("default 30, up to 120."), mode.timeout.is_some(), "{mode:?}");
            assert!(named("`objects`"), "{mode:?}");
        }
    }
}
