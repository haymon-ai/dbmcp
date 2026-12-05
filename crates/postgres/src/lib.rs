//! `PostgreSQL` backend crate.
//!
//! Provides [`PostgresHandler`] for database operations, served as an MCP
//! [`Server`](dbmcp_server::Server).

mod connection;
mod error;
mod handler;
mod operations;
mod policy;
mod queries;
mod tools;
pub mod types;
mod version;

pub use error::ToolError;
pub use handler::PostgresHandler;
