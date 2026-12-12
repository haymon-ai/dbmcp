//! MCP tool: `objects`.

use std::borrow::Cow;

use dbmcp_server::{ToolDefinition, ToolExecution};
use rmcp::model::ToolAnnotations;

use crate::SqliteBackend;
use crate::error::ToolError;
use crate::types::{ListObjectsResponse, ObjectsRequest};

const NAME: &str = "objects";
const TITLE: &str = "Objects";
const DESCRIPTION: &str = include_str!("../../assets/tools/objects/default.md");

/// Marker type for the `objects` MCP tool.
pub(crate) struct ObjectsTool;

impl ToolDefinition for ObjectsTool {
    type Output = ListObjectsResponse;
    type Error = ToolError;

    fn name() -> Cow<'static, str> {
        NAME.into()
    }

    fn title() -> String {
        TITLE.into()
    }

    fn description() -> Cow<'static, str> {
        DESCRIPTION.into()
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
