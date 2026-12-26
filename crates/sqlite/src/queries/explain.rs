//! `EXPLAIN QUERY PLAN` statement builder for `explain`.

/// `SQLite` has no `EXPLAIN ANALYZE`.
const STATEMENT: &str = "EXPLAIN QUERY PLAN";

#[must_use]
pub(crate) fn statement(query: &str) -> String {
    format!("{STATEMENT} {query}")
}
