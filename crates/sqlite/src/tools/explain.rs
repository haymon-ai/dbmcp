//! MCP tool: `explain`.

use std::borrow::Cow;

use dbmcp_server::types::ExplainResponse;
use dbmcp_server::{ToolDefinition, ToolExecution};
use rmcp::model::ToolAnnotations;

use crate::SqliteBackend;
use crate::error::ToolError;
use crate::types::ExplainRequest;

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

impl ToolExecution<SqliteBackend, ExplainRequest> for ExplainTool {
    async fn invoke(backend: &SqliteBackend, params: ExplainRequest) -> Result<Self::Output, Self::Error> {
        backend.explain(params).await
    }
}
