//! MCP adapter for dbmcp: tool routes and the server fronting the sources.
//!
//! Provides the [`tool`] definitions and routes, [`validate`] argument
//! checks, the [`Features`] trait, the [`Server`] with its source
//! [`Mount`]s and the [`CallObserver`] that sees each routed call.

mod observer;
mod outcome;
mod schema;
mod server;
pub mod tool;
pub mod validate;

pub use observer::{CallObserver, CallRecord};
pub use outcome::Outcome;
pub use server::{Mount, Server};
pub use tool::{ErrorContext, Features, ToolDefinition, ToolExecution, ToolManager, marked_error};
