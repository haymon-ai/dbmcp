//! `PostgreSQL` source: composes a [`PostgresConnection`] with privacy and mode.

use std::sync::Arc;
use std::time::Duration;

use dbmcp_policy::{Access, Enforced, Privacy};
use dbmcp_source::truncate::caps;
use dbmcp_source::{Mode, Source};
use dbmcp_sql::Connection;
use dbmcp_sql::support::Check;
use dbmcp_truncate::Window;
use dbmcp_types::database;

use crate::ToolError;
use crate::connection::PostgresConnection;

/// `PostgreSQL` source.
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
    /// No network I/O happens here. The driver prefers `PGHOSTADDR` over a host
    /// name; the config loader refuses that pair, a hand-built `database` is not checked.
    #[must_use]
    pub fn new(database: &database::Config, privacy: Privacy, mode: Mode, check: Arc<Check>) -> Self {
        Self {
            config: database.clone(),
            connection: PostgresConnection::new(database, check),
            privacy,
            mode,
        }
    }

    /// Sets the [`grace`](dbmcp_sql::Connection::grace) of the client timeout backstop.
    #[must_use]
    pub fn with_grace(mut self, grace: Duration) -> Self {
        self.connection.grace = grace;
        self
    }

    /// An empty window under the configured caps.
    pub(crate) fn window(&self, skip: u64, take: Option<usize>) -> Window {
        Window::new(
            skip,
            take,
            caps(self.config.max_cell_chars, self.config.max_response_chars),
        )
    }

    /// Runs one query-tool statement into `window`, returning the kept rows redacted.
    ///
    /// With column rules this is [`enforce`](Self::enforce); without them
    /// the window holds rows as JSON objects. A read reports no write counts.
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
