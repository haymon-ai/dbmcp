//! MCP tools and server instructions for [`SqliteSource`].

use dbmcp_mcp::{Features, ToolManager};
use dbmcp_source::Mode;
use dbmcp_source::types::{ReadRequest, WriteRequest};
use sailfish::TemplateSimple;

use crate::tools::{ExplainTool, ObjectsTool, ReadTool, WriteTool};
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

    fn tools(&self, tools: ToolManager<Self>) -> ToolManager<Self> {
        let mode = self.mode;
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

    fn instructions(&self) -> String {
        Instructions { mode: self.mode }
            .render_once()
            .expect("instructions template renders")
    }

    fn mode(&self) -> Mode {
        self.mode
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use dbmcp_backend::testing;
    use dbmcp_mcp::ToolDefinition;
    use dbmcp_policy::Privacy;
    use dbmcp_types::database;

    use super::*;

    #[tokio::test]
    async fn texts_name_only_present_tools_and_parameters() {
        for mode in testing::modes().filter(|mode| mode.pinned) {
            testing::assert_texts_match_mode(&SqliteSource::new(
                &database::Config {
                    backend: database::Backend::Sqlite,
                    name: Some(":memory:".into()),
                    ..database::Config::default()
                },
                Privacy::default(),
                mode,
                Arc::default(),
            ));
        }
    }

    #[test]
    fn a_prefix_reaches_every_sibling_tool_name() {
        for mode in testing::modes().filter(|mode| mode.pinned) {
            testing::assert_prefix_reaches_siblings(
                mode,
                [
                    <ObjectsTool as ToolDefinition<SqliteSource>>::description,
                    <ReadTool as ToolDefinition<SqliteSource>>::description,
                    <ExplainTool as ToolDefinition<SqliteSource>>::description,
                    <WriteTool as ToolDefinition<SqliteSource>>::description,
                ],
            );
        }
    }
}
