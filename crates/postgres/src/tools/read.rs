//! MCP tool: `read`.

use std::borrow::Cow;

use dbmcp_server::types::{PinnedReadRequest, ReadResponse, UnpinnedReadRequest};
use dbmcp_server::{Mode, ToolDefinition, ToolExecution};
use rmcp::model::ToolAnnotations;
use sailfish::TemplateSimple;

use crate::PostgresBackend;
use crate::error::ToolError;

const NAME: &str = "read";
const TITLE: &str = "Read";

/// Description of `read`, rendered from `templates/tools/read.md`.
#[derive(TemplateSimple)]
#[template(path = "tools/read.md")]
struct Description;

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

    fn description(_: Mode) -> Cow<'static, str> {
        Description
            .render_once()
            .expect("read description template renders")
            .into()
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
