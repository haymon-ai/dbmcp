//! MCP tool: `explain`.

use dbmcp_mcp::{ToolDefinition, ToolExecution};
use dbmcp_source::Mode;
use dbmcp_source::types::{ExplainRequest, ExplainResponse, UnpinnedExplainRequest};
use rmcp::model::ToolAnnotations;
use sailfish::TemplateSimple;

use crate::PostgresSource;
use dbmcp_backend::ToolError;

#[derive(TemplateSimple)]
#[template(path = "tools/explain.md")]
struct Description<'a> {
    mode: Mode,
    prefix: &'a str,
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

    fn description(mode: Mode, prefix: &str) -> String {
        Description { mode, prefix }
            .render_once()
            .expect("explain description template renders")
    }

    fn annotations() -> ToolAnnotations {
        ToolAnnotations::new()
            .read_only(true)
            .destructive(false)
            .idempotent(true)
            .open_world(false)
    }
}

impl ToolExecution<PostgresSource, ExplainRequest> for ExplainTool {
    async fn invoke(source: &PostgresSource, params: ExplainRequest) -> Result<Self::Output, Self::Error> {
        source.explain(params, None).await
    }
}

impl ToolExecution<PostgresSource, UnpinnedExplainRequest> for ExplainTool {
    async fn invoke(source: &PostgresSource, params: UnpinnedExplainRequest) -> Result<Self::Output, Self::Error> {
        source.explain(params.base, params.database).await
    }
}
