//! MCP tool: `write`.

use dbmcp_mcp::types::{PinnedWriteRequest, UnpinnedWriteRequest, WriteResponse};
use dbmcp_mcp::{Mode, ToolDefinition, ToolExecution};
use rmcp::model::ToolAnnotations;
use sailfish::TemplateSimple;

use crate::PostgresSource;
use crate::error::ToolError;

#[derive(TemplateSimple)]
#[template(path = "tools/write.md")]
struct Description {
    mode: Mode,
}

/// Marker type for the `write` MCP tool.
pub(crate) struct WriteTool;

impl ToolDefinition for WriteTool {
    type Output = WriteResponse;
    type Error = ToolError;

    fn name() -> &'static str {
        "write"
    }

    fn title() -> &'static str {
        "Write"
    }

    fn description(mode: Mode) -> String {
        Description { mode }
            .render_once()
            .expect("write description template renders")
    }

    fn annotations() -> ToolAnnotations {
        ToolAnnotations::new()
            .read_only(false)
            .destructive(true)
            .idempotent(false)
            .open_world(false)
    }
}

impl ToolExecution<PostgresSource, PinnedWriteRequest> for WriteTool {
    async fn invoke(source: &PostgresSource, params: PinnedWriteRequest) -> Result<Self::Output, Self::Error> {
        source.write(params, None).await
    }
}

impl ToolExecution<PostgresSource, UnpinnedWriteRequest> for WriteTool {
    async fn invoke(source: &PostgresSource, params: UnpinnedWriteRequest) -> Result<Self::Output, Self::Error> {
        source.write(params.base, params.database).await
    }
}
