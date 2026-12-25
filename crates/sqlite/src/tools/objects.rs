//! MCP tool: `objects`.

use dbmcp_mcp::{ToolDefinition, ToolExecution};
use dbmcp_source::Mode;
use rmcp::model::ToolAnnotations;
use sailfish::TemplateSimple;

use crate::SqliteSource;
use dbmcp_backend::ToolError;
use dbmcp_source::types::ListObjectsResponse;

use crate::types::ObjectsRequest;

#[derive(TemplateSimple)]
#[template(path = "tools/objects.md")]
struct Description<'a> {
    _mode: Mode,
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
        Description { _mode: mode, prefix }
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

impl ToolExecution<SqliteSource, ObjectsRequest> for ObjectsTool {
    async fn invoke(source: &SqliteSource, params: ObjectsRequest) -> Result<Self::Output, Self::Error> {
        source.objects(params).await
    }
}
