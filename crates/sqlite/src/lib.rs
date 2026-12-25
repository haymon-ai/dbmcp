//! `SQLite` source crate.
//!
//! Provides [`SqliteSource`] for database operations, served as an MCP
//! [`Server`](dbmcp_mcp::Server).

mod connection;
mod mcp;
mod operations;
mod policy;
mod queries;
mod source;
mod tools;
pub mod types;

pub use dbmcp_backend::ToolError;
pub use source::SqliteSource;
