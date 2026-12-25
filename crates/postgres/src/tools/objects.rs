//! MCP tool: `objects`.

use dbmcp_mcp::{ToolDefinition, ToolExecution};
use dbmcp_source::Mode;
use rmcp::model::ToolAnnotations;
use sailfish::TemplateSimple;

use crate::PostgresSource;
use dbmcp_backend::ToolError;
use dbmcp_source::types::ListObjectsResponse;

use crate::types::{ObjectsRequest, UnpinnedObjectsRequest};

#[derive(TemplateSimple)]
#[template(path = "tools/objects.md")]
struct Description<'a> {
    mode: Mode,
    prefix: &'a str,
}

/// Marker type for the `objects` MCP tool.
pub(crate) struct ObjectsTool;

impl ToolDefinition for ObjectsTool {
    type Output = ListObjectsResponse;
    type Error = ToolError;

    fn name() -> &'static str {
        "objects"
    }

    fn title() -> &'static str {
        "Objects"
    }

    fn description(mode: Mode, prefix: &str) -> String {
        Description { mode, prefix }
            .render_once()
            .expect("objects description template renders")
    }

    fn annotations() -> ToolAnnotations {
        ToolAnnotations::new()
            .read_only(true)
            .destructive(false)
            .idempotent(true)
            .open_world(false)
    }
}

impl ToolExecution<PostgresSource, ObjectsRequest> for ObjectsTool {
    async fn invoke(source: &PostgresSource, params: ObjectsRequest) -> Result<Self::Output, Self::Error> {
        source.objects(params, None).await
    }
}

impl ToolExecution<PostgresSource, UnpinnedObjectsRequest> for ObjectsTool {
    async fn invoke(source: &PostgresSource, params: UnpinnedObjectsRequest) -> Result<Self::Output, Self::Error> {
        source.objects(params.base, params.database).await
    }
}
