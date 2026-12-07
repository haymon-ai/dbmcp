//! `SQLite` connection: pool ownership, initialization, and [`Connection`] impl.
//!
//! Owns the single lazy [`SqlitePool`] used by [`SqliteBackend`](crate::SqliteBackend).
//! `SQLite` is a single-file, single-writer backend; the pool is fixed
//! at one connection. In read-only mode the file is opened with
//! `SQLITE_OPEN_READONLY`, so `SQLite` itself rejects every write.
//! A progress handler interrupts statements that outlive the query timeout.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use dbmcp_sql::SqlError;
use dbmcp_sql::support::{self, Line};
use dbmcp_sql::{Connection, Dialect};
use dbmcp_types::database;
use futures_util::TryStreamExt as _;
use serde_json::Value;
use sqlparser::ast::Statement;
use sqlparser::parser::Parser;
use sqlx::ConnectOptions;
use sqlx::sqlite::{SqliteArguments, SqliteConnectOptions, SqlitePool, SqliteQueryResult};
use sqlx::{Executor as _, SqlStr};
use sqlx_json::RowExt as _;
use tracing::{debug, info, warn};

use crate::queries;

/// Virtual machine instructions `SQLite` runs between deadline checks.
const PROGRESS_OPS: i32 = 1000;

/// Owns the lazy `SQLite` pool and the logic that builds it.
#[derive(Clone)]
pub(crate) struct SqliteConnection {
    config: database::Config,
    pool: SqlitePool,
}

impl std::fmt::Debug for SqliteConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqliteConnection").finish_non_exhaustive()
    }
}

impl SqliteConnection {
    /// Builds the connection and its lazy pool.
    ///
    /// `rules` tells whether `privacy.rules` exist, for the version tier warning.
    pub(crate) fn new(config: &database::Config, rules: bool) -> Self {
        info!("SQLite lazy connection pool created");

        Self {
            config: config.clone(),
            pool: create_lazy_pool(config, rules),
        }
    }

    /// Closes the single pool, awaiting a clean shutdown.
    ///
    /// Idempotent — `SqlitePool::close` is safe to call more than once.
    pub(crate) async fn shutdown(&self) {
        self.pool.close().await;
    }
}

impl Connection for SqliteConnection {
    type DB = sqlx::Sqlite;

    async fn pool(&self, _target: Option<&str>) -> Result<sqlx::Pool<Self::DB>, SqlError> {
        Ok(self.pool.clone())
    }

    fn query_timeout(&self) -> u64 {
        self.config.query_timeout
    }

    fn read_only(&self) -> bool {
        self.config.read_only
    }

    fn is_timeout(error: &sqlx::Error) -> bool {
        // Only the progress handler set by `set_timeout` interrupts statements.
        error
            .as_database_error()
            .and_then(sqlx::error::DatabaseError::code)
            .is_some_and(|code| code == "9") // SQLITE_INTERRUPT
    }

    /// Reads the rowid `SQLite` keeps from the connection's last insert.
    async fn insert_baseline(conn: &mut sqlx::SqliteConnection) -> Result<Option<i64>, sqlx::Error> {
        queries::session::last_insert_rowid(conn).await.map(Some)
    }

    /// Counts only the statements that set the change count and rowid.
    ///
    /// `SQLite` keeps both per connection, so other statements still report
    /// earlier values. An `INSERT` that changed rows can also leave the rowid
    /// as it was: an insert into a `WITHOUT ROWID` table, or an upsert that
    /// only updated. With a `baseline`, such an `INSERT` reports no rowid:
    /// each rowid must differ from the rowid before its statement, `baseline`
    /// for the first one. A new rowid equal to the earlier one is left out too.
    /// Without a `baseline`, every `INSERT` that changed rows reports its
    /// rowid. Unparsable SQL reports `0`.
    fn counts(sql: &str, results: &[SqliteQueryResult], baseline: Option<i64>) -> (u64, Option<u64>) {
        let statements = Parser::parse_sql(Dialect::Sqlite.parser(), sql).unwrap_or_default();
        let mut rows_affected = 0;
        let mut last_insert_id = None;
        let mut before = baseline;
        for (statement, result) in statements.iter().zip(results) {
            let rowid = result.last_insert_rowid();
            match statement {
                Statement::Insert(_) if result.rows_affected() > 0 => {
                    rows_affected += result.rows_affected();
                    last_insert_id = (before != Some(rowid)).then(|| u64::try_from(rowid).ok()).flatten();
                }
                Statement::Update(_) | Statement::Delete(_) => rows_affected += result.rows_affected(),
                _ => {}
            }
            if baseline.is_some() {
                before = Some(rowid);
            }
        }
        (rows_affected, last_insert_id)
    }

    /// Fetches under `PRAGMA query_only`: `SQLite` has no read-only transactions.
    ///
    /// A file opened read-only needs no pragma. Otherwise the pool's
    /// `before_acquire` hook switches `query_only` off again before the
    /// connection's next use.
    async fn fetch_read_only(
        &self,
        conn: &mut sqlx::SqliteConnection,
        query: (SqlStr, Option<SqliteArguments>),
        mut sink: impl FnMut(Value) + Send,
    ) -> Result<(), sqlx::Error> {
        if !self.read_only() {
            queries::session::query_only(&mut *conn, true).await?;
        }
        let mut rows = conn.fetch(query);
        while let Some(row) = rows.try_next().await? {
            sink(row.to_object());
        }
        Ok(())
    }

    async fn session_id(&self, _conn: &mut sqlx::SqliteConnection) -> Result<Option<u64>, sqlx::Error> {
        Ok(None)
    }

    /// Installs a progress handler that interrupts statements after `limit`.
    ///
    /// Reinstalled before every statement, replacing the previous deadline.
    /// The handler stays on the connection afterwards, so every statement
    /// must run through the timeout wrapper. It runs on the driver's worker
    /// thread, so it reads the system clock rather than tokio time.
    async fn set_timeout(&self, conn: &mut sqlx::SqliteConnection, limit: Duration) -> Result<(), sqlx::Error> {
        let start = std::time::Instant::now();
        conn.lock_handle()
            .await?
            .set_progress_handler(PROGRESS_OPS, move || start.elapsed() < limit);
        Ok(())
    }

    async fn kill(_conn: &mut sqlx::SqliteConnection, _id: u64) -> Result<(), sqlx::Error> {
        // Unreachable: `session_id` returns no id, so nothing is ever killed.
        Ok(())
    }
}
/// Creates a lazy `SQLite` pool from a [`database::Config`].
///
/// Forces `max_connections` to 1 — `SQLite` is a single-writer backend.
/// Opens the file read-only when `config.read_only` is set, backing the
/// statement filter at the database: `SQLite` has no read-only transactions.
/// Otherwise switches `query_only` off on every acquire, undoing
/// [`fetch_read_only`](Connection::fetch_read_only). Also warns once when
/// the library is outside Supported; that check never fails the connection.
fn create_lazy_pool(config: &database::Config, rules: bool) -> SqlitePool {
    let conn_ops = SqliteConnectOptions::new()
        .filename(config.name.as_deref().unwrap_or_default())
        .read_only(config.read_only)
        .disable_statement_logging();
    let mut pool_ops = sqlx::pool::PoolOptions::new()
        .max_connections(1)
        .min_connections(database::Config::DEFAULT_MIN_CONNECTIONS)
        .idle_timeout(Duration::from_secs(database::Config::DEFAULT_IDLE_TIMEOUT_SECS))
        .max_lifetime(Duration::from_secs(database::Config::DEFAULT_MAX_LIFETIME_SECS));

    if !config.read_only {
        pool_ops = pool_ops.before_acquire(|conn, _meta| {
            Box::pin(async move {
                queries::session::query_only(&mut *conn, false).await?;
                Ok(true)
            })
        });
    }

    if let Some(timeout) = config.connection_timeout {
        pool_ops = pool_ops.acquire_timeout(Duration::from_secs(timeout));
    }
    let backend = config.backend;
    let checked = Arc::new(AtomicBool::new(false));
    pool_ops = pool_ops.after_connect(move |conn, _meta| {
        let checked = Arc::clone(&checked);
        Box::pin(async move {
            if checked.load(Ordering::Acquire) {
                return Ok(());
            }
            let Ok(version) = queries::session::version(&mut *conn).await else {
                debug!("could not read the SQLite version; checking again on the next connection");
                return Ok(());
            };
            if checked.swap(true, Ordering::AcqRel) {
                return Ok(());
            }
            let Some(line) = Line::parse(&version) else {
                debug!("could not parse the SQLite version; skipping the version tier check");
                return Ok(());
            };
            let tier = support::classify(backend, line, None, false);
            support::observe(backend, line, &tier);
            if let Some(warning) = tier.warning(rules) {
                warn!("{warning}");
            }
            Ok(())
        })
    });

    pool_ops.connect_lazy_with(conn_ops)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    /// Counts rows of an endless recursive CTE; only a timeout stops it.
    const ENDLESS: &str = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT COUNT(*) FROM c";

    fn base_config() -> database::Config {
        database::Config {
            backend: database::Backend::Sqlite,
            name: Some("test.db".into()),
            ..database::Config::default()
        }
    }

    #[tokio::test]
    async fn create_lazy_pool_returns_idle_pool() {
        let pool = create_lazy_pool(&base_config(), false);
        assert_eq!(pool.size(), 0, "pool should be lazy (no connections yet)");
    }

    #[tokio::test]
    async fn bundled_sqlite_is_supported() {
        let pool = create_lazy_pool(
            &database::Config {
                name: Some(":memory:".into()),
                ..base_config()
            },
            false,
        );
        let version: String = sqlx::query_scalar("SELECT sqlite_version()")
            .fetch_one(&pool)
            .await
            .expect("read sqlite_version()");
        let line = Line::parse(&version).expect("parse sqlite_version()");
        assert!(
            support::supported(database::Backend::Sqlite).contains(&line),
            "bundled SQLite {version} is missing from the Supported list"
        );
    }

    #[tokio::test]
    async fn ping_succeeds_on_memory_db() {
        let connection = SqliteConnection::new(
            &database::Config {
                name: Some(":memory:".into()),
                ..base_config()
            },
            false,
        );
        connection.ping().await.expect("in-memory database answers");
    }

    #[tokio::test]
    async fn ping_succeeds_while_connection_busy() {
        let connection = SqliteConnection::new(
            &database::Config {
                name: Some(":memory:".into()),
                ..base_config()
            },
            false,
        );
        let _busy = connection.pool.acquire().await.expect("acquire the single connection");
        tokio::time::timeout(Duration::from_millis(500), connection.ping())
            .await
            .expect("ping must not wait for the busy connection")
            .expect("busy connection counts as ready");
    }

    #[tokio::test]
    async fn ping_fails_on_missing_file() {
        let connection = SqliteConnection::new(
            &database::Config {
                name: Some("/nonexistent-dbmcp-dir/missing.db".into()),
                ..base_config()
            },
            false,
        );
        assert!(connection.ping().await.is_err(), "missing file must not ping");
    }

    #[tokio::test]
    async fn read_only_connection_rejects_writes() {
        let connection = SqliteConnection::new(
            &database::Config {
                name: Some(":memory:".into()),
                read_only: true,
                ..base_config()
            },
            false,
        );
        let error = connection
            .execute_json("CREATE TABLE t (id INTEGER)", None, 0, |_| {})
            .await
            .expect_err("read-only connection must reject writes");
        assert_matches!(error, SqlError::ReadOnlyViolation, "unexpected error: {error}");
    }

    #[tokio::test]
    async fn read_json_rejects_writes_in_read_write_mode() {
        let connection = memory_with_table().await;
        let error = connection
            .read_json("INSERT INTO t (a) VALUES (1) RETURNING id", None, 0, |_| {})
            .await
            .expect_err("read_json must reject writes");
        assert!(error.to_string().contains("readonly"), "unexpected error: {error}");
        connection
            .execute_json("INSERT INTO t (a) VALUES (2)", None, 0, |_| {})
            .await
            .expect("query_only is switched off after the read");
    }

    #[tokio::test]
    async fn read_json_switches_query_only_off_after_timeout() {
        let connection = memory_with_table().await;
        let error = connection
            .read_json(ENDLESS, None, 1, |_| {})
            .await
            .expect_err("endless read must time out");
        assert_matches!(error, SqlError::QueryTimeout { .. }, "unexpected error: {error}");
        connection
            .execute_json("INSERT INTO t (a) VALUES (1)", None, connection.query_timeout(), |_| {})
            .await
            .expect("query_only is switched off after the timed-out read");
    }

    #[tokio::test]
    async fn dropped_read_leaves_no_query_only_behind() {
        let connection = memory_with_table().await;
        // Drop the read mid-statement.
        let _ = tokio::time::timeout(
            Duration::from_millis(200),
            connection.read_json(ENDLESS, None, 1, |_| {}),
        )
        .await;
        tokio::time::timeout(
            Duration::from_secs(10),
            connection.execute_json("INSERT INTO t (a) VALUES (1)", None, connection.query_timeout(), |_| {}),
        )
        .await
        .expect("connection must come back")
        .expect("before_acquire switches query_only off");
    }

    #[tokio::test]
    async fn fetch_scalar_returns_first_column_of_every_row() {
        let connection = memory_with_table().await;
        connection
            .execute_json("INSERT INTO t (id, a) VALUES (10, 1), (20, 2)", None, 0, |_| {})
            .await
            .expect("insert rows");
        let values: Vec<i64> = connection
            .fetch_scalar(sqlx::query("SELECT a, id FROM t WHERE a <= ? ORDER BY a").bind(2), None)
            .await
            .expect("fetch_scalar runs");
        assert_eq!(values, vec![1, 2]);
    }

    #[tokio::test]
    async fn read_json_reads_in_read_only_mode() {
        let connection = SqliteConnection::new(
            &database::Config {
                name: Some(":memory:".into()),
                read_only: true,
                ..base_config()
            },
            false,
        );
        let mut rows = Vec::new();
        connection
            .read_json("SELECT 1 AS v", None, 0, |row| rows.push(row))
            .await
            .expect("reads still work");
        assert_eq!(rows, vec![serde_json::json!({"v": 1})]);
    }

    #[tokio::test]
    async fn read_json_rejects_writes_in_read_only_mode() {
        // Without `query_only`, only the read-only file stops this write.
        let connection = SqliteConnection::new(
            &database::Config {
                name: Some(":memory:".into()),
                read_only: true,
                ..base_config()
            },
            false,
        );
        let error = connection
            .read_json("CREATE TABLE t (id INTEGER)", None, 0, |_| {})
            .await
            .expect_err("read-only file must reject writes");
        assert!(error.to_string().contains("readonly"), "unexpected error: {error}");
    }

    /// Counts an endless recursive CTE, asserting `SQLite` stops it at the 1 s timeout.
    async fn assert_endless_times_out(connection: &SqliteConnection) {
        let result = tokio::time::timeout(
            Duration::from_secs(10),
            connection.read_json(ENDLESS, None, connection.query_timeout(), |_| {}),
        )
        .await
        .expect("statement must stop before the test deadline");
        match result.expect_err("endless statement must time out") {
            // At least 1 s: no stale deadline. Well under the 6 s backstop: SQLite stopped it.
            SqlError::QueryTimeout { elapsed_secs, .. } => {
                assert!((0.9..3.0).contains(&elapsed_secs), "elapsed {elapsed_secs}");
            }
            other => panic!("expected QueryTimeout, got: {other}"),
        }
    }

    #[tokio::test]
    async fn timed_out_statement_stops_and_frees_connection() {
        let connection = SqliteConnection::new(
            &database::Config {
                name: Some(":memory:".into()),
                query_timeout: 1,
                ..base_config()
            },
            false,
        );
        assert_endless_times_out(&connection).await;
        // Each statement gets a fresh deadline.
        assert_endless_times_out(&connection).await;
        let mut rows = Vec::new();
        tokio::time::timeout(
            Duration::from_secs(1),
            connection.read_json("SELECT 1 AS v", None, connection.query_timeout(), |row| rows.push(row)),
        )
        .await
        .expect("connection must be free right after the timeout")
        .expect("fast query succeeds");
        assert_eq!(rows, vec![serde_json::json!({"v": 1})]);
    }

    #[tokio::test]
    async fn shutdown_is_noop_and_idempotent_on_lazy_pool() {
        let connection = SqliteConnection::new(&base_config(), false);
        connection.shutdown().await;
        connection.shutdown().await;
    }

    /// Opens a writable in-memory database holding table `t`.
    ///
    /// The pool's single connection keeps the change count and rowid
    /// between statements, as in production.
    async fn memory_with_table() -> SqliteConnection {
        let connection = SqliteConnection::new(
            &database::Config {
                name: Some(":memory:".into()),
                read_only: false,
                ..base_config()
            },
            false,
        );
        connection
            .execute_json("CREATE TABLE t (id INTEGER PRIMARY KEY, a INTEGER)", None, 0, |_| {})
            .await
            .expect("create table");
        connection
    }

    async fn counts(connection: &SqliteConnection, sql: &str) -> (u64, Option<u64>) {
        connection
            .execute_json(sql, None, connection.query_timeout(), |_| {})
            .await
            .expect(sql)
    }

    #[tokio::test]
    async fn execute_json_reports_insert_changes_and_rowid() {
        let connection = memory_with_table().await;
        assert_eq!(
            counts(&connection, "INSERT INTO t (a) VALUES (1), (2)").await,
            (2, Some(2))
        );
    }

    #[tokio::test]
    async fn execute_json_counts_replace_as_insert() {
        let connection = memory_with_table().await;
        counts(&connection, "INSERT INTO t (id, a) VALUES (3, 1)").await;
        assert_eq!(
            counts(&connection, "REPLACE INTO t (id, a) VALUES (3, 9)").await,
            (1, Some(3))
        );
    }

    #[tokio::test]
    async fn execute_json_reports_update_and_delete_without_stale_rowid() {
        let connection = memory_with_table().await;
        counts(&connection, "INSERT INTO t (a) VALUES (1), (2)").await;
        assert_eq!(counts(&connection, "UPDATE t SET a = 5").await, (2, None));
        assert_eq!(counts(&connection, "DELETE FROM t").await, (2, None));
    }

    #[tokio::test]
    async fn execute_json_reports_no_rowid_for_noop_upsert() {
        let connection = memory_with_table().await;
        counts(&connection, "INSERT INTO t (id, a) VALUES (1, 1)").await;
        assert_eq!(
            counts(
                &connection,
                "INSERT INTO t (id, a) VALUES (1, 1) ON CONFLICT DO NOTHING"
            )
            .await,
            (0, None)
        );
    }

    #[tokio::test]
    async fn execute_json_ignores_stale_counters_after_schema_change() {
        let connection = memory_with_table().await;
        counts(&connection, "INSERT INTO t (a) VALUES (1)").await;
        assert_eq!(counts(&connection, "CREATE TABLE u (b INTEGER)").await, (0, None));
    }

    #[tokio::test]
    async fn execute_json_pairs_statements_with_results() {
        let connection = memory_with_table().await;
        let sql = "INSERT INTO t (a) VALUES (1); CREATE TABLE u (b INTEGER); UPDATE t SET a = 3";
        assert_eq!(counts(&connection, sql).await, (2, Some(1)));
    }

    #[tokio::test]
    async fn execute_json_reports_zero_for_unparsable_sql() {
        let connection = memory_with_table().await;
        counts(&connection, "INSERT INTO t (a) VALUES (1)").await;
        // Valid SQLite that sqlparser rejects.
        assert_eq!(
            counts(&connection, "DELETE FROM t WHERE a ISNULL OR a = 1").await,
            (0, None)
        );
    }

    /// Runs each of `setup` with `execute_json`, then `sql` with `execute_checked`.
    async fn checked_insert_id(setup: &[&str], sql: &str) -> Option<u64> {
        let connection = memory_with_table().await;
        for statement in setup {
            counts(&connection, statement).await;
        }
        connection
            .with_connection(sql, None, 0, async |conn| {
                SqliteConnection::execute_checked::<sqlx::Error>(conn, sql, |_, _| Ok(()), &mut |_| {}).await
            })
            .await
            .expect(sql)
            .2
    }

    #[tokio::test]
    async fn execute_checked_reports_the_rowid_of_its_insert() {
        let setup = ["INSERT INTO t (a) VALUES (1)"];
        assert_eq!(checked_insert_id(&setup, "INSERT INTO t (a) VALUES (2)").await, Some(2));
    }

    #[tokio::test]
    async fn execute_checked_hides_the_rowid_left_by_an_earlier_insert() {
        let setup = [
            "INSERT INTO t (id, a) VALUES (424242, 1)",
            "CREATE TABLE w (k INTEGER PRIMARY KEY, a INTEGER) WITHOUT ROWID",
            "CREATE TABLE u (id INTEGER PRIMARY KEY, n TEXT)",
            "INSERT INTO u (id, n) VALUES (1, 'x')",
            "INSERT INTO t (id, a) VALUES (424243, 1)",
        ];
        for sql in [
            "INSERT INTO w (k, a) VALUES (1, 1)",
            "INSERT INTO u (id, n) VALUES (1, 'z') ON CONFLICT(id) DO UPDATE SET n = 'z'",
            "INSERT INTO t (a) VALUES (1); INSERT INTO w (k, a) VALUES (2, 2)",
        ] {
            assert_eq!(checked_insert_id(&setup, sql).await, None, "{sql}");
        }
    }

    #[tokio::test]
    async fn execute_json_returns_returning_rows() {
        let connection = memory_with_table().await;
        let mut rows = Vec::new();
        let (rows_affected, last_insert_id) = connection
            .execute_json(
                "INSERT INTO t (a) VALUES (7) RETURNING a",
                None,
                connection.query_timeout(),
                |row| rows.push(row),
            )
            .await
            .expect("insert returning");
        assert_eq!(rows, vec![serde_json::json!({"a": 7})]);
        assert_eq!((rows_affected, last_insert_id), (1, Some(1)));
    }
}
