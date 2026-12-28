//! MCP tools and server instructions for [`SqliteSource`].

use dbmcp_mcp::{ExplainTool, Features, ObjectsTool, ReadTool, ToolManager, WriteTool};
use dbmcp_source::Mode;
use dbmcp_source::types::{ReadRequest, WriteRequest};
use sailfish::TemplateSimple;

use crate::types::{ExplainRequest, ObjectsRequest};
use crate::{SqliteSource, ToolError};

#[derive(TemplateSimple)]
#[template(path = "server/instructions.md")]
struct Instructions {
    mode: Mode,
}

impl Features for SqliteSource {
    const BACKEND: &'static str = "SQLite";
    type Error = ToolError;

    fn tools(mode: Mode, tools: ToolManager<Self>) -> ToolManager<Self> {
        let tools = tools
            .register::<ObjectsTool, ObjectsRequest>(mode)
            .register::<ReadTool, ReadRequest>(mode)
            .register::<ExplainTool, ExplainRequest>(mode);
        if mode.readonly {
            tools
        } else {
            tools.register::<WriteTool, WriteRequest>(mode)
        }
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
        for mode in testing::modes().filter(|mode| mode.pinned) {
            testing::assert_texts_match_mode::<SqliteSource>(mode);
        }
    }

    #[test]
    fn a_prefix_reaches_every_sibling_tool_name() {
        for mode in testing::modes().filter(|mode| mode.pinned) {
            testing::assert_prefix_reaches_siblings::<SqliteSource>(mode);
        }
    }
}
