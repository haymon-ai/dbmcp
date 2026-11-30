//! SQL sanitization, validation, and connection utilities.
//!
//! Provides [`sanitize`] helpers for quoting SQL identifiers,
//! [`validation`] for read-only query enforcement, [`pagination`]
//! for rewriting `SELECT` statements with a server-controlled
//! `LIMIT` / `OFFSET`, the [`connection`] trait shared by every
//! backend, whose query methods run under a query timeout,
//! [`support`] for the support tier of a server version, and
//! [`dialect()`] for the SQL dialect of a configured backend.

pub mod connection;
mod dialect;
pub mod error;
pub mod pagination;
pub mod sanitize;
pub mod support;
mod timeout;
pub mod validation;

pub use connection::Connection;
pub use dbmcp_sql_lineage::Dialect;
pub use dialect::dialect;
pub use error::{ErrorKind, SqlError, error_kind};
pub use validation::StatementKind;
