//! MCP tool definitions and the manager that holds a source's tools.
//!
//! A tool implements [`ToolDefinition`] for what every argument type shares,
//! its description rendered for the server [`Mode`], and [`ToolExecution`] once
//! per argument type it accepts. A source builds its [`ToolManager`] in
//! [`Features::tools`] with [`ToolManager::register`], naming the mode and
//! the argument type for that mode itself.
//!
//! [`ObjectsTool`], [`ReadTool`], [`WriteTool`] and [`ExplainTool`] are the
//! four tools every source shares; a source adds a [`ToolDescription`] and
//! one [`ToolExecution`] per argument type.
//!
//! A registered tool runs only through the [`crate::Server`]'s call pipeline,
//! which adds the guards, redaction, the untrusted-data envelope and the
//! [`CallRecord`](crate::CallRecord).

use std::collections::BTreeMap;
use std::sync::Arc;

use dbmcp_source::types::{ExplainResponse, ListObjectsResponse, ReadResponse, WriteResponse};
use dbmcp_source::{Mode, Source};
use futures_util::future::BoxFuture;
use rmcp::ErrorData;
use rmcp::handler::server::tool::parse_json_object;
use rmcp::model::{ErrorCode, JsonObject, Tool, ToolAnnotations};
use schemars::JsonSchema;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::outcome::Outcome;
use crate::schema::{input_schema, output_schema};

/// Supplies extra context appended to selected tool error messages.
///
/// A [`Mount`](crate::Mount) carries it for its source's calls. The callback
/// sees the [`Outcome`] of each error a tool returns; when it returns
/// `Some(context)`, the message becomes `<message> (<context>)` before
/// [`Source::redact`] runs, so the context is redacted too.
#[derive(Clone)]
pub struct ErrorContext(Arc<ContextFn>);

/// Callback behind [`ErrorContext`]: returns context for a tool error, if any.
type ContextFn = dyn Fn(Outcome) -> Option<String> + Send + Sync;

impl ErrorContext {
    /// Creates a context from a callback evaluated on each error a tool returns.
    pub fn new(context: impl Fn(Outcome) -> Option<String> + Send + Sync + 'static) -> Self {
        Self(Arc::new(context))
    }

    /// The context for an error that ended as `outcome`, if any.
    pub(crate) fn note(&self, outcome: Outcome) -> Option<String> {
        (self.0)(outcome)
    }
}

impl std::fmt::Debug for ErrorContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ErrorContext").finish_non_exhaustive()
    }
}

/// The part of an MCP tool on source `S` shared by every argument type.
///
/// [`ToolExecution`] adds the call arguments and the invocation.
pub trait ToolDefinition<S: Source>: 'static {
    /// Structured result.
    type Output: Serialize + JsonSchema + 'static;
    /// Tool error, reported in-band.
    type Error: Into<ErrorData> + 'static;

    /// Tool name advertised in `tools/list`.
    fn name() -> &'static str;

    /// Human-readable title.
    fn title() -> &'static str;

    /// Description shown to the model in `mode`.
    ///
    /// Sibling tools are named `{prefix}{name}`; `prefix` is empty for a
    /// server with one source.
    fn description(mode: Mode, prefix: &str) -> String;

    /// Behaviour hints advertised in `tools/list`.
    fn annotations() -> ToolAnnotations;
}

/// Tool invocation on `S` with call arguments `P`.
///
/// A tool implements it once per argument type it accepts.
pub trait ToolExecution<S: Source, P: DeserializeOwned + JsonSchema + Send + 'static>: ToolDefinition<S> {
    /// Runs the tool on `source`.
    fn invoke(source: &S, params: P) -> impl Future<Output = Result<Self::Output, Self::Error>> + Send;
}

/// A source's description of tool `T`.
pub trait ToolDescription<T> {
    /// The description for `mode`; sibling tools are named `{prefix}{name}`.
    fn description(mode: Mode, prefix: &str) -> String;
}

/// How one run of a tool ended, before redaction and the envelope.
#[derive(Debug, PartialEq)]
pub(crate) enum Ran {
    Output(serde_json::Value),
    /// The arguments did not parse; the message quotes only them.
    Rejected(String),
    /// The tool, or the serialization of its output, failed.
    Failed {
        outcome: Outcome,
        /// The column-rule check that refused it, for a refusal only.
        gate: Option<String>,
        /// The error's message, unredacted.
        message: String,
    },
}

type Runner<S> = for<'a> fn(&'a S, JsonObject) -> BoxFuture<'a, Ran>;

/// Parses `arguments` as `P`, runs tool `T` on `source` and serializes its output.
fn run<S, T, P>(source: &S, arguments: JsonObject) -> BoxFuture<'_, Ran>
where
    S: Source,
    T: ToolExecution<S, P>,
    P: DeserializeOwned + JsonSchema + Send + 'static,
{
    Box::pin(async move {
        let params = match parse_json_object::<P>(arguments) {
            Ok(params) => params,
            Err(error) => return Ran::Rejected(error.message.into_owned()),
        };
        let invoked = T::invoke(source, params).await.map_err(Into::into).and_then(|output| {
            serde_json::to_value(output).map_err(|error| {
                ErrorData::internal_error(format!("Failed to serialize structured content: {error}"), None)
            })
        });
        match invoked {
            Ok(value) => Ran::Output(value),
            Err(error) => {
                let outcome = outcome(&error);
                Ran::Failed {
                    outcome,
                    gate: gate(&error, outcome).map(str::to_owned),
                    message: error.message.into_owned(),
                }
            }
        }
    })
}

struct Entry<S> {
    tool: Tool,
    run: Runner<S>,
}

impl<S> Clone for Entry<S> {
    fn clone(&self) -> Self {
        Self {
            tool: self.tool.clone(),
            run: self.run,
        }
    }
}

/// The tools of one source.
///
/// [`register`](Self::register) is the only way in, and tools run only through
/// the server's call pipeline, so every result gets the untrusted-data envelope.
pub struct ToolManager<S> {
    /// Each tool after its name without the naming's prefix.
    tools: BTreeMap<&'static str, Entry<S>>,
    naming: Naming,
}

/// What [`ToolManager::register`] adds to each tool's name, title and description.
#[derive(Clone, Default)]
struct Naming {
    prefix: String,
    title: String,
    head: String,
}

impl<S: Source> ToolManager<S> {
    /// An empty manager naming its tools bare.
    #[must_use]
    pub fn new() -> Self {
        Self {
            tools: BTreeMap::new(),
            naming: Naming::default(),
        }
    }

    /// An empty manager naming its tools for source `id` among several.
    ///
    /// Each tool is named `{id}_{name}`, titled `{title} ({id})`, and its
    /// description opens with the source's id and `backend`.
    pub(crate) fn named(id: &str, backend: &str) -> Self {
        Self {
            tools: BTreeMap::new(),
            naming: Naming {
                prefix: format!("{id}_"),
                title: format!(" ({id})"),
                head: format!("Source `{id}` ({backend}).\n\n"),
            },
        }
    }

    /// Adds tool `T` taking arguments `P`, described for `mode`.
    ///
    /// Each text block of the tool's results, error messages included, is
    /// wrapped in random `<untrusted-data-{id}>` boundaries; `structuredContent`
    /// is unchanged. Error messages pass through [`Source::redact`].
    #[must_use]
    pub fn register<T, P>(mut self, mode: Mode) -> Self
    where
        T: ToolExecution<S, P>,
        P: DeserializeOwned + JsonSchema + Send + 'static,
    {
        let Naming { prefix, title, head } = &self.naming;
        let tool = Tool::new(
            format!("{prefix}{}", T::name()),
            format!("{head}{}", T::description(mode, prefix)),
            input_schema::<P>(),
        )
        .with_title(format!("{}{title}", T::title()))
        .with_raw_output_schema(output_schema::<T::Output>())
        .with_annotations(T::annotations());
        self.tools.insert(
            T::name(),
            Entry {
                tool,
                run: run::<S, T, P>,
            },
        );
        self
    }

    /// Returns every registered tool, sorted by name.
    #[must_use]
    pub fn list_all(&self) -> Vec<Tool> {
        self.tools.values().map(|entry| entry.tool.clone()).collect()
    }

    /// Every tool after its unprefixed name, sorted by name.
    pub(crate) fn offered(&self) -> Vec<(&'static str, &Tool)> {
        self.tools.iter().map(|(name, entry)| (*name, &entry.tool)).collect()
    }

    /// Returns the tool named `name`, if registered.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Tool> {
        self.entry(name).map(|(_, entry)| &entry.tool)
    }

    /// Starts tool `name` on `source`, with its unprefixed name; `None` when
    /// no tool has that name. Nothing runs until the future is polled.
    pub(crate) fn run<'a>(
        &self,
        source: &'a S,
        name: &str,
        arguments: JsonObject,
    ) -> Option<(&'static str, BoxFuture<'a, Ran>)> {
        let (bare, entry) = self.entry(name)?;
        Some((bare, (entry.run)(source, arguments)))
    }

    /// The tool advertised as `name`, after its unprefixed name.
    fn entry(&self, name: &str) -> Option<(&'static str, &Entry<S>)> {
        let bare = name.strip_prefix(self.naming.prefix.as_str())?;
        self.tools.get_key_value(bare).map(|(bare, entry)| (*bare, entry))
    }
}

impl<S> Clone for ToolManager<S> {
    fn clone(&self) -> Self {
        Self {
            tools: self.tools.clone(),
            naming: self.naming.clone(),
        }
    }
}

impl<S> std::fmt::Debug for ToolManager<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolManager").finish_non_exhaustive()
    }
}

impl<S: Source> Default for ToolManager<S> {
    fn default() -> Self {
        Self::new()
    }
}

/// What a source offers MCP clients: its tools and server instructions.
pub trait Features: Source + Sized {
    /// The database product, as the model reads it, e.g. `PostgreSQL`.
    const BACKEND: &'static str;

    /// Error this source's tools return, reported in-band.
    type Error: Into<ErrorData> + 'static;

    /// Registers the tools this source offers in its mode onto `tools`.
    fn tools(&self, tools: ToolManager<Self>) -> ToolManager<Self>;

    /// Server instructions for this source's mode, sent on `initialize`.
    fn instructions(&self) -> String;

    /// The mode this source's tools and instructions are built for.
    fn mode(&self) -> Mode;
}

/// Marker type for the `objects` MCP tool.
#[derive(Debug)]
pub struct ObjectsTool;
/// Marker type for the `read` MCP tool.
#[derive(Debug)]
pub struct ReadTool;
/// Marker type for the `write` MCP tool.
#[derive(Debug)]
pub struct WriteTool;
/// Marker type for the `explain` MCP tool.
#[derive(Debug)]
pub struct ExplainTool;

fn reading() -> ToolAnnotations {
    ToolAnnotations::new()
        .read_only(true)
        .destructive(false)
        .idempotent(true)
        .open_world(false)
}

fn writing() -> ToolAnnotations {
    ToolAnnotations::new()
        .read_only(false)
        .destructive(true)
        .idempotent(false)
        .open_world(false)
}

impl<S: Features + ToolDescription<Self>> ToolDefinition<S> for ObjectsTool {
    type Output = ListObjectsResponse;
    type Error = S::Error;

    fn name() -> &'static str {
        "objects"
    }

    fn title() -> &'static str {
        "Objects"
    }

    fn description(mode: Mode, prefix: &str) -> String {
        S::description(mode, prefix)
    }

    fn annotations() -> ToolAnnotations {
        reading()
    }
}

impl<S: Features + ToolDescription<Self>> ToolDefinition<S> for ReadTool {
    type Output = ReadResponse;
    type Error = S::Error;

    fn name() -> &'static str {
        "read"
    }

    fn title() -> &'static str {
        "Read"
    }

    fn description(mode: Mode, prefix: &str) -> String {
        S::description(mode, prefix)
    }

    fn annotations() -> ToolAnnotations {
        reading()
    }
}

impl<S: Features + ToolDescription<Self>> ToolDefinition<S> for WriteTool {
    type Output = WriteResponse;
    type Error = S::Error;

    fn name() -> &'static str {
        "write"
    }

    fn title() -> &'static str {
        "Write"
    }

    fn description(mode: Mode, prefix: &str) -> String {
        S::description(mode, prefix)
    }

    fn annotations() -> ToolAnnotations {
        writing()
    }
}

impl<S: Features + ToolDescription<Self>> ToolDefinition<S> for ExplainTool {
    type Output = ExplainResponse;
    type Error = S::Error;

    fn name() -> &'static str {
        "explain"
    }

    fn title() -> &'static str {
        "Explain"
    }

    fn description(mode: Mode, prefix: &str) -> String {
        S::description(mode, prefix)
    }

    fn annotations() -> ToolAnnotations {
        reading()
    }
}

/// Builds an internal error marked with a value-free `kind` and refusal `gate`.
///
/// The tool's runner reads the marker back for the call's observer. Without a
/// `kind` the error carries no `data`.
#[must_use]
pub fn marked_error(message: String, kind: Option<&str>, gate: Option<&str>) -> ErrorData {
    let data = kind.map(|kind| match gate {
        Some(gate) => serde_json::json!({ "kind": kind, "gate": gate }),
        None => serde_json::json!({ "kind": kind }),
    });
    ErrorData::internal_error(message, data)
}

fn outcome(error: &ErrorData) -> Outcome {
    if error.code == ErrorCode::INVALID_PARAMS {
        return Outcome::Invalid;
    }
    error
        .data
        .as_ref()
        .and_then(|data| data.get("kind")?.as_str())
        .and_then(Outcome::from_kind)
        .unwrap_or(Outcome::ToolError)
}

/// Returns the column-rule check marked on a refused `error`, if any.
fn gate(error: &ErrorData, outcome: Outcome) -> Option<&str> {
    if outcome != Outcome::Refused {
        return None;
    }
    error.data.as_ref()?.get("gate")?.as_str()
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::*;

    const ERROR: &str = "Duplicate entry 'jane@doe.com' for key 'email'";

    struct TestSource;

    impl Source for TestSource {
        async fn redact(&self, message: &str) -> String {
            message.to_owned()
        }

        async fn ping(&self) -> bool {
            true
        }

        async fn shutdown(&self) {}
    }

    #[derive(Deserialize, JsonSchema)]
    struct Request {
        #[expect(dead_code, reason = "only deserialized: a wrong type rejects the call")]
        marker: Option<String>,
    }

    #[derive(Serialize, JsonSchema)]
    struct Response {
        note: String,
    }

    #[derive(Deserialize, JsonSchema)]
    struct Scoped {
        database: Option<String>,
    }

    /// A mode with no rules, masking or `timeout`.
    const fn mode(readonly: bool, pinned: bool) -> Mode {
        Mode {
            readonly,
            pinned,
            rules: false,
            masking: false,
            timeout: None,
        }
    }

    /// An internal error marked with the value-free `kind`.
    fn kinded(message: &str, kind: &str) -> ErrorData {
        marked_error(message.to_owned(), Some(kind), None)
    }

    struct FailingTool;

    impl<S: Source> ToolDefinition<S> for FailingTool {
        type Output = Response;
        type Error = ErrorData;

        fn name() -> &'static str {
            "failing"
        }

        fn title() -> &'static str {
            "Failing"
        }

        fn description(_: Mode, _: &str) -> String {
            "Always fails.".into()
        }

        fn annotations() -> ToolAnnotations {
            ToolAnnotations::new().read_only(true)
        }
    }

    impl ToolExecution<TestSource, Request> for FailingTool {
        async fn invoke(_: &TestSource, _: Request) -> Result<Response, ErrorData> {
            Err(marked_error(ERROR.into(), Some("refused"), Some("wildcard")))
        }
    }

    /// Tool taking `database` only when unpinned.
    struct ScopedTool;

    impl<S: Source> ToolDefinition<S> for ScopedTool {
        type Output = Response;
        type Error = ErrorData;

        fn name() -> &'static str {
            "scoped"
        }

        fn title() -> &'static str {
            "Scoped"
        }

        fn description(_: Mode, _: &str) -> String {
            "Any database.".into()
        }

        fn annotations() -> ToolAnnotations {
            ToolAnnotations::new()
        }
    }

    impl ToolExecution<TestSource, Request> for ScopedTool {
        async fn invoke(_: &TestSource, _: Request) -> Result<Response, ErrorData> {
            Ok(Response { note: "pinned".into() })
        }
    }

    impl ToolExecution<TestSource, Scoped> for ScopedTool {
        async fn invoke(_: &TestSource, scoped: Scoped) -> Result<Response, ErrorData> {
            Ok(Response {
                note: format!("{:?}", scoped.database),
            })
        }
    }

    #[derive(JsonSchema)]
    struct Unserializable {}

    impl Serialize for Unserializable {
        fn serialize<S: serde::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
            Err(serde::ser::Error::custom(ERROR))
        }
    }

    struct UnserializableTool;

    impl<S: Source> ToolDefinition<S> for UnserializableTool {
        type Output = Unserializable;
        type Error = ErrorData;

        fn name() -> &'static str {
            "unserializable"
        }

        fn title() -> &'static str {
            "Unserializable"
        }

        fn description(_: Mode, _: &str) -> String {
            "Returns output that fails to serialize.".into()
        }

        fn annotations() -> ToolAnnotations {
            ToolAnnotations::new()
        }
    }

    impl ToolExecution<TestSource, Request> for UnserializableTool {
        async fn invoke(_: &TestSource, _: Request) -> Result<Unserializable, ErrorData> {
            Ok(Unserializable {})
        }
    }

    #[test]
    fn register_advertises_the_definition() {
        let tools = ToolManager::<TestSource>::new().register::<FailingTool, Request>(mode(false, true));
        let tool = tools.get("failing").expect("registered");

        assert_eq!(tool.title.as_deref(), Some("Failing"));
        assert_eq!(tool.description.as_deref(), Some("Always fails."));
        assert_eq!(tool.annotations, Some(ToolAnnotations::new().read_only(true)));
        assert_eq!(tool.input_schema, input_schema::<Request>());
        assert_eq!(tool.output_schema, Some(output_schema::<Response>()));
    }

    /// Tool whose description depends on the mode.
    struct ModalTool;

    impl<S: Source> ToolDefinition<S> for ModalTool {
        type Output = Response;
        type Error = ErrorData;

        fn name() -> &'static str {
            "modal"
        }

        fn title() -> &'static str {
            "Modal"
        }

        fn description(mode: Mode, _: &str) -> String {
            if mode.readonly { "Reads." } else { "Writes." }.into()
        }

        fn annotations() -> ToolAnnotations {
            ToolAnnotations::new()
        }
    }

    impl ToolExecution<TestSource, Request> for ModalTool {
        async fn invoke(_: &TestSource, _: Request) -> Result<Response, ErrorData> {
            Ok(Response { note: "modal".into() })
        }
    }

    #[test]
    fn register_describes_the_tool_for_its_mode() {
        let readonly = ToolManager::<TestSource>::new().register::<ModalTool, Request>(mode(true, true));
        let read_write = ToolManager::<TestSource>::new().register::<ModalTool, Request>(mode(false, true));

        let description = |tools: &ToolManager<TestSource>| tools.get("modal").expect("registered").description.clone();
        assert_eq!(description(&readonly).as_deref(), Some("Reads."));
        assert_eq!(description(&read_write).as_deref(), Some("Writes."));
    }

    #[test]
    fn each_mode_advertises_its_own_arguments() {
        let pinned = ToolManager::<TestSource>::new().register::<ScopedTool, Request>(mode(false, true));
        let unpinned = ToolManager::<TestSource>::new().register::<ScopedTool, Scoped>(mode(false, false));
        let pinned = pinned.get("scoped").expect("registered");
        let unpinned = unpinned.get("scoped").expect("registered");

        assert!(
            !pinned.input_schema["properties"]
                .as_object()
                .expect("properties")
                .contains_key("database")
        );
        assert!(
            unpinned.input_schema["properties"]
                .as_object()
                .expect("properties")
                .contains_key("database")
        );
    }

    #[test]
    fn a_named_manager_finds_each_tool_by_its_prefixed_name_only() {
        let tools = ToolManager::<TestSource>::named("crm", "Echo DB")
            .register::<ScopedTool, Request>(mode(false, true))
            .register::<FailingTool, Request>(mode(false, true));

        let names: Vec<String> = tools
            .list_all()
            .into_iter()
            .map(|tool| tool.name.into_owned())
            .collect();
        assert_eq!(names, ["crm_failing", "crm_scoped"]);
        assert_eq!(
            tools.offered().iter().map(|(name, _)| *name).collect::<Vec<_>>(),
            ["failing", "scoped"]
        );
        assert_eq!(
            tools
                .run(&TestSource, "crm_scoped", JsonObject::new())
                .map(|(name, _)| name),
            Some("scoped")
        );
        for name in ["scoped", "crm_", "crm_nope", "sales_scoped"] {
            assert!(tools.get(name).is_none(), "{name}");
            assert!(tools.run(&TestSource, name, JsonObject::new()).is_none(), "{name}");
        }
    }

    async fn ran(tools: &ToolManager<TestSource>, name: &str, arguments: serde_json::Value) -> Ran {
        let arguments = arguments.as_object().cloned().expect("object arguments");
        let (_, running) = tools.run(&TestSource, name, arguments).expect("registered");
        running.await
    }

    #[tokio::test]
    async fn pinned_tool_ignores_a_sent_database() {
        let tools = ToolManager::<TestSource>::new().register::<ScopedTool, Request>(mode(false, true));

        let ran = ran(&tools, "scoped", serde_json::json!({"database": "other"})).await;

        assert_eq!(ran, Ran::Output(serde_json::json!({"note": "pinned"})));
    }

    #[tokio::test]
    async fn unpinned_tool_receives_the_sent_database() {
        let tools = ToolManager::<TestSource>::new().register::<ScopedTool, Scoped>(mode(false, false));

        let ran = ran(&tools, "scoped", serde_json::json!({"database": "other"})).await;

        assert_eq!(ran, Ran::Output(serde_json::json!({"note": "Some(\"other\")"})));
    }

    #[tokio::test]
    async fn malformed_arguments_are_rejected_before_the_tool_runs() {
        let tools = ToolManager::<TestSource>::new().register::<FailingTool, Request>(mode(false, true));

        let ran = ran(&tools, "failing", serde_json::json!({"marker": 5})).await;

        let Ran::Rejected(message) = ran else {
            panic!("rejected: {ran:?}");
        };
        assert!(message.starts_with("failed to deserialize parameters:"), "{message}");
    }

    #[tokio::test]
    async fn a_failed_run_is_classified_by_its_marker() {
        let tools = ToolManager::<TestSource>::new()
            .register::<FailingTool, Request>(mode(false, true))
            .register::<UnserializableTool, Request>(mode(false, true));

        assert_eq!(
            ran(&tools, "failing", serde_json::json!({})).await,
            Ran::Failed {
                outcome: Outcome::Refused,
                gate: Some("wildcard".into()),
                message: ERROR.into(),
            }
        );
        assert_eq!(
            ran(&tools, "unserializable", serde_json::json!({})).await,
            Ran::Failed {
                outcome: Outcome::ToolError,
                gate: None,
                message: format!("Failed to serialize structured content: {ERROR}"),
            }
        );
    }

    #[test]
    fn errors_classify_by_code_then_kind() {
        let rows = [
            (
                ErrorData::invalid_params("bad", Some(serde_json::json!({ "kind": "refused" }))),
                Outcome::Invalid,
            ),
            (kinded("refused", "refused"), Outcome::Refused),
            (kinded("syntax", "db_error"), Outcome::DbError),
            (kinded("slow", "timeout"), Outcome::Timeout),
            (kinded("reset", "connection"), Outcome::Connection),
            (kinded("spoof", "spoof"), Outcome::ToolError),
            (ErrorData::internal_error("other", None), Outcome::ToolError),
        ];
        for (error, expected) in rows {
            assert_eq!(outcome(&error), expected, "{}", error.message);
        }
    }

    #[test]
    fn only_refusals_carry_their_gate() {
        let marked = |kind: &str, gate: serde_json::Value| {
            ErrorData::internal_error("denied", Some(serde_json::json!({ "kind": kind, "gate": gate })))
        };
        let rows = [
            (marked("refused", "wildcard".into()), Some("wildcard")),
            (kinded("denied", "refused"), None),
            (
                ErrorData::invalid_params(
                    "bad",
                    Some(serde_json::json!({ "kind": "refused", "gate": "wildcard" })),
                ),
                None,
            ),
            (marked("db_error", "wildcard".into()), None),
            (marked("refused", 1.into()), None),
        ];
        for (error, expected) in rows {
            assert_eq!(gate(&error, outcome(&error)), expected, "{:?}", error.data);
        }
    }

    #[test]
    fn marked_errors_carry_kind_and_gate() {
        let gated = marked_error("denied".into(), Some("refused"), Some("wildcard"));
        assert_eq!(gated.code, ErrorCode::INTERNAL_ERROR);
        assert_eq!(gated.message, "denied");
        assert_eq!(gate(&gated, outcome(&gated)), Some("wildcard"));

        let unmarked = marked_error("unexpected shape".into(), None, None);
        assert_eq!(unmarked.data, None);
    }
}
