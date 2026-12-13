//! MySQL/MariaDB backend: composes a [`MysqlConnection`] with the MCP tool router.
//!
//! Pools live in [`MysqlConnection`]; tool logic lives in
//! [`operations`](crate::operations).

use dbmcp_policy::{Access, Enforced, Privacy};
use dbmcp_server::types::{
    PinnedExplainRequest, PinnedReadRequest, PinnedWriteRequest, UnpinnedExplainRequest, UnpinnedReadRequest,
    UnpinnedWriteRequest,
};
use dbmcp_server::{Backend, Mode, RouterExt};
use dbmcp_sql::{Connection, Dialect, SqlError};
use dbmcp_truncate::Window;
use dbmcp_types::database;
use rmcp::handler::server::router::tool::ToolRouter;
use sailfish::TemplateSimple;

use crate::connection::MysqlConnection;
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
fn build_tools(mode: Mode) -> ToolRouter<MysqlBackend> {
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

/// MySQL/MariaDB database backend.
///
/// Composes one `MysqlConnection` (which owns the pool and
/// the pool initialization logic) with the per-backend MCP tool router.
#[derive(Clone)]
pub struct MysqlBackend {
    pub(crate) config: database::Config,
    pub(crate) dialect: Dialect,
    pub(crate) connection: MysqlConnection,
    pub(crate) privacy: Privacy,
    instructions: String,
    tools: ToolRouter<Self>,
}

impl std::fmt::Debug for MysqlBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MysqlBackend")
            .field("read_only", &self.config.read_only)
            .field("privacy", &self.privacy)
            .field("connection", &self.connection)
            .finish_non_exhaustive()
    }
}

impl MysqlBackend {
    /// Creates a new `MySQL` backend.
    ///
    /// Constructs the `MysqlConnection` (which builds the
    /// lazy pool) and the MCP tool router for `mode`. No network I/O happens here.
    ///
    /// # Panics
    ///
    /// Panics if an instruction or tool description template fails to render.
    #[must_use]
    pub fn new(database: &database::Config, privacy: Privacy, mode: Mode) -> Self {
        let dialect = match database.backend {
            database::Backend::Mariadb => Dialect::Mariadb,
            _ => Dialect::Mysql,
        };
        Self {
            config: database.clone(),
            dialect,
            connection: MysqlConnection::new(database),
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
    /// mode, [`SqlError::ModeDependent`] for a read under a session `sql_mode`
    /// or client charset that lexes quotes and escapes unlike the parser,
    /// the [`SqlError`] of a failed statement, [`SqlError::Redaction`]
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

impl Backend for MysqlBackend {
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
    use dbmcp_miniglob::Segment;
    use dbmcp_server::Timeout;
    use dbmcp_types::privacy;
    use std::assert_matches;

    use super::*;

    /// Builds the backend with the mode `serve` derives from `database` and `privacy`.
    fn new_backend(database: &database::Config, privacy: Privacy) -> MysqlBackend {
        let mode = Mode {
            readonly: database.read_only,
            pinned: database.name.is_some(),
            rules: privacy.ruled().is_some(),
            masking: privacy.masks(),
            timeout: Timeout::offered(database.query_timeout, database.max_query_timeout),
        };
        MysqlBackend::new(database, privacy, mode)
    }

    fn base_config() -> database::Config {
        database::Config {
            backend: database::Backend::Mysql,
            host: "db.example.com".into(),
            port: 3307,
            user: "admin".into(),
            password: Some("s3cret".into()),
            name: None,
            ..database::Config::default()
        }
    }

    fn backend(read_only: bool) -> MysqlBackend {
        new_backend(
            &database::Config {
                read_only,
                ..base_config()
            },
            Privacy::default(),
        )
    }

    /// Backend whose config pins a specific database name.
    fn pinned_backend(read_only: bool) -> MysqlBackend {
        new_backend(
            &database::Config {
                read_only,
                name: Some("mydb".into()),
                ..base_config()
            },
            Privacy::default(),
        )
    }

    #[test]
    fn policy_exists_only_with_column_rules() {
        let with = |rules| {
            new_backend(
                &base_config(),
                Privacy::from_config(Some(&privacy::Config {
                    operator: dbmcp_types::privacy::Operator::Mask,
                    rules: privacy::Rules::new(rules),
                    ..privacy::Config::default()
                }))
                .expect("privacy builds"),
            )
        };
        assert!(backend(false).privacy.ruled().is_none());
        assert!(with(Vec::new()).privacy.ruled().is_none());
        let rule = dbmcp_types::privacy::ColumnRule {
            name: "emails".into(),
            item: 0,
            key: ["def", "app", "users", "email"].map(Segment::exact),
            entity: dbmcp_types::privacy::Entity::EmailAddress,
            operator: dbmcp_types::privacy::Operator::Mask,
        };
        assert!(with(vec![rule]).privacy.ruled().is_some());
    }

    fn tool_names(router: &ToolRouter<MysqlBackend>) -> Vec<String> {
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

    #[tokio::test]
    async fn hint_guards_run_whatever_the_backend() {
        use dbmcp_sql::SqlError;

        for kind in [
            database::Backend::Mysql,
            database::Backend::Mariadb,
            database::Backend::Postgres,
            database::Backend::Sqlite,
        ] {
            let backend = new_backend(
                &database::Config {
                    backend: kind,
                    read_only: false,
                    ..base_config()
                },
                Privacy::default(),
            );
            let write = backend
                .write(
                    PinnedWriteRequest {
                        query: "INSERT INTO t VALUES (1) --\u{a0}; USE mydb".into(),
                    },
                    None,
                )
                .await
                .expect_err("unreadable character rejected");
            assert_matches!(
                write,
                ToolError::Sql(SqlError::UnreadableCharacter),
                "{kind:?}: {write}"
            );
            let explain = backend
                .explain(
                    PinnedExplainRequest {
                        query: "SELECT 1 /*!50000 , 2 */".into(),
                        ..PinnedExplainRequest::default()
                    },
                    None,
                )
                .await
                .expect_err("executable comment rejected");
            assert_matches!(
                explain,
                ToolError::Sql(SqlError::ExecutableCommentBlocked),
                "{kind:?}: {explain}"
            );
        }
    }
}
