//! MCP tool: `read`.

use dbmcp_mcp::{ToolDefinition, ToolExecution};
use dbmcp_source::Mode;
use dbmcp_source::types::{ReadRequest, ReadResponse, UnpinnedReadRequest};
use rmcp::model::ToolAnnotations;
use sailfish::TemplateSimple;

use crate::PostgresSource;
use dbmcp_backend::ToolError;

#[derive(TemplateSimple)]
#[template(path = "tools/read.md")]
struct Description<'a> {
    mode: Mode,
    prefix: &'a str,
}

/// Marker type for the `read` MCP tool.
pub(crate) struct ReadTool;

impl ToolDefinition for ReadTool {
    type Output = ReadResponse;
    type Error = ToolError;

    fn name() -> &'static str {
        "read"
    }

    fn title() -> &'static str {
        "Read"
    }

    fn description(mode: Mode, prefix: &str) -> String {
        Description { mode, prefix }
            .render_once()
            .expect("read description template renders")
    }

    fn annotations() -> ToolAnnotations {
        ToolAnnotations::new()
            .read_only(true)
            .destructive(false)
            .idempotent(true)
            .open_world(false)
    }
}

impl ToolExecution<PostgresSource, ReadRequest> for ReadTool {
    async fn invoke(source: &PostgresSource, params: ReadRequest) -> Result<Self::Output, Self::Error> {
        source.read(params, None).await
    }
}

impl ToolExecution<PostgresSource, UnpinnedReadRequest> for ReadTool {
    async fn invoke(source: &PostgresSource, params: UnpinnedReadRequest) -> Result<Self::Output, Self::Error> {
        source.read(params.base, params.database).await
    }
}
