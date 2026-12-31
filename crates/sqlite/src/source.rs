//! `SQLite` source: composes a [`SqliteConnection`] with privacy and mode.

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
use crate::connection::SqliteConnection;

/// `SQLite` file-based source.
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
    /// No file I/O happens here.
    #[must_use]
    pub fn new(database: &database::Config, privacy: Privacy, mode: Mode, check: Arc<Check>) -> Self {
        Self {
            config: database.clone(),
            connection: SqliteConnection::new(database, check),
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
    use dbmcp_policy::{EnforceError, Process};
    use dbmcp_source::types::WriteRequest;
    use dbmcp_sql::SqlError;
    use dbmcp_types::privacy;

    use super::*;
    use std::assert_matches;

    fn source(readonly: bool) -> SqliteSource {
        source_with(readonly, None)
    }

    fn source_with(readonly: bool, privacy: Option<&privacy::Config>) -> SqliteSource {
        let process = Process::new(privacy).expect("process builds");
        SqliteSource::new(
            &database::Config {
                backend: database::Backend::Sqlite,
                name: Some(":memory:".into()),
                readonly,
                ..database::Config::default()
            },
            Privacy::new(&process, privacy).expect("privacy builds"),
            Mode {
                readonly,
                pinned: true,
                rules: false,
                masking: false,
                timeout: None,
            },
            Arc::default(),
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

    /// Text before `ATTACH` that a tokenizer and `SQLite` could split differently.
    const BEFORE: [&str; 19] = [
        "",
        ";",
        "SELECT 1;",
        "SELECT ';';",
        "SELECT 1 /* /* */;",
        "SELECT $$;",
        "SELECT $a$;",
        "SELECT [a]];",
        "SELECT `a``;",
        "SELECT N'a';",
        "SELECT 1 --\r;",
        "SELECT 1 -- ;\n",
        "SELECT 1 /*",
        "SELECT '",
        "SELECT $a(');",
        "SELECT @a(\");",
        "SELECT :a(');",
        "SELECT #a(');",
        "SELECT $x::a(');",
    ];

    /// Text `SQLite`, sqlx or a tokenizer could read as space.
    const GAPS: [&str; 15] = [
        "", " ", "\t", "\n", "\r", "\x0b", "\x0c", "\u{85}", "\u{a0}", "\u{2028}", "\u{3000}", "\u{feff}", "/**/",
        "--\n", "/*! */",
    ];

    #[tokio::test]
    async fn write_never_attaches_a_database() {
        let source = source(false);
        let mut refused = 0;
        for before in BEFORE {
            for (first, second) in GAPS
                .iter()
                .flat_map(|first| GAPS.iter().map(move |second| (first, second)))
            {
                for attach in [
                    "ATTACH ':memory:' AS other",
                    "attach ':memory:' as other",
                    "ATTACH ':memory:' AS other;--'",
                    "ATTACH ':memory:' AS other;--\"",
                ] {
                    let query = format!("{before}{first}{second}{attach}");
                    let result = source.write(WriteRequest { query: query.clone() }).await;
                    refused += usize::from(matches!(
                        result,
                        Err(ToolError::Statement(EnforceError::Sql(
                            SqlError::AttachBlocked | SqlError::UnreadableCharacter
                        )))
                    ));
                    let mut window = window();
                    let schemas = source
                        .execute(
                            "SELECT name FROM pragma_database_list",
                            Access::Read,
                            source.config.query_timeout,
                            &mut window,
                        )
                        .await
                        .expect("schemas list");
                    assert_eq!(schemas.rows, [serde_json::json!({ "name": "main" })], "{query:?}");
                }
            }
        }
        assert!(refused > 1000, "only {refused} statements reached the ATTACH check");
    }
}
