//! MCP tool: `objects`.

use std::borrow::Cow;

use dbmcp_server::{ToolDefinition, ToolExecution};
use rmcp::model::ToolAnnotations;

use crate::PostgresBackend;
use crate::error::ToolError;
use crate::types::{ListObjectsResponse, PinnedObjectsRequest, UnpinnedObjectsRequest};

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

impl ToolExecution<PostgresBackend, PinnedObjectsRequest> for ObjectsTool {
    async fn invoke(backend: &PostgresBackend, params: PinnedObjectsRequest) -> Result<Self::Output, Self::Error> {
        backend.objects(params, None).await
    }
}

impl ToolExecution<PostgresBackend, UnpinnedObjectsRequest> for ObjectsTool {
    async fn invoke(backend: &PostgresBackend, params: UnpinnedObjectsRequest) -> Result<Self::Output, Self::Error> {
        backend.objects(params.base, params.database).await
    }
}
