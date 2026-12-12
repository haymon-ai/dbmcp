//! MCP tool: `explain`.

use std::borrow::Cow;

use dbmcp_server::types::{ExplainResponse, PinnedExplainRequest, UnpinnedExplainRequest};
use dbmcp_server::{ToolDefinition, ToolExecution};
use rmcp::model::ToolAnnotations;

use crate::PostgresBackend;
use crate::error::ToolError;

const NAME: &str = "explain";
const TITLE: &str = "Explain";
const DESCRIPTION: &str = include_str!("../../assets/tools/explain/default.md");

/// Marker type for the `explain` MCP tool.
pub(crate) struct ExplainTool;

impl ToolDefinition for ExplainTool {
    type Output = ExplainResponse;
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

impl ToolExecution<PostgresBackend, PinnedExplainRequest> for ExplainTool {
    async fn invoke(backend: &PostgresBackend, params: PinnedExplainRequest) -> Result<Self::Output, Self::Error> {
        backend.explain(params, None).await
    }
}

impl ToolExecution<PostgresBackend, UnpinnedExplainRequest> for ExplainTool {
    async fn invoke(backend: &PostgresBackend, params: UnpinnedExplainRequest) -> Result<Self::Output, Self::Error> {
        backend.explain(params.base, params.database).await
    }
}
