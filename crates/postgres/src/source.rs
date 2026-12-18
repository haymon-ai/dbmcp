//! `PostgreSQL` source: composes a [`PostgresConnection`] with privacy and mode.
//!
//! Pools live in [`PostgresConnection`], tool logic in [`operations`](crate::operations),
//! MCP wiring in [`mcp`](crate::mcp).

use std::sync::Arc;

use dbmcp_policy::{Access, Enforced, Privacy};
use dbmcp_source::{Mode, Source};
use dbmcp_sql::Connection;
use dbmcp_sql::support::Check;
use dbmcp_truncate::Window;
use dbmcp_types::source;

use crate::connection::PostgresConnection;
use crate::error::ToolError;

/// `PostgreSQL` source.
///
/// Composes one `PostgresConnection` (which owns every pool
/// and the pool initialization logic) with the privacy and mode it serves.
#[derive(Clone)]
pub struct PostgresSource {
    pub(crate) config: source::Config,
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
    /// lazy default pool and the per-database pool cache), whose new connections
    /// report to `check`. No network I/O happens here.
    #[must_use]
    pub fn new(source: &source::Config, privacy: Privacy, mode: Mode, check: Arc<Check>) -> Self {
        Self {
            config: source.clone(),
            connection: PostgresConnection::new(source, check),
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
