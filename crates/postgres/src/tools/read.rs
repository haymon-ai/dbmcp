//! MCP tool: `read`.

use std::borrow::Cow;

use dbmcp_server::types::{PinnedReadRequest, ReadResponse, UnpinnedReadRequest};
use dbmcp_server::{ToolDefinition, ToolExecution};
use rmcp::model::ToolAnnotations;

use crate::PostgresBackend;
use crate::error::ToolError;

const NAME: &str = "read";
const TITLE: &str = "Read";
const DESCRIPTION: &str = include_str!("../../assets/tools/read/default.md");

/// Marker type for the `read` MCP tool.
pub(crate) struct ReadTool;

impl ToolDefinition for ReadTool {
    type Output = ReadResponse;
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
            .open_world(true)
    }
}

impl ToolExecution<PostgresBackend, PinnedReadRequest> for ReadTool {
    async fn invoke(backend: &PostgresBackend, params: PinnedReadRequest) -> Result<Self::Output, Self::Error> {
        backend.read(params, None).await
    }
}

impl ToolExecution<PostgresBackend, UnpinnedReadRequest> for ReadTool {
    async fn invoke(backend: &PostgresBackend, params: UnpinnedReadRequest) -> Result<Self::Output, Self::Error> {
        backend.read(params.base, params.database).await
    }
}
