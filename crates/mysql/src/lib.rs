//! MySQL/MariaDB source crate.
//!
//! Provides [`MysqlSource`] for database operations, served as an MCP
//! [`Server`](dbmcp_mcp::Server).

mod connection;
mod flavour;
mod lexical;
mod mcp;
mod operations;
mod policy;
mod queries;
mod source;
mod tools;
pub mod types;

pub use dbmcp_backend::ToolError;
pub use source::MysqlSource;
