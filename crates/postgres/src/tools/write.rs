//! MCP tool: `write`.

use std::borrow::Cow;

use dbmcp_server::types::{PinnedWriteRequest, UnpinnedWriteRequest, WriteResponse};
use dbmcp_server::{Mode, ToolDefinition, ToolExecution};
use rmcp::model::ToolAnnotations;
use sailfish::TemplateSimple;

use crate::PostgresBackend;
use crate::error::ToolError;

const NAME: &str = "write";
const TITLE: &str = "Write";

/// Description of `write`, rendered from `templates/tools/write.md`.
#[derive(TemplateSimple)]
#[template(path = "tools/write.md")]
struct Description;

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

    fn description(_: Mode) -> Cow<'static, str> {
        Description
            .render_once()
            .expect("write description template renders")
            .into()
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
