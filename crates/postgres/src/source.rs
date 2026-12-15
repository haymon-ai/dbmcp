//! `PostgreSQL` source: composes a [`PostgresConnection`] with privacy and mode.
//!
//! Pools live in [`PostgresConnection`]; tool logic lives in
//! [`operations`](crate::operations), its MCP tools and instructions in
//! [`mcp`](crate::mcp).

use dbmcp_policy::{Access, Enforced, Privacy};
use dbmcp_source::{Mode, Source};
use dbmcp_sql::Connection;
use dbmcp_truncate::Window;
use dbmcp_types::database;

use crate::connection::PostgresConnection;
use crate::error::ToolError;

/// `PostgreSQL` source.
///
/// Composes one `PostgresConnection` (which owns every pool
/// and the pool initialization logic) with the privacy and mode it serves.
#[derive(Clone)]
pub struct PostgresSource {
    pub(crate) config: database::Config,
    pub(crate) connection: PostgresConnection,
    pub(crate) privacy: Privacy,
    pub(crate) mode: Mode,
}

impl std::fmt::Debug for PostgresSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PostgresSource")
            .field("readonly", &self.config.readonly)
            .field("privacy", &self.privacy)
            .field("connection", &self.connection)
            .finish_non_exhaustive()
    }
}

impl PostgresSource {
    /// Creates a new `PostgreSQL` source.
    ///
    /// Constructs the `PostgresConnection` (which builds the
    /// lazy default pool and the per-database pool cache) and the MCP
    /// tool manager for `mode`. No network I/O happens here.
    #[must_use]
    pub fn new(database: &database::Config, privacy: Privacy, mode: Mode) -> Self {
        Self {
            config: database.clone(),
            connection: PostgresConnection::new(database),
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
    /// mode, [`SqlError::ModeDependent`] for a read while
    /// `standard_conforming_strings` is off, the [`SqlError`] of a failed
    /// statement, [`RedactionError`]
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

impl Source for PostgresSource {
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
    use super::*;
    use dbmcp_mcp::{Features, ToolManager};
    use dbmcp_source::Timeout;

    /// Builds the source with the mode `serve` derives from `database` and `privacy`.
    fn new_source(database: &database::Config, privacy: Privacy) -> PostgresSource {
        let mode = Mode {
            readonly: database.readonly,
            pinned: database.name.is_some(),
            rules: privacy.ruled().is_some(),
            masking: privacy.masks(),
            timeout: Timeout::offered(database.query_timeout, database.max_query_timeout),
        };
        PostgresSource::new(database, privacy, mode)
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

    fn source(readonly: bool) -> PostgresSource {
        new_source(
            &database::Config {
                readonly,
                ..base_config()
            },
            Privacy::default(),
        )
    }

    /// Source whose config pins a specific database name.
    fn pinned_source(readonly: bool) -> PostgresSource {
        new_source(
            &database::Config {
                readonly,
                name: Some("mydb".into()),
                ..base_config()
            },
            Privacy::default(),
        )
    }

    #[tokio::test]
    async fn source_exposes_connection_default_db() {
        let source = new_source(
            &database::Config {
                name: Some("mydb".into()),
                ..base_config()
            },
            Privacy::default(),
        );
        assert_eq!(source.connection.default_database_name(), "mydb");
    }

    fn tool_names(tools: &ToolManager<PostgresSource>) -> Vec<String> {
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
}
