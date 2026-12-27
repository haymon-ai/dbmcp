//! Connection hook statements: read-only mode, `GROUP_CONCAT` limit, version probes,
//! lexing settings, session id, timeout, and kill.

use std::time::Duration;

use dbmcp_types::database;
use sqlx::AssertSqlSafe;
use sqlx::mysql::MySqlDatabaseError;

const READONLY: &str = "SET SESSION TRANSACTION READ ONLY";

/// Makes every later transaction of the session read-only, so the server rejects writes.
pub(crate) async fn readonly(conn: &mut sqlx::MySqlConnection) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(READONLY).execute(conn).await.map(|_| ())
}

/// Sets `MariaDB`'s default limit, or keeps a higher server setting.
/// `MySQL` rejects the assignment without the cast.
const RAISE_GROUP_CONCAT_LIMIT: &str =
    "SET SESSION group_concat_max_len = GREATEST(@@group_concat_max_len, CAST(1048576 AS UNSIGNED))";

/// Raises the length, in bytes, at which the server silently cuts `GROUP_CONCAT` results.
/// `MySQL`'s default of 1024 is too short for the catalog queries.
pub(crate) async fn raise_group_concat_limit(conn: &mut sqlx::MySqlConnection) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(RAISE_GROUP_CONCAT_LIMIT).execute(conn).await.map(|_| ())
}

const VERSION: &str = "SELECT CAST(VERSION() AS CHAR)";

/// Reads the server version text, such as `8.4.5` or `11.4.7-MariaDB`.
pub(crate) async fn version(conn: &mut sqlx::MySqlConnection) -> Result<String, sqlx::Error> {
    sqlx::query_scalar(VERSION).fetch_one(conn).await
}

/// Lists Aurora's `aurora_version` variable, which only Aurora `MySQL` defines.
const AURORA_VERSION: &str = "SHOW VARIABLES LIKE 'aurora_version'";

pub(crate) async fn aurora_version(conn: &mut sqlx::MySqlConnection) -> Result<bool, sqlx::Error> {
    Ok(sqlx::raw_sql(AURORA_VERSION).fetch_optional(conn).await?.is_some())
}

const LEXING: &str = "SELECT CAST(@@sql_mode AS CHAR), CAST(@@character_set_client AS CHAR)";

/// Reads the `sql_mode` and client charset `conn` lexes SQL under.
pub(crate) async fn lexing(conn: &mut sqlx::MySqlConnection) -> Result<(String, String), sqlx::Error> {
    sqlx::query_as(LEXING).fetch_one(conn).await
}

const ID: &str = "SELECT CONNECTION_ID()";

pub(crate) async fn id(conn: &mut sqlx::MySqlConnection) -> Result<u64, sqlx::Error> {
    sqlx::query_scalar(ID).fetch_one(conn).await
}

/// Sets the `MariaDB` session statement timeout, in seconds.
const SET_TIMEOUT_MARIADB: &str = "SET SESSION max_statement_time = ?";

/// Sets the `MySQL` session statement timeout, in milliseconds.
const SET_TIMEOUT: &str = "SET SESSION max_execution_time = ?";

pub(crate) async fn set_timeout(
    conn: &mut sqlx::MySqlConnection,
    backend: database::Backend,
    limit: Duration,
) -> Result<(), sqlx::Error> {
    let query = match backend {
        database::Backend::Mariadb => sqlx::query(SET_TIMEOUT_MARIADB).bind(limit.as_secs_f64()),
        _ => sqlx::query(SET_TIMEOUT).bind(u64::try_from(limit.as_millis()).unwrap_or(u64::MAX)),
    };
    query.execute(conn).await.map(|_| ())
}

const KILL: &str = "KILL QUERY";

/// Stops the running statement of connection `id`; an ended session is no error.
pub(crate) async fn kill(conn: &mut sqlx::MySqlConnection, id: u64) -> Result<(), sqlx::Error> {
    // `id` is a server-returned integer, not user input. MySQL 9 prepares
    // `KILL QUERY ?`, but sqlx can't decode its parameter type (0xf3).
    match sqlx::raw_sql(AssertSqlSafe(format!("{KILL} {id}"))).execute(conn).await {
        // 1094: unknown thread id, the session already ended.
        Err(error)
            if error
                .as_database_error()
                .and_then(|e| e.try_downcast_ref::<MySqlDatabaseError>())
                .is_some_and(|e| e.number() == 1094) =>
        {
            Ok(())
        }
        result => result.map(|_| ()),
    }
}
