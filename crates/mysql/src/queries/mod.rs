//! Server-authored SQL of the `MySQL`/`MariaDB` source.
//!
//! Every SQL statement this crate writes itself lives here, as a private
//! `const` beside the `pub(crate)` function that runs it.
//!
//! User SQL stays outside, running through [`Connection`](dbmcp_sql::Connection)
//! or [`enforce`](crate::MysqlSource::enforce). [`explain::statement`]
//! is the one exception: it builds the `EXPLAIN` text around user SQL but
//! does not run it. Test fixtures keep their SQL inline.
//!
//! Notes on the listing statements:
//!
//! - `MySQL` 9 gives the text columns of `information_schema` a `_bin`
//!   collation, which sqlx names `VARBINARY`, so names are read with
//!   `CAST(... AS CHAR)`.
//! - `LOWER(...)` on both sides of `LIKE` matches in any case, whatever the
//!   column collation.
//! - `DEFINER` columns hold `user@host` unquoted, and the user may contain `@`
//!   (`'foo@bar'@'localhost'`), so a rebuilt `DEFINER` clause splits at the
//!   **last** `@`.

pub(crate) mod databases;
pub(crate) mod explain;
pub(crate) mod functions;
pub(crate) mod policy;
pub(crate) mod procedures;
pub(crate) mod session;
pub(crate) mod tables;
pub(crate) mod triggers;
pub(crate) mod views;
