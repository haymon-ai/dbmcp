//! `SQLite` source crate.
//!
//! Provides [`SqliteSource`] for database operations, served as an MCP
//! [`Server`](dbmcp_mcp::Server).

mod connection;
mod error;
mod mcp;
mod operations;
mod policy;
mod queries;
mod source;
mod tools;
pub mod types;

pub use error::ToolError;
pub use source::SqliteSource;
