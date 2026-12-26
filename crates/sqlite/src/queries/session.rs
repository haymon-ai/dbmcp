//! Connection hook statements: `query_only`, the library version, and the last insert rowid.

const QUERY_ONLY_ON: &str = "PRAGMA query_only = ON";

const QUERY_ONLY_OFF: &str = "PRAGMA query_only = OFF";

/// Forbids writes on `conn` when `on`; allows them again when not.
pub(crate) async fn query_only(conn: &mut sqlx::SqliteConnection, on: bool) -> Result<(), sqlx::Error> {
    let pragma = if on { QUERY_ONLY_ON } else { QUERY_ONLY_OFF };
    sqlx::query(pragma).execute(conn).await?;
    Ok(())
}

const VERSION: &str = "SELECT sqlite_version()";

/// Reads the `SQLite` library version string, such as `3.50.4`.
pub(crate) async fn version(conn: &mut sqlx::SqliteConnection) -> Result<String, sqlx::Error> {
    sqlx::query_scalar(VERSION).fetch_one(conn).await
}

const LAST_INSERT_ROWID: &str = "SELECT last_insert_rowid()";

/// Reads the rowid `SQLite` keeps for `conn`'s most recent successful insert, `0` before any.
pub(crate) async fn last_insert_rowid(conn: &mut sqlx::SqliteConnection) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(LAST_INSERT_ROWID).fetch_one(conn).await
}
