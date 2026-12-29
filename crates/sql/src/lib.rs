//! SQL sanitization, validation, and connection utilities.

pub mod connection;
pub mod pagination;
pub mod sanitize;
pub mod support;
#[cfg(feature = "testing")]
pub mod testing;
mod timeout;
pub mod validation;

pub use connection::Connection;
pub use dbmcp_sql_error::{ErrorKind, SqlError};
pub use dbmcp_sql_lineage::Dialect;
pub use validation::StatementKind;
