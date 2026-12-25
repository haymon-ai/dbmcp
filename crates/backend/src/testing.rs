//! Checks the source crates' tests share.

use dbmcp_mcp::{Features, ToolManager};
use dbmcp_source::{Mode, Timeout};

use crate::tools::{ExplainTool, ObjectsTool, ReadTool, ToolDescription, WriteTool};

/// Every combination of the mode switches.
pub fn modes() -> impl Iterator<Item = Mode> {
    (0..32_u8).map(|bits| Mode {
        readonly: bits & 1 != 0,
        pinned: bits & 2 != 0,
        rules: bits & 4 != 0,
        masking: bits & 8 != 0,
        timeout: (bits & 16 != 0).then_some(Timeout { default: 30, max: 120 }),
    })
}

/// Asserts that `source`'s texts name only the tools and parameters its mode offers.
///
/// # Panics
///
/// On any mismatch.
pub fn assert_texts_match_mode<S: Features>(source: &S) {
    let mode = source.mode();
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
    let mut texts = vec![instructions.as_str()];
    texts.extend(tools.iter().filter_map(|tool| tool.description.as_deref()));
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

/// Asserts that `S`'s four tool descriptions name siblings only with the prefix.
///
/// # Panics
///
/// On any mismatch.
pub fn assert_prefix_reaches_siblings<S>(mode: Mode)
where
    S: ToolDescription<ObjectsTool>
        + ToolDescription<ReadTool>
        + ToolDescription<ExplainTool>
        + ToolDescription<WriteTool>,
{
    let texts = [
        <S as ToolDescription<ObjectsTool>>::description(mode, "sales_"),
        <S as ToolDescription<ReadTool>>::description(mode, "sales_"),
        <S as ToolDescription<ExplainTool>>::description(mode, "sales_"),
        <S as ToolDescription<WriteTool>>::description(mode, "sales_"),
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
