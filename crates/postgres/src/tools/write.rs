//! MCP tool: `write`.

use std::borrow::Cow;
use std::sync::Arc;

use dbmcp_server::types::{UnpinnedWriteRequest, WriteResponse};
use dbmcp_server::{input_schema, output_schema};
use rmcp::handler::server::router::tool::{AsyncTool, ToolBase};
use rmcp::model::{JsonObject, ToolAnnotations};

use crate::PostgresBackend;
use crate::error::ToolError;

const NAME: &str = "write";
const TITLE: &str = "Write";
const DESCRIPTION: &str = include_str!("../../assets/tools/write/default.md");

/// Marker type for the `write` MCP tool.
pub(crate) struct WriteTool<const PINNED: bool>;

impl<const PINNED: bool> ToolBase for WriteTool<PINNED> {
    type Parameter = UnpinnedWriteRequest;
    type Output = WriteResponse;
    type Error = ToolError;

    fn name() -> Cow<'static, str> {
        NAME.into()
    }

    fn title() -> Option<String> {
        Some(TITLE.into())
    }

    fn description() -> Option<Cow<'static, str>> {
        Some(DESCRIPTION.into())
    }

    fn input_schema() -> Option<Arc<JsonObject>> {
        Some(input_schema::<Self::Parameter>(PINNED))
    }

    fn output_schema() -> Option<Arc<JsonObject>> {
        Some(output_schema::<Self::Output>())
    }

    fn annotations() -> Option<ToolAnnotations> {
        Some(
            ToolAnnotations::new()
                .read_only(false)
                .destructive(true)
                .idempotent(false)
                .open_world(true),
        )
    }
}

impl<const PINNED: bool> AsyncTool<PostgresBackend> for WriteTool<PINNED> {
    async fn invoke(backend: &PostgresBackend, params: Self::Parameter) -> Result<Self::Output, Self::Error> {
        backend.write(params.base, params.database).await
    }
}
