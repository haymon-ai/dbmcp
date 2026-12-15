//! Database listing statement.

use dbmcp_source::listing::Page;
use dbmcp_sql::{Connection as _, SqlError};

use crate::connection::MysqlConnection;

/// Lists one page of schema names, sorted by name.
const NAMES: &str = r"
    SELECT CAST(SCHEMA_NAME AS CHAR)
    FROM information_schema.SCHEMATA
    ORDER BY SCHEMA_NAME
    LIMIT ? OFFSET ?";

/// Lists one page of schema names limited to the pinned database.
const PINNED_NAMES: &str = r"
    SELECT CAST(SCHEMA_NAME AS CHAR)
    FROM information_schema.SCHEMATA
    WHERE SCHEMA_NAME = ?
    ORDER BY SCHEMA_NAME
    LIMIT ? OFFSET ?";

/// Lists one `page` of database names through the default pool, only
/// `pinned` when a database is pinned.
///
/// # Errors
///
/// Returns the [`SqlError`] of a failed query.
pub(crate) async fn names(
    connection: &MysqlConnection,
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
