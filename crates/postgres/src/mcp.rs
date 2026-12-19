//! MCP tools and server instructions for [`PostgresSource`].

use dbmcp_mcp::{Features, ToolManager};
use dbmcp_source::Mode;
use dbmcp_source::types::{
    ExplainRequest, ReadRequest, UnpinnedExplainRequest, UnpinnedReadRequest, UnpinnedWriteRequest, WriteRequest,
};
use sailfish::TemplateSimple;

use crate::PostgresSource;
use crate::tools::{ExplainTool, ObjectsTool, ReadTool, WriteTool};
use crate::types::{ObjectsRequest, UnpinnedObjectsRequest};

#[derive(TemplateSimple)]
#[template(path = "server/instructions.md")]
struct Instructions {
    mode: Mode,
}

impl Features for PostgresSource {
    const BACKEND: &'static str = "PostgreSQL";

    fn tools(&self, tools: ToolManager<Self>) -> ToolManager<Self> {
        let mode = self.mode;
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

    use dbmcp_mcp::ToolDefinition;
    use dbmcp_policy::Privacy;
    use dbmcp_source::Timeout;
    use dbmcp_types::database;

    use super::*;

    /// Every combination of the mode switches.
    fn modes() -> impl Iterator<Item = Mode> {
        (0..32_u8).map(|bits| Mode {
            readonly: bits & 1 != 0,
            pinned: bits & 2 != 0,
            rules: bits & 4 != 0,
            masking: bits & 8 != 0,
            timeout: (bits & 16 != 0).then_some(Timeout { default: 30, max: 120 }),
        })
    }

    #[tokio::test]
    async fn texts_name_only_present_tools_and_parameters() {
        for mode in modes() {
            let source = PostgresSource::new(
                &database::Config {
                    backend: database::Backend::Postgres,
                    ..database::Config::default()
                },
                Privacy::default(),
                mode,
                Arc::default(),
            );
            let instructions = source.instructions();
            assert_eq!(
                instructions.contains("This server is read-only."),
                mode.readonly,
                "{mode:?}"
            );
            assert_eq!(
                instructions.contains("A masked value is final."),
                mode.masking,
                "{mode:?}"
            );
            let tools = source.tools(ToolManager::new()).list_all();
            let mut registered: Vec<&str> = tools.iter().map(|tool| tool.name.as_ref()).collect();
            registered.sort_unstable();
            let expected: &[&str] = if mode.readonly {
                &["explain", "objects", "read"]
            } else {
                &["explain", "objects", "read", "write"]
            };
            assert_eq!(registered, expected, "{mode:?}");
            let mut texts = vec![instructions];
            texts.extend(
                tools
                    .iter()
                    .filter_map(|tool| tool.description.as_deref().map(str::to_owned)),
            );
            let named = |word: &str| texts.iter().any(|text| text.contains(word));
            assert_eq!(named("`write`"), !mode.readonly, "{mode:?}");
            assert_eq!(
                named("`database`") || named("kind=\"database\""),
                !mode.pinned,
                "{mode:?}"
            );
            assert_eq!(named("`timeout`"), mode.timeout.is_some(), "{mode:?}");
            assert_eq!(named("default 30, up to 120."), mode.timeout.is_some(), "{mode:?}");
            assert!(named("`objects`"), "{mode:?}");
        }
    }

    #[test]
    fn a_prefix_reaches_every_sibling_tool_name() {
        for mode in modes() {
            let texts = [
                ObjectsTool::description(mode, "sales_"),
                ReadTool::description(mode, "sales_"),
                ExplainTool::description(mode, "sales_"),
                WriteTool::description(mode, "sales_"),
            ];
            for text in &texts {
                for tool in ["objects", "read", "explain", "write"] {
                    assert!(!text.contains(&format!("`{tool}`")), "{mode:?}: {text}");
                }
            }
            for tool in ["objects", "read", "explain"] {
                let name = format!("`sales_{tool}`");
                assert!(texts.iter().any(|text| text.contains(&name)), "{mode:?}: {name}");
            }
        }
    }
}
