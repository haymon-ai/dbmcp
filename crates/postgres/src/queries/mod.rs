//! Server-authored SQL of the `PostgreSQL` source.
//!
//! Every SQL statement this crate writes itself lives here, as a private
//! `const` beside the `pub(crate)` function that runs it.
//!
//! User SQL stays outside, running through [`Connection`](dbmcp_sql::Connection)
//! or [`enforce`](crate::PostgresSource::enforce). [`explain::statement`]
//! is the one exception: it builds the `EXPLAIN` text around user SQL but
//! does not run it. Test fixtures keep their SQL inline.
//!
//! With `LIMIT`, the server computes costly select-list expressions after the
//! sort, so a listing builds each JSON entry (`pg_get_*`, `obj_description`)
//! only for the page's rows. The `name(arguments)` key of functions and
//! procedures is computed for every match.

pub(crate) mod databases;
pub(crate) mod explain;
pub(crate) mod functions;
pub(crate) mod materialized_views;
pub(crate) mod policy;
pub(crate) mod procedures;
pub(crate) mod session;
pub(crate) mod tables;
pub(crate) mod triggers;
pub(crate) mod views;
