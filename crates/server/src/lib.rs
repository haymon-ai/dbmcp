//! Shared MCP server utilities and request types.
//!
//! Provides [`types`] for tool request/response schemas,
//! [`listing`] cursor pagination, the [`tool`] definitions and routes, [`schema`] input
//! and output schema generators, [`truncate`] caps for query rows, and
//! the [`Server`] wrapper.

pub mod listing;
pub mod schema;
mod server;
pub mod tool;
pub mod truncate;
pub mod types;

pub use dbmcp_telemetry::record_catalog_rounds;
pub use schema::{input_schema, output_schema};
pub use server::Server;
pub use tool::{Backend, ErrorContext, RouterExt, ToolDefinition, ToolExecution, marked_error};
