//! The MCP side of [`SqliteSource`]: its server instructions and the tools it registers.

use dbmcp_mcp::{Features, ToolManager};
use dbmcp_source::Mode;
use dbmcp_source::types::{ReadRequest, WriteRequest};
use sailfish::TemplateSimple;

use crate::SqliteSource;
use crate::tools::{ExplainTool, ObjectsTool, ReadTool, WriteTool};
use crate::types::{ExplainRequest, ObjectsRequest};

#[derive(TemplateSimple)]
#[template(path = "server/instructions.md")]
struct Instructions {
    mode: Mode,
}

/// Renders the server instructions for `mode`.
///
/// # Panics
///
/// Panics if the instructions template fails to render.
fn build_instructions(mode: Mode) -> String {
    Instructions { mode }
        .render_once()
        .expect("instructions template renders")
}

/// Builds the tools, without `write` in read-only mode.
fn build_tools(mode: Mode) -> ToolManager<SqliteSource> {
    let tools = ToolManager::new()
        .register::<ObjectsTool, ObjectsRequest>(mode)
        .register::<ReadTool, ReadRequest>(mode)
        .register::<ExplainTool, ExplainRequest>(mode);
    if mode.readonly {
        tools
    } else {
        tools.register::<WriteTool, WriteRequest>(mode)
    }
}

impl Features for SqliteSource {
    fn tools(&self) -> ToolManager<Self> {
        build_tools(self.mode)
    }

    fn instructions(&self) -> String {
        build_instructions(self.mode)
    }
}

#[cfg(test)]
mod tests {
    use dbmcp_source::Timeout;

    use super::*;

    /// Every combination of the mode switches, pinned as `SQLite` always is.
    fn modes() -> impl Iterator<Item = Mode> {
        (0..16_u8).map(|bits| Mode {
            readonly: bits & 1 != 0,
            pinned: true,
            rules: bits & 2 != 0,
            masking: bits & 4 != 0,
            timeout: (bits & 8 != 0).then_some(Timeout { default: 30, max: 120 }),
        })
    }

    #[test]
    fn texts_name_only_present_tools_and_parameters() {
        for mode in modes() {
            let instructions = build_instructions(mode);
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
                build_tools(mode)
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
}
