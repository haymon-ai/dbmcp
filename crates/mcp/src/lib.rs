//! MCP adapter for dbmcp: tool routes and the server fronting the sources.
//!
//! Provides the [`tool`] definitions and routes, [`validate`] argument
//! checks, the [`Features`] trait, the [`Server`] with its source
//! [`Mount`]s (swapped by [`Server::remount`]), the [`CallGuard`]s that
//! decide whether a routed call may run and the [`CallObserver`] that may
//! refuse and sees each one.

mod guard;
mod observer;
mod outcome;
mod schema;
mod server;
pub mod tool;
pub mod validate;

pub use guard::{CallGuard, Check, Verdict};
pub use observer::{Before, Call, CallObserver, CallRecord, Refusal};
pub use outcome::Outcome;
pub use server::{Mount, RemountError, Removed, Server, Slot};
pub use tool::{
    ErrorContext, ExplainTool, Features, ObjectsTool, ReadTool, ToolDefinition, ToolDescription, ToolExecution,
    ToolManager, WriteTool, marked_error,
};
