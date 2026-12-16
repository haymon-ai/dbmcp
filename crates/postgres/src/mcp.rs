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
    fn tools(&self) -> ToolManager<Self> {
        let mode = self.mode;
        let mut tools = if mode.pinned {
            ToolManager::new()
                .register::<ObjectsTool, ObjectsRequest>(mode)
                .register::<ReadTool, ReadRequest>(mode)
                .register::<ExplainTool, ExplainRequest>(mode)
        } else {
            ToolManager::new()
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
}

#[cfg(test)]
mod tests {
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
            let mut texts = vec![instructions];
            texts.extend(
                source
                    .tools()
                    .list_all()
                    .into_iter()
                    .filter_map(|tool| tool.description.map(std::borrow::Cow::into_owned)),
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

    #[tokio::test]
    async fn tools_follow_the_mode() {
        for mode in modes() {
            let source = PostgresSource::new(
                &database::Config {
                    backend: database::Backend::Postgres,
                    ..database::Config::default()
                },
                Privacy::default(),
                mode,
            );
            let mut names: Vec<String> = source
                .tools()
                .list_all()
                .into_iter()
                .map(|tool| tool.name.into_owned())
                .collect();
            names.sort();
            let expected: &[&str] = if mode.readonly {
                &["explain", "objects", "read"]
            } else {
                &["explain", "objects", "read", "write"]
            };
            assert_eq!(names, expected, "{mode:?}");
        }
    }
}
