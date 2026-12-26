//! Database listing statement.

use dbmcp_source::listing::Page;
use dbmcp_sql::{Connection as _, SqlError};

use crate::connection::PostgresConnection;

const NAMES: &str = r"
    SELECT datname
    FROM pg_database
    WHERE datistemplate = false
    ORDER BY datname
    LIMIT $1 OFFSET $2";

/// Lists the pinned database, a template database included.
const PINNED_NAMES: &str = r"
    SELECT datname
    FROM pg_database
    WHERE datname = $1
    ORDER BY datname
    LIMIT $2 OFFSET $3";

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
