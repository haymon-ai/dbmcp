//! MySQL/MariaDB source: composes a [`MysqlConnection`] with privacy and mode.
//!
//! Pools live in [`MysqlConnection`]; tool logic lives in
//! [`operations`](crate::operations), its MCP tools and instructions in
//! [`mcp`](crate::mcp).

use dbmcp_policy::{Access, Enforced, Privacy};
use dbmcp_source::{Mode, Source};
use dbmcp_sql::{Connection, Dialect};
use dbmcp_truncate::Window;
use dbmcp_types::database;

use crate::connection::MysqlConnection;
use crate::error::ToolError;

/// MySQL/MariaDB source.
///
/// Composes one `MysqlConnection` (which owns the pool and
/// the pool initialization logic) with the privacy and mode it serves.
#[derive(Clone)]
pub struct MysqlSource {
    pub(crate) config: database::Config,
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
    /// lazy pool) and stores `mode`. No network I/O happens here.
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
    use dbmcp_miniglob::Segment;
    use dbmcp_policy::EnforceError;
    use dbmcp_source::Timeout;
    use dbmcp_source::types::{ExplainRequest, WriteRequest};
    use dbmcp_types::privacy;
    use std::assert_matches;

    use super::*;

    /// Builds the source with the mode `serve` derives from `database` and `privacy`.
    fn new_source(database: &database::Config, privacy: Privacy) -> MysqlSource {
        let mode = Mode {
            readonly: database.readonly,
            pinned: database.name.is_some(),
            rules: privacy.ruled().is_some(),
            masking: privacy.masks(),
            timeout: Timeout::offered(database.query_timeout, database.max_query_timeout),
        };
        MysqlSource::new(database, privacy, mode)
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

    fn source(readonly: bool) -> MysqlSource {
        new_source(
            &database::Config {
                readonly,
                ..base_config()
            },
            Privacy::default(),
        )
    }

    /// Source whose config pins a specific database name.
    fn pinned_source(readonly: bool) -> MysqlSource {
        new_source(
            &database::Config {
                readonly,
                name: Some("mydb".into()),
                ..base_config()
            },
            Privacy::default(),
        )
    }

    #[test]
    fn policy_exists_only_with_column_rules() {
        let with = |rules| {
            new_source(
                &base_config(),
                Privacy::from_config(Some(&privacy::Config {
                    operator: dbmcp_types::privacy::Operator::Mask,
                    rules: privacy::Rules::new(rules),
                    ..privacy::Config::default()
                }))
                .expect("privacy builds"),
            )
        };
        assert!(source(false).privacy.ruled().is_none());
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

    fn tool_names(tools: &ToolManager<MysqlSource>) -> Vec<String> {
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
        for tools in [source(false).tools(), pinned_source(false).tools()] {
            assert_eq!(tool_names(&tools), ["explain", "objects", "read", "write"]);
        }
    }

    #[tokio::test]
    async fn router_hides_write_in_readonly_mode() {
        for tools in [source(true).tools(), pinned_source(true).tools()] {
            assert_eq!(tool_names(&tools), ["explain", "objects", "read"]);
        }
    }

    #[tokio::test]
    async fn objects_is_readonly_and_write_destructive() {
        let tools = source(false).tools();
        let objects = tools.get("objects").expect("objects registered");
        let annotations = objects.annotations.as_ref().expect("annotations present");
        assert_eq!(annotations.read_only_hint, Some(true));
        let write = tools.get("write").expect("write registered");
        let annotations = write.annotations.as_ref().expect("annotations present");
        assert_eq!(annotations.destructive_hint, Some(true));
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
            let source = new_source(
                &database::Config {
                    backend: kind,
                    readonly: false,
                    ..base_config()
                },
                Privacy::default(),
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
