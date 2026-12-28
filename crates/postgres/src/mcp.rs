//! MCP tools and server instructions for [`PostgresSource`].

use dbmcp_mcp::{ExplainTool, Features, ObjectsTool, ReadTool, ToolManager, WriteTool};
use dbmcp_source::Mode;
use dbmcp_source::types::{
    ExplainRequest, ReadRequest, UnpinnedExplainRequest, UnpinnedReadRequest, UnpinnedWriteRequest, WriteRequest,
};
use sailfish::TemplateSimple;

use crate::types::{ObjectsRequest, UnpinnedObjectsRequest};
use crate::{PostgresSource, ToolError};

#[derive(TemplateSimple)]
#[template(path = "server/instructions.md")]
struct Instructions {
    mode: Mode,
}

impl Features for PostgresSource {
    const BACKEND: &'static str = "PostgreSQL";
    type Error = ToolError;

    fn tools(mode: Mode, tools: ToolManager<Self>) -> ToolManager<Self> {
        let mut tools = if mode.pinned {
            tools
                .register::<ObjectsTool, ObjectsRequest>(mode)
                .register::<ReadTool, ReadRequest>(mode)
                .register::<ExplainTool, ExplainRequest>(mode)
        } else {
            tools
                .register::<ObjectsTool, UnpinnedObjectsRequest>(mode)
                .register::<ReadTool, UnpinnedReadRequest>(mode)
                .register::<ExplainTool, UnpinnedExplainRequest>(mode)
        };
        if !mode.readonly {
            tools = if mode.pinned {
                tools.register::<WriteTool, WriteRequest>(mode)
            } else {
                tools.register::<WriteTool, UnpinnedWriteRequest>(mode)
            };
        }
        tools
    }

    fn instructions(mode: Mode) -> String {
        Instructions { mode }
            .render_once()
            .expect("instructions template renders")
    }

    fn mode(&self) -> Mode {
        self.mode
    }
}

#[cfg(test)]
mod tests {
    use dbmcp_backend::testing;

    use super::*;

    #[test]
    fn texts_name_only_present_tools_and_parameters() {
        for mode in testing::modes() {
            testing::assert_texts_match_mode::<PostgresSource>(mode);
        }
    }

    #[test]
    fn a_prefix_reaches_every_sibling_tool_name() {
        for mode in testing::modes() {
            testing::assert_prefix_reaches_siblings::<PostgresSource>(mode);
        }
    }
}
