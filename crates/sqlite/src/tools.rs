//! PROTOTYPE (throwaway): this source's side of the shared tool shapes in
//! [`dbmcp_mcp::tool`]: one [`ToolDescription`] impl per tool marker, returning one of
//! this crate's templates, and one `invoke` per request type, each forwarding to
//! [`operations`](crate::operations).

use dbmcp_mcp::{ToolDescription, ToolExecution};
use dbmcp_source::Mode;
use dbmcp_source::types::{ReadRequest, WriteRequest};
use sailfish::TemplateSimple;

use crate::SqliteSource;
use crate::types::{ExplainRequest, ObjectsRequest};

pub(crate) use dbmcp_mcp::{ExplainTool, ObjectsTool, ReadTool, WriteTool};

/// Description template of the `objects` tool.
#[derive(Debug, TemplateSimple)]
#[template(path = "tools/objects.md")]
pub struct ObjectsTemplate<'a> {
    prefix: &'a str,
}

impl ToolDescription<ObjectsTool> for SqliteSource {
    type Template<'a> = ObjectsTemplate<'a>;

    fn template(_mode: Mode, prefix: &str) -> ObjectsTemplate<'_> {
        ObjectsTemplate { prefix }
    }
}

impl ToolExecution<SqliteSource, ObjectsRequest> for ObjectsTool {
    async fn invoke(source: &SqliteSource, params: ObjectsRequest) -> Result<Self::Output, Self::Error> {
        source.objects(params).await
    }
}

/// Description template of the `read` tool.
#[derive(Debug, TemplateSimple)]
#[template(path = "tools/read.md")]
pub struct ReadTemplate<'a> {
    mode: Mode,
    prefix: &'a str,
}

impl ToolDescription<ReadTool> for SqliteSource {
    type Template<'a> = ReadTemplate<'a>;

    fn template(mode: Mode, prefix: &str) -> ReadTemplate<'_> {
        ReadTemplate { mode, prefix }
    }
}

impl ToolExecution<SqliteSource, ReadRequest> for ReadTool {
    async fn invoke(source: &SqliteSource, params: ReadRequest) -> Result<Self::Output, Self::Error> {
        source.read(params).await
    }
}

/// Description template of the `write` tool.
#[derive(Debug, TemplateSimple)]
#[template(path = "tools/write.md")]
pub struct WriteTemplate<'a> {
    mode: Mode,
    prefix: &'a str,
}

impl ToolDescription<WriteTool> for SqliteSource {
    type Template<'a> = WriteTemplate<'a>;

    fn template(mode: Mode, prefix: &str) -> WriteTemplate<'_> {
        WriteTemplate { mode, prefix }
    }
}

impl ToolExecution<SqliteSource, WriteRequest> for WriteTool {
    async fn invoke(source: &SqliteSource, params: WriteRequest) -> Result<Self::Output, Self::Error> {
        source.write(params).await
    }
}

/// Description template of the `explain` tool.
#[derive(Debug, TemplateSimple)]
#[template(path = "tools/explain.md")]
pub struct ExplainTemplate<'a> {
    mode: Mode,
    prefix: &'a str,
}

impl ToolDescription<ExplainTool> for SqliteSource {
    type Template<'a> = ExplainTemplate<'a>;

    fn template(mode: Mode, prefix: &str) -> ExplainTemplate<'_> {
        ExplainTemplate { mode, prefix }
    }
}

impl ToolExecution<SqliteSource, ExplainRequest> for ExplainTool {
    async fn invoke(source: &SqliteSource, params: ExplainRequest) -> Result<Self::Output, Self::Error> {
        source.explain(params).await
    }
}
