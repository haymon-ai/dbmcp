//! MySQL/MariaDB backend crate.
//!
//! Provides [`MysqlBackend`] for database operations, served as an MCP
//! [`Server`](dbmcp_server::Server).

mod backend;
mod connection;
mod error;
mod flavour;
mod lexical;
mod operations;
mod policy;
mod queries;
mod tools;
pub mod types;

pub use backend::MysqlBackend;
pub use error::ToolError;
