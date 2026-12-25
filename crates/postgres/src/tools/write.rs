//! MCP tool: `write`.

use dbmcp_mcp::{ToolDefinition, ToolExecution};
use dbmcp_source::Mode;
use dbmcp_source::types::{UnpinnedWriteRequest, WriteRequest, WriteResponse};
use rmcp::model::ToolAnnotations;
use sailfish::TemplateSimple;

use crate::PostgresSource;
use dbmcp_backend::ToolError;

#[derive(TemplateSimple)]
#[template(path = "tools/write.md")]
struct Description<'a> {
    mode: Mode,
    prefix: &'a str,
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

    fn description(mode: Mode, prefix: &str) -> String {
        Description { mode, prefix }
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

impl ToolExecution<PostgresSource, WriteRequest> for WriteTool {
    async fn invoke(source: &PostgresSource, params: WriteRequest) -> Result<Self::Output, Self::Error> {
        source.write(params, None).await
    }
}

impl ToolExecution<PostgresSource, UnpinnedWriteRequest> for WriteTool {
    async fn invoke(source: &PostgresSource, params: UnpinnedWriteRequest) -> Result<Self::Output, Self::Error> {
        source.write(params.base, params.database).await
    }
}
