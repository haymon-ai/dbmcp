//! `EXPLAIN (FORMAT JSON)` statement builder for `explain`.

const ANALYZE: &str = "EXPLAIN (ANALYZE, FORMAT JSON)";

const PLAN: &str = "EXPLAIN (FORMAT JSON)";

/// The returned statement runs `query` when `analyze` is set.
#[must_use]
pub(crate) fn statement(query: &str, analyze: bool) -> String {
    let prefix = if analyze { ANALYZE } else { PLAN };
    format!("{prefix} {query}")
}
