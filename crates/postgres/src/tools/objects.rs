//! MCP tool: `objects`.

use std::borrow::Cow;
use std::sync::Arc;

use dbmcp_server::{input_schema, output_schema};
use rmcp::handler::server::router::tool::{AsyncTool, ToolBase};
use rmcp::model::{JsonObject, ToolAnnotations};

use crate::PostgresBackend;
use crate::error::ToolError;
use crate::types::{ListObjectsResponse, UnpinnedObjectsRequest};

const NAME: &str = "objects";
const TITLE: &str = "Objects";
const DESCRIPTION_PINNED: &str = include_str!("../../assets/tools/objects/default.pinned.md");
const DESCRIPTION_UNPINNED: &str = include_str!("../../assets/tools/objects/default.md");

/// Marker type for the `objects` MCP tool.
pub(crate) struct ObjectsTool<const PINNED: bool>;

impl<const PINNED: bool> ToolBase for ObjectsTool<PINNED> {
    type Parameter = UnpinnedObjectsRequest;
    type Output = ListObjectsResponse;
    type Error = ToolError;

    fn name() -> Cow<'static, str> {
        NAME.into()
    }

    fn title() -> Option<String> {
        Some(TITLE.into())
    }

    fn description() -> Option<Cow<'static, str>> {
        Some(
            if PINNED {
                DESCRIPTION_PINNED
            } else {
                DESCRIPTION_UNPINNED
            }
            .into(),
        )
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
                .read_only(true)
                .destructive(false)
                .idempotent(true)
                .open_world(false),
        )
    }
}

impl<const PINNED: bool> AsyncTool<PostgresBackend> for ObjectsTool<PINNED> {
    async fn invoke(backend: &PostgresBackend, params: Self::Parameter) -> Result<Self::Output, Self::Error> {
        backend.objects(params.base, params.database).await
    }
}
