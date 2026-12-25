//! What the `MySQL`, `PostgreSQL` and `SQLite` sources share.
//!
//! Provides [`ToolError`], the error every tool call of a source returns,
//! and its MCP wire form, which marks a statement's value-free `kind`
//! and `gate`.

mod error;

pub use error::ToolError;
