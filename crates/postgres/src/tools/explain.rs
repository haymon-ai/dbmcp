//! MCP tool: `explain`.

use dbmcp_server::types::{ExplainResponse, PinnedExplainRequest, UnpinnedExplainRequest};
use dbmcp_server::{Mode, ToolDefinition, ToolExecution};
use rmcp::model::ToolAnnotations;
use sailfish::TemplateSimple;

use crate::PostgresBackend;
use crate::error::ToolError;

/// Description of `explain` for one mode, rendered from `templates/tools/explain.md`.
#[derive(TemplateSimple)]
#[template(path = "tools/explain.md")]
struct Description {
    _mode: Mode,
}

/// Marker type for the `explain` MCP tool.
pub(crate) struct ExplainTool;

impl ToolDefinition for ExplainTool {
    type Output = ExplainResponse;
    type Error = ToolError;

    fn name() -> &'static str {
        "explain"
    }

    fn title() -> &'static str {
        "Explain"
    }

    fn description(mode: Mode) -> String {
        Description { _mode: mode }
            .render_once()
            .expect("explain description template renders")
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
