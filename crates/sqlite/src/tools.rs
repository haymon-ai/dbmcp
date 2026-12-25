//! This source's side of the shared tools in [`dbmcp_backend::tools`]: their
//! descriptions and one `invoke` per request type.

use dbmcp_backend::tools::{ExplainTool, ObjectsTool, ReadTool, ToolDescription, WriteTool};
use dbmcp_mcp::ToolExecution;
use dbmcp_source::Mode;
use dbmcp_source::types::{ReadRequest, WriteRequest};
use sailfish::TemplateSimple;

use crate::SqliteSource;
use crate::types::{ExplainRequest, ObjectsRequest};

#[derive(TemplateSimple)]
#[template(path = "tools/objects.md")]
struct ObjectsTemplate<'a> {
    prefix: &'a str,
}

impl ToolDescription<ObjectsTool> for SqliteSource {
    fn description(_mode: Mode, prefix: &str) -> String {
        ObjectsTemplate { prefix }
            .render_once()
            .expect("objects description template renders")
    }
}

impl ToolExecution<SqliteSource, ObjectsRequest> for ObjectsTool {
    async fn invoke(source: &SqliteSource, params: ObjectsRequest) -> Result<Self::Output, Self::Error> {
        source.objects(params).await
    }
}

#[derive(TemplateSimple)]
#[template(path = "tools/read.md")]
struct ReadTemplate<'a> {
    mode: Mode,
    prefix: &'a str,
}

impl ToolDescription<ReadTool> for SqliteSource {
    fn description(mode: Mode, prefix: &str) -> String {
        ReadTemplate { mode, prefix }
            .render_once()
            .expect("read description template renders")
    }
}

impl ToolExecution<SqliteSource, ReadRequest> for ReadTool {
    async fn invoke(source: &SqliteSource, params: ReadRequest) -> Result<Self::Output, Self::Error> {
        source.read(params).await
    }
}

#[derive(TemplateSimple)]
#[template(path = "tools/write.md")]
struct WriteTemplate<'a> {
    mode: Mode,
    prefix: &'a str,
}

impl ToolDescription<WriteTool> for SqliteSource {
    fn description(mode: Mode, prefix: &str) -> String {
        WriteTemplate { mode, prefix }
            .render_once()
            .expect("write description template renders")
    }
}

impl ToolExecution<SqliteSource, WriteRequest> for WriteTool {
    async fn invoke(source: &SqliteSource, params: WriteRequest) -> Result<Self::Output, Self::Error> {
        source.write(params).await
    }
}

#[derive(TemplateSimple)]
#[template(path = "tools/explain.md")]
struct ExplainTemplate<'a> {
    mode: Mode,
    prefix: &'a str,
}

impl ToolDescription<ExplainTool> for SqliteSource {
    fn description(mode: Mode, prefix: &str) -> String {
        ExplainTemplate { mode, prefix }
            .render_once()
            .expect("explain description template renders")
    }
}

impl ToolExecution<SqliteSource, ExplainRequest> for ExplainTool {
    async fn invoke(source: &SqliteSource, params: ExplainRequest) -> Result<Self::Output, Self::Error> {
        source.explain(params).await
    }
}
