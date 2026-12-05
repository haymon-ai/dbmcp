//! Shared MCP server utilities and request types.
//!
//! Provides [`types`] for tool request/response schemas,
//! [`listing`] cursor pagination, the [`tool`] registry, [`schema`] input
//! and output schema generators, [`serde`] field deserializers,
//! [`truncate`] caps for query rows, and the [`Server`] wrapper.

pub mod listing;
pub mod schema;
pub mod serde;
mod server;
pub mod tool;
pub mod truncate;
pub mod types;

pub use dbmcp_telemetry::record_catalog_rounds;
pub use schema::{input_schema, output_schema};
pub use server::Server;
pub use tool::{ErrorContext, ToolHandler, ToolRouterExt, ToolSpec, marked_error};
