//! MCP adapter for dbmcp: tool routes and the server wrapper.
//!
//! Provides the [`tool`] definitions and routes, [`validate`] argument
//! checks, and the [`Server`] wrapper.

mod schema;
mod server;
pub mod tool;
pub mod validate;

pub use dbmcp_telemetry::record_catalog_rounds;
pub use server::Server;
pub use tool::{ErrorContext, RouterExt, Source, ToolDefinition, ToolExecution, marked_error};
