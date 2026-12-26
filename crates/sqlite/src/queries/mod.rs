//! Server-authored SQL of the `SQLite` source.
//!
//! Every SQL statement this crate writes itself lives here, as a private
//! `const` beside the `pub(crate)` function that runs it.
//!
//! User SQL stays outside, running through [`Connection`](dbmcp_sql::Connection)
//! or [`enforce`](crate::SqliteSource::enforce). [`explain::statement`]
//! is the one exception: it builds the `EXPLAIN` text around user SQL but
//! does not run it. Test fixtures keep their SQL inline.
//!
//! `%` and `_` in a search pattern stay wildcards, on purpose.
//! `LIKE` ignores ASCII case by default, and dbmcp never sets the
//! `case_sensitive_like` pragma. `COLLATE NOCASE` on the pattern would do
//! nothing: `LIKE` ignores the collation of its right-hand side
//! (<https://www.sqlite.org/lang_expr.html>).

pub(crate) mod explain;
pub(crate) mod policy;
pub(crate) mod session;
pub(crate) mod tables;
pub(crate) mod triggers;
pub(crate) mod views;
