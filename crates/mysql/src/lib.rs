//! MySQL/MariaDB backend crate.
//!
//! Provides [`MysqlHandler`] for database operations, served as an MCP
//! [`Server`](dbmcp_server::Server).

mod connection;
mod error;
mod flavour;
mod handler;
mod operations;
mod policy;
mod queries;
mod tools;
pub mod types;

pub use error::ToolError;
pub use handler::MysqlHandler;
