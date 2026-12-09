//! Connection hook statements: backend pid, timeout, cancel, version and string-literal probes, and session reset.

use std::time::Duration;

use sqlx::{Executor as _, Row as _};

/// Reads the server process id of the session.
const ID: &str = "SELECT pg_backend_pid()";

/// Reads the server process id serving `conn`.
///
/// # Errors
///
/// Returns the [`sqlx::Error`] of a failed query.
pub(crate) async fn id(conn: &mut sqlx::PgConnection) -> Result<i32, sqlx::Error> {
    sqlx::query_scalar(ID).fetch_one(conn).await
}

/// Reads `standard_conforming_strings`, `on` or `off`.
const CONFORMING: &str = "SELECT pg_catalog.current_setting('standard_conforming_strings')";

/// Reads whether `conn` reads `\` in `'…'` literally (`standard_conforming_strings`).
///
/// Runs unprepared, so nothing goes into sqlx's statement cache.
///
/// # Errors
///
/// Returns the [`sqlx::Error`] of a failed query.
pub(crate) async fn conforming(conn: &mut sqlx::PgConnection) -> Result<bool, sqlx::Error> {
    let row = sqlx::raw_sql(CONFORMING).fetch_one(conn).await?;
    Ok(row.try_get::<String, _>(0)? == "on")
}

/// Sets the session `statement_timeout` to `$1` milliseconds.
const SET_TIMEOUT: &str = "SELECT set_config('statement_timeout', $1, false)";

/// Sets the session `statement_timeout` of `conn` to `limit`.
///
/// # Errors
///
/// Returns the [`sqlx::Error`] of a failed query.
pub(crate) async fn set_timeout(conn: &mut sqlx::PgConnection, limit: Duration) -> Result<(), sqlx::Error> {
    let millis = limit.as_millis().to_string();
    sqlx::query(SET_TIMEOUT).bind(millis).execute(conn).await.map(|_| ())
}

/// Cancels the running statement of backend `$1`.
const KILL: &str = "SELECT pg_cancel_backend($1)";

/// Cancels the running statement of backend `pid`.
///
/// # Errors
///
/// Returns the [`sqlx::Error`] of a failed query.
pub(crate) async fn kill(conn: &mut sqlx::PgConnection, pid: i32) -> Result<(), sqlx::Error> {
    sqlx::query(KILL).bind(pid).execute(conn).await.map(|_| ())
}

/// Reads the full server version text.
const VERSION: &str = "SELECT pg_catalog.version()";

/// Reads the server version text, such as `PostgreSQL 17.5 on x86_64-pc-linux-gnu, …`.
///
/// # Errors
///
/// Returns the [`sqlx::Error`] of a failed query.
pub(crate) async fn version(conn: &mut sqlx::PgConnection) -> Result<String, sqlx::Error> {
    sqlx::query_scalar(VERSION).fetch_one(conn).await
}

/// Probes for Aurora's `aurora_version()` function without calling it.
const AURORA_VERSION: &str = "SELECT pg_catalog.to_regproc('pg_catalog.aurora_version') IS NOT NULL";

/// Tells whether the server defines `pg_catalog.aurora_version`, as Aurora `PostgreSQL` does.
///
/// # Errors
///
/// Returns the [`sqlx::Error`] of a failed query.
pub(crate) async fn aurora_version(conn: &mut sqlx::PgConnection) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(AURORA_VERSION).fetch_one(conn).await
}

/// Turns off the session timeouts, so none can cancel the reset.
const NO_TIMEOUTS: &str = "SELECT set_config('statement_timeout', '0', false), \
                           set_config('lock_timeout', '0', false)";

/// Returns the session to its startup state; cannot run in a transaction block.
const RESET: &str = "DISCARD ALL";

/// Sets the fixed startup values sqlx sends, which `RESET ALL` reverts behind `PgBouncer`.
///
/// Leaves out `extra_float_digits`: from `PostgreSQL` 12, every value above 0
/// gives the same shortest-precise output, so the server default `1` is equal.
const STARTUP: &str = "SELECT set_config('DateStyle', 'ISO, MDY', false), \
                       set_config('client_encoding', 'UTF8', false), \
                       set_config('TimeZone', 'UTC', false)";

/// Sets the `application_name` sqlx sends at startup to `$1`.
const APPLICATION_NAME: &str = "SELECT set_config('application_name', $1, false)";

/// Sets the read-only default that read-only mode sends at startup.
const READ_ONLY: &str = "SELECT set_config('default_transaction_read_only', 'on', false)";

/// The startup values a session reset sets again.
#[derive(Debug, Clone)]
pub(crate) struct Startup {
    /// Whether read-only mode sends `default_transaction_read_only = on`.
    pub(crate) read_only: bool,
    /// The `application_name` sqlx sends, from `PGAPPNAME`.
    pub(crate) application_name: Option<String>,
}

/// Sets `default_transaction_read_only = on` on `conn`.
///
/// Runs unprepared, so nothing goes into sqlx's statement cache.
///
/// # Errors
///
/// Returns the [`sqlx::Error`] of a failed query.
pub(crate) async fn read_only(conn: &mut sqlx::PgConnection) -> Result<(), sqlx::Error> {
    conn.execute(sqlx::raw_sql(READ_ONLY)).await.map(|_| ())
}

/// Returns the session of `conn` to a clean state for its next use.
///
/// Clears sqlx's statement cache first, so that no cached statement names a
/// prepared statement that `DISCARD ALL` dropped on the server. Then turns
/// off the session timeouts and runs `DISCARD ALL`, which restores the
/// configured timeouts. Then sets the `startup` values again: a pooler such
/// as `PgBouncer` applies them with `SET`, and `DISCARD ALL` reverts those.
/// Every step after the cache clear runs unprepared, so nothing goes back
/// into the cache.
///
/// # Errors
///
/// Returns the [`sqlx::Error`] of a failed step, such as `25001` when `conn`
/// is still in a transaction block.
pub(crate) async fn reset(conn: &mut sqlx::PgConnection, startup: &Startup) -> Result<(), sqlx::Error> {
    sqlx::Connection::clear_cached_statements(&mut *conn).await?;
    conn.execute(sqlx::raw_sql(NO_TIMEOUTS)).await?;
    conn.execute(sqlx::raw_sql(RESET)).await?;
    conn.execute(sqlx::raw_sql(STARTUP)).await?;
    if let Some(name) = &startup.application_name {
        sqlx::query(APPLICATION_NAME)
            .bind(name)
            .persistent(false)
            .execute(&mut *conn)
            .await?;
    }
    if startup.read_only {
        read_only(conn).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reapply_sets_the_sqlx_startup_values() {
        for setting in [
            "set_config('DateStyle', 'ISO, MDY', false)",
            "set_config('client_encoding', 'UTF8', false)",
            "set_config('TimeZone', 'UTC', false)",
        ] {
            assert!(STARTUP.contains(setting), "{STARTUP} lacks {setting}");
        }
        for setting in [
            "set_config('statement_timeout', '0', false)",
            "set_config('lock_timeout', '0', false)",
        ] {
            assert!(NO_TIMEOUTS.contains(setting), "{NO_TIMEOUTS} lacks {setting}");
        }
        assert!(
            READ_ONLY.contains("set_config('default_transaction_read_only', 'on', false)"),
            "{READ_ONLY}"
        );
    }
}
