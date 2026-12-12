//! Database listing statement.

use dbmcp_server::listing::Page;
use dbmcp_sql::{Connection as _, SqlError};

use crate::connection::PostgresConnection;

/// Lists one page of non-template database names, sorted by name.
const NAMES: &str = r"
    SELECT datname
    FROM pg_database
    WHERE datistemplate = false
    ORDER BY datname
    LIMIT $1 OFFSET $2";

/// Lists one page of non-template database names limited to the pinned database.
const PINNED_NAMES: &str = r"
    SELECT datname
    FROM pg_database
    WHERE datistemplate = false AND datname = $1
    ORDER BY datname
    LIMIT $2 OFFSET $3";

/// Lists one `page` of database names through the default pool, only
/// `pinned` when a database is pinned.
///
/// # Errors
///
/// Returns the [`SqlError`] of a failed query.
pub(crate) async fn names(
    connection: &PostgresConnection,
    page: Page,
    pinned: Option<&str>,
) -> Result<Vec<String>, SqlError> {
    let query = match pinned {
        Some(name) => sqlx::query(PINNED_NAMES).bind(name),
        None => sqlx::query(NAMES),
    };
    connection
        .fetch_scalar(query.bind(page.limit()).bind(page.offset()), None)
        .await
}
