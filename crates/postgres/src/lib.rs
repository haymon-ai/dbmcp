//! `PostgreSQL` backend crate.
//!
//! Provides [`PostgresBackend`] for database operations, served as an MCP
//! [`Server`](dbmcp_server::Server).

mod backend;
mod connection;
mod error;
mod operations;
mod policy;
mod queries;
mod tools;
pub mod types;
mod version;

pub use backend::PostgresBackend;
pub use error::ToolError;
