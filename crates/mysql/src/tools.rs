//! PROTOTYPE (throwaway): this source's side of the shared tool shapes in
//! [`dbmcp_mcp::tool`]: one [`ToolDescription`] impl per tool marker, returning one of
//! this crate's templates, and one `invoke` per request type, each forwarding to
//! [`operations`](crate::operations).

use dbmcp_mcp::{ToolDescription, ToolExecution};
use dbmcp_source::Mode;
use dbmcp_source::types::{
    ExplainRequest, ReadRequest, UnpinnedExplainRequest, UnpinnedReadRequest, UnpinnedWriteRequest, WriteRequest,
};
use sailfish::TemplateSimple;

use crate::MysqlSource;
use crate::types::{ObjectsRequest, UnpinnedObjectsRequest};

pub(crate) use dbmcp_mcp::{ExplainTool, ObjectsTool, ReadTool, WriteTool};

/// Description template of the `objects` tool.
#[derive(Debug, TemplateSimple)]
#[template(path = "tools/objects.md")]
pub struct ObjectsTemplate<'a> {
    mode: Mode,
    prefix: &'a str,
}

impl ToolDescription<ObjectsTool> for MysqlSource {
    type Template<'a> = ObjectsTemplate<'a>;

    fn template(mode: Mode, prefix: &str) -> ObjectsTemplate<'_> {
        ObjectsTemplate { mode, prefix }
    }
}

impl ToolExecution<MysqlSource, ObjectsRequest> for ObjectsTool {
    async fn invoke(source: &MysqlSource, params: ObjectsRequest) -> Result<Self::Output, Self::Error> {
        source.objects(params, None).await
    }
}

impl ToolExecution<MysqlSource, UnpinnedObjectsRequest> for ObjectsTool {
    async fn invoke(source: &MysqlSource, params: UnpinnedObjectsRequest) -> Result<Self::Output, Self::Error> {
        source.objects(params.base, params.database).await
    }
}

/// Description template of the `read` tool.
#[derive(Debug, TemplateSimple)]
#[template(path = "tools/read.md")]
pub struct ReadTemplate<'a> {
    mode: Mode,
    prefix: &'a str,
}

impl ToolDescription<ReadTool> for MysqlSource {
    type Template<'a> = ReadTemplate<'a>;

    fn template(mode: Mode, prefix: &str) -> ReadTemplate<'_> {
        ReadTemplate { mode, prefix }
    }
}

impl ToolExecution<MysqlSource, ReadRequest> for ReadTool {
    async fn invoke(source: &MysqlSource, params: ReadRequest) -> Result<Self::Output, Self::Error> {
        source.read(params, None).await
    }
}

impl ToolExecution<MysqlSource, UnpinnedReadRequest> for ReadTool {
    async fn invoke(source: &MysqlSource, params: UnpinnedReadRequest) -> Result<Self::Output, Self::Error> {
        source.read(params.base, params.database).await
    }
}

/// Description template of the `write` tool.
#[derive(Debug, TemplateSimple)]
#[template(path = "tools/write.md")]
pub struct WriteTemplate<'a> {
    mode: Mode,
    prefix: &'a str,
}

impl ToolDescription<WriteTool> for MysqlSource {
    type Template<'a> = WriteTemplate<'a>;

    fn template(mode: Mode, prefix: &str) -> WriteTemplate<'_> {
        WriteTemplate { mode, prefix }
    }
}

impl ToolExecution<MysqlSource, WriteRequest> for WriteTool {
    async fn invoke(source: &MysqlSource, params: WriteRequest) -> Result<Self::Output, Self::Error> {
        source.write(params, None).await
    }
}

impl ToolExecution<MysqlSource, UnpinnedWriteRequest> for WriteTool {
    async fn invoke(source: &MysqlSource, params: UnpinnedWriteRequest) -> Result<Self::Output, Self::Error> {
        source.write(params.base, params.database).await
    }
}

/// Description template of the `explain` tool.
#[derive(Debug, TemplateSimple)]
#[template(path = "tools/explain.md")]
pub struct ExplainTemplate<'a> {
    mode: Mode,
    prefix: &'a str,
}

impl ToolDescription<ExplainTool> for MysqlSource {
    type Template<'a> = ExplainTemplate<'a>;

    fn template(mode: Mode, prefix: &str) -> ExplainTemplate<'_> {
        ExplainTemplate { mode, prefix }
    }
}

impl ToolExecution<MysqlSource, ExplainRequest> for ExplainTool {
    async fn invoke(source: &MysqlSource, params: ExplainRequest) -> Result<Self::Output, Self::Error> {
        source.explain(params, None).await
    }
}

impl ToolExecution<MysqlSource, UnpinnedExplainRequest> for ExplainTool {
    async fn invoke(source: &MysqlSource, params: UnpinnedExplainRequest) -> Result<Self::Output, Self::Error> {
        source.explain(params.base, params.database).await
    }
}
