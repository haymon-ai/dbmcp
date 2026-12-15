//! MCP adapter for dbmcp: tool routes and the server wrapper.
//!
//! Provides the [`tool`] definitions and routes, [`validate`] argument
//! checks, the [`Features`] trait and the [`Server`] wrapper.

mod schema;
mod server;
pub mod tool;
pub mod validate;

pub use server::Server;
pub use tool::{ErrorContext, Features, ToolDefinition, ToolExecution, ToolManager, marked_error};
