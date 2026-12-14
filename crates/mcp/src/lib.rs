//! MCP adapter for dbmcp: tool request types, routes and the server wrapper.
//!
//! Provides [`types`] for tool request/response schemas,
//! [`listing`] cursor pagination, the server [`Mode`], the [`tool`]
//! definitions and routes, [`truncate`] caps for query rows, and
//! the [`Server`] wrapper.

pub mod listing;
mod mode;
mod schema;
mod server;
pub mod tool;
pub mod truncate;
pub mod types;

pub use dbmcp_telemetry::record_catalog_rounds;
pub use mode::{Mode, Timeout};
pub use server::Server;
pub use tool::{Backend, ErrorContext, RouterExt, ToolDefinition, ToolExecution, marked_error};
