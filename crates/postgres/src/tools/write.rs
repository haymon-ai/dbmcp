//! MCP tool: `write`.

use std::borrow::Cow;

use dbmcp_server::types::{PinnedWriteRequest, UnpinnedWriteRequest, WriteResponse};
use dbmcp_server::{ToolDefinition, ToolExecution};
use rmcp::model::ToolAnnotations;

use crate::PostgresBackend;
use crate::error::ToolError;

const NAME: &str = "write";
const TITLE: &str = "Write";
const DESCRIPTION: &str = include_str!("../../assets/tools/write/default.md");

/// Marker type for the `write` MCP tool.
pub(crate) struct WriteTool;

impl ToolDefinition for WriteTool {
    type Output = WriteResponse;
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
            .read_only(false)
            .destructive(true)
            .idempotent(false)
            .open_world(true)
    }
}

impl ToolExecution<PostgresBackend, PinnedWriteRequest> for WriteTool {
    async fn invoke(backend: &PostgresBackend, params: PinnedWriteRequest) -> Result<Self::Output, Self::Error> {
        backend.write(params, None).await
    }
}

impl ToolExecution<PostgresBackend, UnpinnedWriteRequest> for WriteTool {
    async fn invoke(backend: &PostgresBackend, params: UnpinnedWriteRequest) -> Result<Self::Output, Self::Error> {
        backend.write(params.base, params.database).await
    }
}
