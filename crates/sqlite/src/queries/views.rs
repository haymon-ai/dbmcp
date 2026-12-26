//! View listing statements.

use dbmcp_source::listing::Page;
use dbmcp_sql::{Connection as _, SqlError};

use crate::connection::SqliteConnection;

const NAMES: &str = r"
    SELECT name
    FROM sqlite_schema
    WHERE type = 'view' AND name NOT LIKE 'sqlite_%'
    ORDER BY name
    LIMIT ?1 OFFSET ?2";

pub(crate) async fn names(connection: &SqliteConnection, page: Page) -> Result<Vec<String>, SqlError> {
    connection
        .fetch_scalar(sqlx::query(NAMES).bind(page.limit()).bind(page.offset()), None)
        .await
}
