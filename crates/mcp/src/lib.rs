//! MCP adapter for dbmcp: tool routes and the server fronting the sources.
//!
//! [`Server::remount`] swaps [`Mount`]s while serving. A [`CallGuard`] may
//! refuse a routed call; the [`CallObserver`] may too and sees each one.

mod guard;
mod observer;
mod outcome;
mod pipe;
mod schema;
mod server;
pub mod tool;
pub mod validate;

pub use guard::{CallGuard, Check, Decide, Decision, GUARD_TIMEOUT, Scope, Scoped, Verdict};
pub use observer::{Before, Call, CallId, CallObserver, CallRecord, Facts, Refusal, Statement};
pub use outcome::Outcome;
pub use server::{Mount, Provider, RemountError, Removed, Server, Slot, Unopened};
pub use tool::{
    ErrorContext, ExplainTool, Features, ObjectsTool, ReadTool, ToolDefinition, ToolDescription, ToolExecution,
    ToolManager, WriteTool, marked_error,
};
