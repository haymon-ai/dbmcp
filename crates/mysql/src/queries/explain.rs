//! `EXPLAIN` / `ANALYZE` statement builder for `explain`.

use dbmcp_types::database;

/// `MariaDB` replaced `EXPLAIN ANALYZE` with the `ANALYZE` statement.
const ANALYZE_MARIADB: &str = "ANALYZE FORMAT=JSON";

const ANALYZE: &str = "EXPLAIN ANALYZE";

const PLAN: &str = "EXPLAIN FORMAT=JSON";

/// The returned statement runs `query` when `analyze` is set.
#[must_use]
pub(crate) fn statement(query: &str, analyze: bool, backend: database::Backend) -> String {
    let prefix = match (analyze, backend) {
        (true, database::Backend::Mariadb) => ANALYZE_MARIADB,
        (true, _) => ANALYZE,
        (false, _) => PLAN,
    };
    format!("{prefix} {query}")
}
