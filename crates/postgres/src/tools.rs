//! This source's side of the shared tools in [`dbmcp_backend::tools`]: their
//! descriptions and one `invoke` per request type.

use dbmcp_backend::tools::{ExplainTool, ObjectsTool, ReadTool, ToolDescription, WriteTool};
use dbmcp_mcp::ToolExecution;
use dbmcp_source::Mode;
use dbmcp_source::types::{
    ExplainRequest, ReadRequest, UnpinnedExplainRequest, UnpinnedReadRequest, UnpinnedWriteRequest, WriteRequest,
};
use sailfish::TemplateSimple;

use crate::PostgresSource;
use crate::types::{ObjectsRequest, UnpinnedObjectsRequest};

#[derive(TemplateSimple)]
#[template(path = "tools/objects.md")]
struct ObjectsTemplate<'a> {
    mode: Mode,
    prefix: &'a str,
}

impl ToolDescription<ObjectsTool> for PostgresSource {
    fn description(mode: Mode, prefix: &str) -> String {
        ObjectsTemplate { mode, prefix }
            .render_once()
            .expect("objects description template renders")
    }
}

impl ToolExecution<PostgresSource, ObjectsRequest> for ObjectsTool {
    async fn invoke(source: &PostgresSource, params: ObjectsRequest) -> Result<Self::Output, Self::Error> {
        source.objects(params, None).await
    }
}

impl ToolExecution<PostgresSource, UnpinnedObjectsRequest> for ObjectsTool {
    async fn invoke(source: &PostgresSource, params: UnpinnedObjectsRequest) -> Result<Self::Output, Self::Error> {
        source.objects(params.base, params.database).await
    }
}

#[derive(TemplateSimple)]
#[template(path = "tools/read.md")]
struct ReadTemplate<'a> {
    mode: Mode,
    prefix: &'a str,
}

impl ToolDescription<ReadTool> for PostgresSource {
    fn description(mode: Mode, prefix: &str) -> String {
        ReadTemplate { mode, prefix }
            .render_once()
            .expect("read description template renders")
    }
}

impl ToolExecution<PostgresSource, ReadRequest> for ReadTool {
    async fn invoke(source: &PostgresSource, params: ReadRequest) -> Result<Self::Output, Self::Error> {
        source.read(params, None).await
    }
}

impl ToolExecution<PostgresSource, UnpinnedReadRequest> for ReadTool {
    async fn invoke(source: &PostgresSource, params: UnpinnedReadRequest) -> Result<Self::Output, Self::Error> {
        source.read(params.base, params.database).await
    }
}

#[derive(TemplateSimple)]
#[template(path = "tools/write.md")]
struct WriteTemplate<'a> {
    mode: Mode,
    prefix: &'a str,
}

impl ToolDescription<WriteTool> for PostgresSource {
    fn description(mode: Mode, prefix: &str) -> String {
        WriteTemplate { mode, prefix }
            .render_once()
            .expect("write description template renders")
    }
}

impl ToolExecution<PostgresSource, WriteRequest> for WriteTool {
    async fn invoke(source: &PostgresSource, params: WriteRequest) -> Result<Self::Output, Self::Error> {
        source.write(params, None).await
    }
}

impl ToolExecution<PostgresSource, UnpinnedWriteRequest> for WriteTool {
    async fn invoke(source: &PostgresSource, params: UnpinnedWriteRequest) -> Result<Self::Output, Self::Error> {
        source.write(params.base, params.database).await
    }
}

#[derive(TemplateSimple)]
#[template(path = "tools/explain.md")]
struct ExplainTemplate<'a> {
    mode: Mode,
    prefix: &'a str,
}

impl ToolDescription<ExplainTool> for PostgresSource {
    fn description(mode: Mode, prefix: &str) -> String {
        ExplainTemplate { mode, prefix }
            .render_once()
            .expect("explain description template renders")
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
