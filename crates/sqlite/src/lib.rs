//! `SQLite` backend crate.
//!
//! Provides [`SqliteHandler`] for database operations, served as an MCP
//! [`Server`](dbmcp_server::Server).

mod connection;
mod error;
mod handler;
mod operations;
mod policy;
mod queries;
mod tools;
pub mod types;

pub use dbmcp_privacy::RedactorInitError;
pub use error::ToolError;
pub use handler::SqliteHandler;
