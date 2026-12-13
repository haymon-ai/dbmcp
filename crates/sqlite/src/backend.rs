//! `SQLite` backend: composes a [`SqliteConnection`] with the MCP tool router.
//!
//! Pools live in [`SqliteConnection`]; tool logic lives in
//! [`operations`](crate::operations).

use dbmcp_policy::{Access, Enforced, Privacy};
use dbmcp_server::{Backend, Mode, RouterExt};
use dbmcp_sql::{Connection, SqlError};
use dbmcp_truncate::Window;
use dbmcp_types::database;
use rmcp::handler::server::router::tool::ToolRouter;
use sailfish::TemplateSimple;

use crate::connection::SqliteConnection;
use crate::error::ToolError;
use crate::tools::{ExplainTool, ObjectsTool, ReadTool, WriteTool};
use crate::types::{ExplainRequest, ObjectsRequest, ReadRequest, WriteRequest};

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

/// Builds the tools, without `write` in read-only mode.
fn build_tools(mode: Mode) -> ToolRouter<SqliteBackend> {
    if mode.readonly {
        ToolRouter::new()
            .register::<ObjectsTool, ObjectsRequest>(mode)
            .register::<ReadTool, ReadRequest>(mode)
            .register::<ExplainTool, ExplainRequest>(mode)
    } else {
        ToolRouter::new()
            .register::<ObjectsTool, ObjectsRequest>(mode)
            .register::<ReadTool, ReadRequest>(mode)
            .register::<ExplainTool, ExplainRequest>(mode)
            .register::<WriteTool, WriteRequest>(mode)
    }
}

/// `SQLite` file-based database backend.
///
/// Composes one `SqliteConnection` (which owns the pool and
/// the pool initialization logic) with the per-backend MCP tool router.
#[derive(Clone)]
pub struct SqliteBackend {
    pub(crate) config: database::Config,
    pub(crate) connection: SqliteConnection,
    pub(crate) privacy: Privacy,
    instructions: String,
    tools: ToolRouter<Self>,
}

impl std::fmt::Debug for SqliteBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqliteBackend")
            .field("read_only", &self.config.read_only)
            .field("privacy", &self.privacy)
            .field("connection", &self.connection)
            .finish_non_exhaustive()
    }
}

impl SqliteBackend {
    /// Creates a new `SQLite` backend.
    ///
    /// Constructs the `SqliteConnection` (which builds the
    /// lazy pool) and the MCP tool router for `mode`. No file I/O happens here.
    ///
    /// # Panics
    ///
    /// Panics if an instruction or tool description template fails to render.
    #[must_use]
    pub fn new(database: &database::Config, privacy: Privacy, mode: Mode) -> Self {
        Self {
            config: database.clone(),
            connection: SqliteConnection::new(database),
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
    /// mode, the [`SqlError`] of a failed statement, [`SqlError::Redaction`]
    /// when redaction fails, or the errors of [`enforce`](Self::enforce).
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

impl Backend for SqliteBackend {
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
    use dbmcp_server::Timeout;
    use dbmcp_types::privacy;

    use super::*;
    use std::assert_matches;

    /// Builds the backend with the mode `serve` derives from `database` and `privacy`.
    fn new_backend(database: &database::Config, privacy: Privacy) -> SqliteBackend {
        let mode = Mode {
            readonly: database.read_only,
            pinned: database.name.is_some(),
            rules: privacy.ruled().is_some(),
            masking: privacy.masks(),
            timeout: Timeout::offered(database.query_timeout, database.max_query_timeout),
        };
        SqliteBackend::new(database, privacy, mode)
    }

    fn backend(read_only: bool) -> SqliteBackend {
        backend_with(read_only, None)
    }

    fn backend_with(read_only: bool, privacy: Option<&privacy::Config>) -> SqliteBackend {
        new_backend(
            &database::Config {
                backend: database::Backend::Sqlite,
                name: Some(":memory:".into()),
                read_only,
                ..database::Config::default()
            },
            Privacy::from_config(privacy).expect("privacy builds"),
        )
    }

    fn window() -> Window {
        Window::new(0, None, dbmcp_truncate::Caps::default())
    }

    async fn execute_email(backend: &SqliteBackend) -> Result<Enforced, ToolError> {
        let mut window = window();
        backend
            .execute(
                "SELECT 'jane.doe@example.com' AS email",
                Access::Read,
                backend.config.query_timeout,
                &mut window,
            )
            .await
    }

    #[tokio::test]
    async fn execute_redacts_rows_without_rules() {
        let enforced = execute_email(&backend_with(false, Some(&privacy::Config::default())))
            .await
            .expect("read runs");
        assert_eq!(enforced.rows.len(), 1);
        let email = enforced.rows[0]["email"].as_str().expect("email is text");
        assert!(email.starts_with("<EMAIL_ADDRESS"), "not redacted: {email}");
        assert_eq!((enforced.rows_affected, enforced.last_insert_id), (0, None));
    }

    #[tokio::test]
    async fn execute_passes_rows_through_with_privacy_off() {
        let enforced = execute_email(&backend(false)).await.expect("read runs, not refused");
        assert_eq!(
            enforced.rows,
            vec![serde_json::json!({ "email": "jane.doe@example.com" })]
        );
    }

    #[tokio::test]
    async fn execute_refuses_writes_in_read_only_mode() {
        let backend = backend(true);
        let mut window = window();
        let error = backend
            .execute(
                "CREATE TABLE t (a INTEGER)",
                Access::Write,
                backend.config.query_timeout,
                &mut window,
            )
            .await
            .expect_err("write refused");
        assert_matches!(error, ToolError::Sql(SqlError::ReadOnlyViolation), "{error}");
    }

    fn tool_names(router: &ToolRouter<SqliteBackend>) -> Vec<String> {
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
            tool_names(&backend(false).tools),
            ["explain", "objects", "read", "write"]
        );
    }

    #[tokio::test]
    async fn router_hides_write_in_read_only_mode() {
        assert_eq!(tool_names(&backend(true).tools), ["explain", "objects", "read"]);
    }

    #[tokio::test]
    async fn objects_annotations() {
        let router = backend(false).tools;
        let tool = router.get("objects").expect("objects registered");

        let annotations = tool.annotations.as_ref().expect("annotations present");
        assert_eq!(annotations.read_only_hint, Some(true));
        assert_eq!(annotations.destructive_hint, Some(false));
        assert_eq!(annotations.idempotent_hint, Some(true));
        assert_eq!(annotations.open_world_hint, Some(false));
    }

    /// Every combination of the mode switches.
    fn modes() -> impl Iterator<Item = Mode> {
        (0..32_u8).filter(|bits| bits & 2 == 0).map(|bits| Mode {
            readonly: bits & 1 != 0,
            pinned: true,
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
