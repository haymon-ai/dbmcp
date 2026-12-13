//! MCP tool: `objects`.

use dbmcp_server::{Mode, ToolDefinition, ToolExecution};
use rmcp::model::ToolAnnotations;
use sailfish::TemplateSimple;

use crate::SqliteBackend;
use crate::error::ToolError;
use crate::types::{ListObjectsResponse, ObjectsRequest};

/// Description of `objects` for one mode, rendered from `templates/tools/objects.md`.
#[derive(TemplateSimple)]
#[template(path = "tools/objects.md")]
struct Description {
    _mode: Mode,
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

    fn description(mode: Mode) -> String {
        Description { _mode: mode }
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

impl ToolExecution<SqliteBackend, ObjectsRequest> for ObjectsTool {
    async fn invoke(backend: &SqliteBackend, params: ObjectsRequest) -> Result<Self::Output, Self::Error> {
        backend.objects(params).await
    }
}
