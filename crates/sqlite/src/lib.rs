//! `SQLite` backend crate.
//!
//! Provides [`SqliteBackend`] for database operations, served as an MCP
//! [`Server`](dbmcp_server::Server).

mod backend;
mod connection;
mod error;
mod operations;
mod policy;
mod queries;
mod tools;
pub mod types;

pub use backend::SqliteBackend;
pub use dbmcp_privacy::RedactorInitError;
pub use error::ToolError;
