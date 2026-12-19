//! Connection abstraction shared across database backends.
//!
//! Defines [`Connection`] — the single trait every backend implements.
//! Backends provide pool resolution, timeout config, and timeout hooks;
//! default method implementations handle query execution.

use crate::SqlError;
use futures_util::TryStreamExt as _;
use serde_json::Value;
use sqlx::{AssertSqlSafe, Decode, Either, Execute, Executor, FromRow, Row, SqlSafeStr, SqlStr, Type};
use sqlx_json::RowExt;

/// Per-backend counts of a statement result, which [`Connection::counts`] folds.
pub use sqlx_json::QueryResult;

use crate::timeout::execute_with_timeout;

/// Splits a query into its SQL text and bound arguments for safe execution.
///
/// Lets [`Connection`] query methods accept either a bindless `&str` — wrapped
/// as [`sqlx::AssertSqlSafe`] and run through the unprepared text protocol — or a
/// parameterized `sqlx::query(..).bind(..)` value, without callers writing the
/// wrapper at every call site. Callers remain responsible for ensuring bindless
/// strings carry no injection (via read-only validation and identifier quoting).
///
/// The returned [`SqlStr`] owns its text, so no input borrow escapes. The
/// `(SqlStr, Option<_>)` pair is itself an [`sqlx::Execute`] value: a `None`
/// argument set routes through the unprepared text protocol, `Some` through a
/// prepared statement.
pub trait IntoSafeQuery<DB: sqlx::Database> {
    /// Returns the SQL text and the bound arguments, if any.
    ///
    /// # Errors
    ///
    /// [`SqlError::Query`] — extracting bound arguments failed.
    fn into_sql_and_args(self) -> Result<(SqlStr, Option<DB::Arguments>), SqlError>;
}

impl<DB: sqlx::Database> IntoSafeQuery<DB> for &str {
    fn into_sql_and_args(self) -> Result<(SqlStr, Option<DB::Arguments>), SqlError> {
        Ok((AssertSqlSafe(self).into_sql_str(), None))
    }
}

impl<DB: sqlx::Database, A> IntoSafeQuery<DB> for sqlx::query::Query<'_, DB, A>
where
    A: Send + sqlx::IntoArguments<DB>,
{
    fn into_sql_and_args(mut self) -> Result<(SqlStr, Option<DB::Arguments>), SqlError> {
        let arguments = self.take_arguments().map_err(|e| SqlError::Query(e.to_string()))?;
        Ok((self.sql(), arguments))
    }
}

/// Unified query surface every backend uses.
///
/// Backends supply the [`DB`](Connection::DB) type, [`pool`](Connection::pool),
/// [`query_timeout`](Connection::query_timeout), and the timeout hooks
/// [`is_timeout`](Connection::is_timeout), [`session_id`](Connection::session_id),
/// [`set_timeout`](Connection::set_timeout), and [`kill`](Connection::kill),
/// plus their [`readonly`](Connection::readonly) mode, and receive default
/// implementations for query execution. They may override
/// [`fetch_readonly`](Connection::fetch_readonly) when they lack read-only
/// transactions, and [`counts`](Connection::counts) when their query results
/// do not describe their own statement.
///
/// Query methods accept any [`IntoSafeQuery`] value: a bindless `&str` (run
/// through the unprepared text protocol, which some `MySQL` statements need)
/// or a parameterized `sqlx::query(sql).bind(...)` value (run as a
/// prepared statement).
///
/// # Errors
///
/// Query methods may return:
///
/// - [`SqlError::Connection`] — the underlying driver failed.
/// - [`SqlError::QueryTimeout`] — the query exceeded the configured timeout.
#[allow(async_fn_in_trait)]
pub trait Connection: Send + Sync + 'static
where
    for<'c> &'c mut <Self::DB as sqlx::Database>::Connection: Executor<'c, Database = Self::DB>,
    usize: sqlx::ColumnIndex<<Self::DB as sqlx::Database>::Row>,
    <Self::DB as sqlx::Database>::Row: RowExt,
    <Self::DB as sqlx::Database>::QueryResult: sqlx_json::QueryResult,
{
    /// The sqlx database driver type (e.g. `sqlx::MySql`).
    type DB: sqlx::Database;

    /// Whether a connection that ran a write is closed instead of returned to the pool.
    ///
    /// For backends whose pool cannot reset what a write left in the
    /// session (variables, temporary tables, transactions, locks).
    const CLOSE_AFTER_WRITE: bool = false;

    /// Resolves the connection pool for the given target database.
    ///
    /// Pools connect lazily, so connection failures surface from the query methods.
    async fn pool(&self, target: Option<&str>) -> sqlx::Pool<Self::DB>;

    /// Returns the configured query timeout in seconds (`0` = disabled).
    fn query_timeout(&self) -> u64;

    /// Returns whether this connection runs in read-only mode.
    ///
    /// In read-only mode [`execute_json`](Connection::execute_json) refuses to run.
    /// [`read_json`](Connection::read_json) refuses writes in every mode.
    fn readonly(&self) -> bool;

    /// Returns whether `error` is this backend's own statement timeout.
    fn is_timeout(error: &sqlx::Error) -> bool;

    /// Reads the server session id of `conn`; `None` means no session to kill.
    ///
    /// Without a session id, a timed-out statement is not killed.
    ///
    /// # Errors
    ///
    /// Returns the driver error if the lookup fails.
    async fn session_id(&self, conn: &mut <Self::DB as sqlx::Database>::Connection)
    -> Result<Option<u64>, sqlx::Error>;

    /// Arms the backend's own statement timeout on `conn`, stopping statements after `limit`.
    ///
    /// # Errors
    ///
    /// Returns the driver error if arming the timeout fails.
    async fn set_timeout(
        &self,
        conn: &mut <Self::DB as sqlx::Database>::Connection,
        limit: std::time::Duration,
    ) -> Result<(), sqlx::Error>;

    /// Cancels the statement running on session `id`, sent over a one-off `conn`.
    ///
    /// # Errors
    ///
    /// Returns the driver error if cancelling fails.
    fn kill(
        conn: &mut <Self::DB as sqlx::Database>::Connection,
        id: u64,
    ) -> impl Future<Output = Result<(), sqlx::Error>> + Send;

    /// Reads why `conn` lexes SQL unlike the parser, if it does; the default never does.
    ///
    /// Hook behind [`fetch_readonly`](Connection::fetch_readonly), run
    /// inside its read-only transaction just before the statement. Under a
    /// session setting that reads quotes or escapes unlike the parser
    /// (`MySQL` `NO_BACKSLASH_ESCAPES`, `PostgreSQL`
    /// `standard_conforming_strings = off`), one statement to the parser can
    /// be several to the server, and a later one could end the transaction.
    ///
    /// # Errors
    ///
    /// Returns the driver error if reading the settings fails.
    async fn lexing_mismatch(
        &self,
        _conn: &mut <Self::DB as sqlx::Database>::Connection,
    ) -> Result<Option<String>, sqlx::Error> {
        Ok(None)
    }

    /// Reads every row of `query` on `conn` into `sink`; the database rejects writes.
    ///
    /// Hook behind [`read_json`](Connection::read_json). Each row reaches
    /// `sink` as JSON as soon as the driver yields it, and the stream is
    /// read to the end. The default runs `query` in a
    /// `START TRANSACTION READ ONLY` transaction and rolls it back; when
    /// [`lexing_mismatch`](Connection::lexing_mismatch) reports a reason
    /// first, it returns that reason without running `query`.
    /// Backends without read-only transactions override it.
    ///
    /// # Errors
    ///
    /// Returns the driver error, including writes the database rejected.
    async fn fetch_readonly(
        &self,
        conn: &mut <Self::DB as sqlx::Database>::Connection,
        query: (SqlStr, Option<<Self::DB as sqlx::Database>::Arguments>),
        mut sink: impl FnMut(Value) + Send,
    ) -> Result<Option<String>, sqlx::Error> {
        let mut tx = sqlx::Connection::begin_with(conn, SqlStr::from_static("START TRANSACTION READ ONLY")).await?;
        if let Some(reason) = self.lexing_mismatch(&mut tx).await? {
            tx.rollback().await?;
            return Ok(Some(reason));
        }
        {
            let mut rows = (&mut *tx).fetch(query);
            while let Some(row) = rows.try_next().await? {
                sink(row.to_object());
            }
        }
        tx.rollback().await?;
        Ok(None)
    }

    /// Checks that the default database answers `SELECT 1`.
    ///
    /// Succeeds without a query while every pooled connection is busy:
    /// a ping would otherwise queue behind long-running queries and fail
    /// a healthy server. How often and how long callers ping (rate limit,
    /// deadline, shutdown) is the caller's policy, not this method's.
    ///
    /// # Errors
    ///
    /// See trait-level documentation.
    async fn ping(&self) -> Result<(), SqlError> {
        let pool = self.pool(None).await;
        if pool.size() > 0 && pool.num_idle() == 0 {
            return Ok(());
        }
        execute_with_timeout(
            self,
            None,
            self.query_timeout(),
            false,
            "SELECT 1",
            async |conn, query| conn.execute(query).await.map(|_| ()),
        )
        .await
    }

    /// Runs a statement, feeding its rows to `sink`; returns affected rows and insert id.
    ///
    /// One execution yields both the returned rows (e.g. `RETURNING`) and
    /// the counts, which [`counts`](Connection::counts) folds from the
    /// per-statement results. Each row reaches `sink` as JSON as soon as
    /// the driver yields it; the stream is read to the end, so the counts
    /// cover every statement. The sink decides which rows to keep.
    ///
    /// `timeout_secs` replaces [`query_timeout`](Connection::query_timeout)
    /// for this call (`0` = disabled).
    ///
    /// # Errors
    ///
    /// See trait-level documentation. [`SqlError::ReadonlyViolation`] in
    /// read-only mode.
    async fn execute_json<Q>(
        &self,
        query: Q,
        database: Option<&str>,
        timeout_secs: u64,
        mut sink: impl FnMut(Value) + Send,
    ) -> Result<(u64, Option<u64>), SqlError>
    where
        Q: IntoSafeQuery<Self::DB>,
    {
        if self.readonly() {
            return Err(SqlError::ReadonlyViolation);
        }
        execute_with_timeout(
            self,
            database,
            timeout_secs,
            Self::CLOSE_AFTER_WRITE,
            query,
            async |conn, query| {
                let sql = query.0.clone();
                let mut stream = conn.fetch_many(query);
                let mut results = Vec::new();
                let mut rows = 0;
                while let Some(item) = stream.try_next().await? {
                    match item {
                        Either::Left(result) => results.push((result, std::mem::take(&mut rows))),
                        Either::Right(row) => {
                            rows += 1;
                            sink(row.to_object());
                        }
                    }
                }
                Ok(Self::counts(sql.as_str(), &results))
            },
        )
        .await
    }

    /// Runs `sql` on `conn`, checking the first row before any row reaches `sink`.
    ///
    /// `first` sees the first row and its column names; once it passes, each
    /// row's values reach `sink` as a JSON array. Returns the column names
    /// (empty without rows), affected rows, and the last insert id.
    ///
    /// # Errors
    ///
    /// Returns `first`'s error, or the driver's error converted into `E`.
    async fn execute_checked<E: From<sqlx::Error>>(
        conn: &mut <Self::DB as sqlx::Database>::Connection,
        sql: &str,
        mut first: impl FnMut(&<Self::DB as sqlx::Database>::Row, &[String]) -> Result<(), E> + Send,
        sink: &mut (impl FnMut(Value) + Send),
    ) -> Result<(Vec<String>, u64, Option<u64>), E> {
        let query = (AssertSqlSafe(sql.to_owned()).into_sql_str(), None);
        let mut stream = conn.fetch_many(query);
        let mut names = None;
        let mut results = Vec::new();
        let mut rows = 0;
        while let Some(item) = stream.try_next().await? {
            match item {
                Either::Left(result) => results.push((result, std::mem::take(&mut rows))),
                Either::Right(row) => {
                    rows += 1;
                    let (row_names, values): (Vec<String>, Vec<Value>) = row.to_entries().into_iter().unzip();
                    if names.is_none() {
                        first(&row, &row_names)?;
                    }
                    names.get_or_insert(row_names);
                    sink(Value::Array(values));
                }
            }
        }
        let (rows_affected, last_insert_id) = Self::counts(sql, &results);
        Ok((names.unwrap_or_default(), rows_affected, last_insert_id))
    }

    /// Folds per-statement results of `sql` into affected rows and the last insert id.
    ///
    /// Each result comes with the number of rows its statement returned.
    /// The default sums [`QueryResult::rows_affected`] and keeps the last
    /// [`QueryResult::last_insert_id`]. Backends whose results do not
    /// describe their own statement override it.
    fn counts(_sql: &str, results: &[(<Self::DB as sqlx::Database>::QueryResult, u64)]) -> (u64, Option<u64>) {
        let rows_affected = results.iter().map(|(result, _)| result.rows_affected()).sum();
        let last_insert_id = results.iter().rev().find_map(|(result, _)| result.last_insert_id());
        (rows_affected, last_insert_id)
    }

    /// Runs `op` on one pooled connection under `timeout_secs`.
    ///
    /// Every statement `op` sends shares the connection and one deadline,
    /// so a multi-step exchange (transaction, catalog reads, the statement)
    /// is bounded as a whole. `sql` only labels a timeout error. `write`
    /// tells whether `op` may write, for [`CLOSE_AFTER_WRITE`](Connection::CLOSE_AFTER_WRITE).
    ///
    /// Neither read-only mode nor the read-only mechanism of
    /// [`read_json`](Connection::read_json) applies; the caller enforces both.
    ///
    /// # Errors
    ///
    /// See trait-level documentation. Driver errors returned by `op` map
    /// like those of the other query methods.
    async fn with_connection<T>(
        &self,
        sql: &str,
        database: Option<&str>,
        timeout_secs: u64,
        write: bool,
        op: impl AsyncFnOnce(&mut <Self::DB as sqlx::Database>::Connection) -> Result<T, sqlx::Error>,
    ) -> Result<T, SqlError> {
        let close = write && Self::CLOSE_AFTER_WRITE;
        execute_with_timeout(self, database, timeout_secs, close, sql, async |conn, _query| {
            op(conn).await
        })
        .await
    }

    /// Runs a statement the database must not let write, feeding its rows to `sink`.
    ///
    /// Holds in every mode. The database itself rejects writes, so
    /// side-effecting functions that pass read-only validation (sequences,
    /// large objects, user-defined functions) cannot modify data.
    ///
    /// The mechanism is the [`fetch_readonly`](Connection::fetch_readonly)
    /// hook. Under the default read-only transaction, `PostgreSQL` also
    /// discards session settings changed by the statement; `MySQL` user
    /// variables persist.
    ///
    /// The transaction holds only for SQL the server reads as one statement,
    /// so a session setting [`lexing_mismatch`](Connection::lexing_mismatch)
    /// reports refuses the statement unrun.
    ///
    /// Each row reaches `sink` as JSON as soon as the driver yields it, and
    /// the stream is read to the end inside the timed call. The sink
    /// decides which rows to keep.
    ///
    /// `timeout_secs` replaces [`query_timeout`](Connection::query_timeout)
    /// for this call (`0` = disabled).
    ///
    /// # Errors
    ///
    /// See trait-level documentation. [`SqlError::ModeDependent`] under a
    /// setting [`lexing_mismatch`](Connection::lexing_mismatch) reports.
    /// Writes attempted by the statement surface as [`SqlError::Query`]. An
    /// error after some rows reached `sink` still fails the call.
    async fn read_json<Q>(
        &self,
        query: Q,
        database: Option<&str>,
        timeout_secs: u64,
        sink: impl FnMut(Value) + Send,
    ) -> Result<(), SqlError>
    where
        Q: IntoSafeQuery<Self::DB>,
    {
        let mismatch = execute_with_timeout(self, database, timeout_secs, false, query, async |conn, query| {
            self.fetch_readonly(conn, query, sink).await
        })
        .await?;
        mismatch.map_or(Ok(()), |reason| Err(SqlError::ModeDependent(reason)))
    }

    /// Runs a query and extracts the first column of every row.
    ///
    /// # Errors
    ///
    /// See trait-level documentation.
    async fn fetch_scalar<Q, T>(&self, query: Q, database: Option<&str>) -> Result<Vec<T>, SqlError>
    where
        Q: IntoSafeQuery<Self::DB>,
        T: for<'r> Decode<'r, Self::DB> + Type<Self::DB> + Send + Unpin,
    {
        execute_with_timeout(
            self,
            database,
            self.query_timeout(),
            false,
            query,
            async |conn, query| {
                let rows = conn.fetch_all(query).await?;
                rows.iter().map(|r| r.try_get(0usize)).collect()
            },
        )
        .await
    }

    /// Runs a query and decodes every row into `T` via [`sqlx::FromRow`].
    ///
    /// # Errors
    ///
    /// See trait-level documentation. Row decode failures (column type
    /// mismatch, malformed JSON inside a [`sqlx::types::Json`] column, etc.)
    /// surface as [`SqlError::Query`].
    async fn fetch<Q, T>(&self, query: Q, database: Option<&str>) -> Result<Vec<T>, SqlError>
    where
        Q: IntoSafeQuery<Self::DB>,
        T: for<'r> FromRow<'r, <Self::DB as sqlx::Database>::Row> + Send + Unpin,
    {
        execute_with_timeout(
            self,
            database,
            self.query_timeout(),
            false,
            query,
            async |conn, query| {
                let rows = conn.fetch_all(query).await?;
                rows.iter().map(T::from_row).collect()
            },
        )
        .await
    }
}
