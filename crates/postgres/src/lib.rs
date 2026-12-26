//! `PostgreSQL` source crate.
//!
//! Provides [`PostgresSource`] for database operations, served as an MCP
//! [`Server`](dbmcp_mcp::Server).

mod connection;
mod mcp;
mod operations;
mod policy;
mod queries;
mod source;
mod tool;
pub mod types;
mod version;

pub use dbmcp_backend::ToolError;
pub use source::PostgresSource;
