//! The four tools every SQL backend offers: name, title, annotations and
//! output. A source adds its description ([`ToolDescription`]) and one
//! [`ToolExecution`](dbmcp_mcp::ToolExecution) per argument type.

use dbmcp_mcp::ToolDefinition;
use dbmcp_source::types::{ExplainResponse, ListObjectsResponse, ReadResponse, WriteResponse};
use dbmcp_source::{Mode, Source};
use rmcp::model::ToolAnnotations;

use crate::ToolError;

/// A source's description of tool `T`.
pub trait ToolDescription<T> {
    /// The description for `mode`; sibling tools are named `{prefix}{name}`.
    fn description(mode: Mode, prefix: &str) -> String;
}

/// Marker type for the `objects` MCP tool.
#[derive(Debug)]
pub struct ObjectsTool;
/// Marker type for the `read` MCP tool.
#[derive(Debug)]
pub struct ReadTool;
/// Marker type for the `write` MCP tool.
#[derive(Debug)]
pub struct WriteTool;
/// Marker type for the `explain` MCP tool.
#[derive(Debug)]
pub struct ExplainTool;

fn reading() -> ToolAnnotations {
    ToolAnnotations::new()
        .read_only(true)
        .destructive(false)
        .idempotent(true)
        .open_world(false)
}

fn writing() -> ToolAnnotations {
    ToolAnnotations::new()
        .read_only(false)
        .destructive(true)
        .idempotent(false)
        .open_world(false)
}

impl<S: Source + ToolDescription<Self>> ToolDefinition<S> for ObjectsTool {
    type Output = ListObjectsResponse;
    type Error = ToolError;

    fn name() -> &'static str {
        "objects"
    }

    fn title() -> &'static str {
        "Objects"
    }

    fn description(mode: Mode, prefix: &str) -> String {
        S::description(mode, prefix)
    }

    fn annotations() -> ToolAnnotations {
        reading()
    }
}

impl<S: Source + ToolDescription<Self>> ToolDefinition<S> for ReadTool {
    type Output = ReadResponse;
    type Error = ToolError;

    fn name() -> &'static str {
        "read"
    }

    fn title() -> &'static str {
        "Read"
    }

    fn description(mode: Mode, prefix: &str) -> String {
        S::description(mode, prefix)
    }

    fn annotations() -> ToolAnnotations {
        reading()
    }
}

impl<S: Source + ToolDescription<Self>> ToolDefinition<S> for WriteTool {
    type Output = WriteResponse;
    type Error = ToolError;

    fn name() -> &'static str {
        "write"
    }

    fn title() -> &'static str {
        "Write"
    }

    fn description(mode: Mode, prefix: &str) -> String {
        S::description(mode, prefix)
    }

    fn annotations() -> ToolAnnotations {
        writing()
    }
}

impl<S: Source + ToolDescription<Self>> ToolDefinition<S> for ExplainTool {
    type Output = ExplainResponse;
    type Error = ToolError;

    fn name() -> &'static str {
        "explain"
    }

    fn title() -> &'static str {
        "Explain"
    }

    fn description(mode: Mode, prefix: &str) -> String {
        S::description(mode, prefix)
    }

    fn annotations() -> ToolAnnotations {
        reading()
    }
}
