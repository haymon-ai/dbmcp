//! MCP tool: `write`.

use dbmcp_mcp::{ToolDefinition, ToolExecution};
use dbmcp_source::Mode;
use dbmcp_source::types::WriteResponse;
use rmcp::model::ToolAnnotations;
use sailfish::TemplateSimple;

use crate::SqliteSource;
use crate::error::ToolError;
use crate::types::WriteRequest;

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

impl ToolExecution<SqliteSource, WriteRequest> for WriteTool {
    async fn invoke(source: &SqliteSource, params: WriteRequest) -> Result<Self::Output, Self::Error> {
        source.write(params).await
    }
}
