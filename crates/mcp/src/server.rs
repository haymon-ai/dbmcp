//! [`Server`], the only [`ServerHandler`], and the [`Mount`]s it routes tool calls to.

use std::fmt;
use std::fmt::Write as _;
use std::pin::Pin;
use std::sync::Arc;

use dbmcp_source::Mode;
use rmcp::handler::server::tool::ToolCallContext;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, Implementation, ListToolsResult, PaginatedRequestParams,
    ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::{NotificationContext, RequestContext};
use rmcp::{ErrorData, RoleServer, ServerHandler};

use crate::observer::CallObserver;
use crate::tool::{ErrorContext, Features, Routed, ToolManager};

type Boxed<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Cloneable MCP server over its mounted sources.
///
/// Clones share each source's [`Arc`], and with it the connection pools.
#[derive(Clone)]
pub struct Server {
    info: Arc<Implementation>,
    instructions: Arc<str>,
    observer: Arc<dyn CallObserver>,
    mounts: Arc<[Route]>,
}

impl fmt::Debug for Server {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Server").finish_non_exhaustive()
    }
}

impl Server {
    /// Serves `mounts` with `info` as `serverInfo`; `observer` sees every routed call and handshake.
    ///
    /// One mount names its tools bare; two or more name each `{id}_{name}`.
    ///
    /// # Panics
    ///
    /// Panics when `mounts` is empty, or when two or more mounts share an id
    /// or one has an id outside `[A-Za-z0-9-]{1,32}`.
    pub fn new(info: Implementation, observer: impl CallObserver, mounts: Vec<Mount>) -> Self {
        assert!(!mounts.is_empty(), "a server fronts at least one source");
        let prefixed = mounts.len() > 1;
        if prefixed {
            let mut seen = std::collections::HashSet::new();
            for mount in &mounts {
                assert!(
                    valid_id(&mount.id),
                    "mount id {:?} is not [A-Za-z0-9-]{{1,32}}",
                    mount.id
                );
                assert!(seen.insert(&*mount.id), "mount id {:?} is used twice", mount.id);
            }
        }
        let mounts: Arc<[Route]> = mounts
            .into_iter()
            .map(|mount| Route {
                source: (mount.build)(prefixed.then_some(&*mount.id)),
                id: mount.id,
                error_context: mount.error_context,
            })
            .collect();
        Self {
            info: Arc::new(info),
            instructions: instructions(&mounts).into(),
            observer: Arc::new(observer),
            mounts,
        }
    }

    /// Returns `true` when every mounted source's default database answers a trivial query.
    ///
    /// The sources are pinged concurrently.
    pub async fn ping(&self) -> bool {
        let answers = join_all(self.mounts.iter().map(|route| route.source.ping()).collect()).await;
        answers.into_iter().all(|answered| answered)
    }

    /// Closes every mounted source's pools concurrently. Idempotent.
    pub async fn shutdown(&self) {
        join_all(self.mounts.iter().map(|route| route.source.shutdown()).collect()).await;
    }

    /// The mount offering tool `name`, and the tool.
    ///
    /// That is the only mount, else the one whose id precedes the name's first `_`.
    fn route(&self, name: &str) -> Option<(&Route, &Tool)> {
        let route = match &*self.mounts {
            [only] => only,
            mounts => {
                let (id, _) = name.split_once('_')?;
                mounts.iter().find(|route| &*route.id == id)?
            }
        };
        Some((route, route.source.get(name)?))
    }
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        let capabilities = ServerCapabilities::builder().enable_tools().build();
        ServerConfig::new(capabilities)
            .with_server_info(Implementation::clone(&self.info))
            .with_instructions(&*self.instructions)
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        mut context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let Some((route, _)) = self.route(&request.name) else {
            return Err(ErrorData::invalid_params("tool not found", None));
        };
        if let Some(error_context) = &route.error_context {
            context.extensions.insert(error_context.clone());
        }
        context.extensions.insert(Routed {
            observer: Arc::clone(&self.observer),
            source: Arc::clone(&route.id),
        });
        route.source.call(request, context).await
    }

    /// Lists every mounted source's tools without cache hints.
    ///
    /// The tool list depends on server config, so no hint is set: rmcp
    /// fills the conservative `ttlMs: 0` / `cacheScope: private`.
    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let tools = self.mounts.iter().flat_map(|route| route.source.list()).collect();
        Ok(ListToolsResult::with_all_items(tools))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.route(name).map(|(_, tool)| tool.clone())
    }

    /// Logs the handshake, as rmcp's default does, and tells the observer.
    async fn on_initialized(&self, _context: NotificationContext<RoleServer>) {
        tracing::info!("client initialized");
        self.observer.on_initialized();
    }
}

/// Whether `id` may prefix tool names: 1 to 32 ASCII letters, digits or `-`.
///
/// No `_`, so [`Server::route`] splits a name at its first `_`; the cap keeps
/// `{id}_{name}` within client limits on tool names (64 characters at most).
fn valid_id(id: &str) -> bool {
    (1..=32).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

/// Server instructions: the only mount's own, else shared rules and one line per mount.
///
/// A rule about a mode is left out when no mount has that mode.
fn instructions(mounts: &[Route]) -> String {
    if let [only] = mounts {
        return only.source.instructions();
    }
    let id = &mounts[0].id;
    let any = |has: fn(Mode) -> bool| mounts.iter().any(|route| has(route.source.mode()));
    let mut text = format!(
        "SQL databases, one set of tools per source. Each tool name starts with its source id: `{id}_read` runs \
         `read` on `{id}`. Pick the source the question is about; dialect and mode differ per source.\n\n\
         - Call the source's `objects` tool (`{id}_objects`) before you write SQL. Do not guess table or column \
         names.\n"
    );
    if any(|mode| mode.readonly) {
        text.push_str(
            "- A read-only source refuses every data or schema change. Tell the user; do not look for a way \
             around it.\n",
        );
    }
    if any(|mode| !mode.pinned) {
        text.push_str("- On a server source, tools use the active database. Pass `database` to target another.\n");
    }
    if any(|mode| mode.masking) {
        text.push_str(
            "- Some values come back masked. A masked value is final. Do not try to recover it with another \
             query.\n",
        );
    }
    text.push_str("\nSources:");
    for route in mounts {
        let mode = route.source.mode();
        let scope = if mode.pinned { "database" } else { "server" };
        let readonly = if mode.readonly { ", read-only" } else { "" };
        let masked = if mode.masking { ", values masked" } else { "" };
        let (id, backend) = (&route.id, route.source.backend());
        write!(text, "\n- `{id}`: {backend} {scope}{readonly}{masked}.").expect("a String takes any text");
    }
    text
}

/// Builds a [`Mount`]'s source: named for the given id, or bare given `None`.
type Build = dyn FnOnce(Option<&str>) -> Arc<dyn Mounted> + Send;

/// One source to be served by a [`Server`], under its id.
pub struct Mount {
    id: Arc<str>,
    build: Box<Build>,
    error_context: Option<ErrorContext>,
}

impl fmt::Debug for Mount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Mount").field("id", &self.id).finish_non_exhaustive()
    }
}

impl Mount {
    /// Mounts `source` under `id`; [`Server::new`] builds its tools.
    pub fn new<S: Features>(id: &str, source: S) -> Self {
        Self {
            id: id.into(),
            build: Box::new(|id| {
                let tools = match id {
                    None => ToolManager::new(),
                    Some(id) => ToolManager::named(id, S::BACKEND),
                };
                Arc::new(Erased {
                    tools: source.tools(tools),
                    source,
                })
            }),
            error_context: None,
        }
    }

    /// Appends `context` to tool error messages it selects, before redaction.
    #[must_use]
    pub fn with_error_context(mut self, context: ErrorContext) -> Self {
        self.error_context = Some(context);
        self
    }
}

/// A built [`Mount`], as the [`Server`] routes to it.
struct Route {
    id: Arc<str>,
    source: Arc<dyn Mounted>,
    error_context: Option<ErrorContext>,
}

/// Runs `futures` concurrently on this task; returns their outputs in order.
async fn join_all<T>(futures: Vec<Boxed<'_, T>>) -> Vec<T> {
    let mut pending: Vec<Option<Boxed<'_, T>>> = futures.into_iter().map(Some).collect();
    let mut outputs: Vec<Option<T>> = pending.iter().map(|_| None).collect();
    std::future::poll_fn(|cx| {
        for (future, output) in pending.iter_mut().zip(&mut outputs) {
            if let Some(running) = future
                && let std::task::Poll::Ready(value) = running.as_mut().poll(cx)
            {
                *output = Some(value);
                *future = None;
            }
        }
        if pending.iter().all(Option::is_none) {
            std::task::Poll::Ready(())
        } else {
            std::task::Poll::Pending
        }
    })
    .await;
    outputs.into_iter().flatten().collect()
}

/// A source with its tools, its type erased.
trait Mounted: Send + Sync + 'static {
    fn backend(&self) -> &'static str;
    fn mode(&self) -> Mode;
    fn instructions(&self) -> String;
    fn list(&self) -> Vec<Tool>;
    fn get(&self, name: &str) -> Option<&Tool>;
    fn call(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Boxed<'_, Result<CallToolResponse, ErrorData>>;
    fn ping(&self) -> Boxed<'_, bool>;
    fn shutdown(&self) -> Boxed<'_, ()>;
}

/// [`Mounted`] over source `S`.
struct Erased<S> {
    source: S,
    tools: ToolManager<S>,
}

impl<S: Features> Mounted for Erased<S> {
    fn backend(&self) -> &'static str {
        S::BACKEND
    }

    fn mode(&self) -> Mode {
        self.source.mode()
    }

    fn instructions(&self) -> String {
        self.source.instructions()
    }

    fn list(&self) -> Vec<Tool> {
        self.tools.list_all()
    }

    fn get(&self, name: &str) -> Option<&Tool> {
        self.tools.get(name)
    }

    fn call(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Boxed<'_, Result<CallToolResponse, ErrorData>> {
        Box::pin(
            self.tools
                .router
                .call(ToolCallContext::new(&self.source, request, context)),
        )
    }

    fn ping(&self) -> Boxed<'_, bool> {
        Box::pin(self.source.ping())
    }

    fn shutdown(&self) -> Boxed<'_, ()> {
        Box::pin(self.source.shutdown())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use dbmcp_source::Source;
    use rmcp::model::{ContentBlock, NumberOrString, ToolAnnotations};
    use rmcp::service::{RunningService, serve_directly};
    use schemars::JsonSchema;
    use serde::{Deserialize, Serialize};
    use tokio::io::AsyncWriteExt as _;

    use super::*;
    use crate::tool::{ToolDefinition, ToolExecution};

    const INSTRUCTIONS: &str = "Call `echo` first.";

    /// Source offering one tool in a chosen mode, with fixed instructions.
    struct Fixture {
        mode: Mode,
        down: bool,
        closed: Arc<AtomicBool>,
        /// Held by `ping` and `shutdown` until every mount sharing it arrives.
        meet: Option<Arc<tokio::sync::Barrier>>,
    }

    impl Default for Fixture {
        fn default() -> Self {
            Self::new(true, true, false)
        }
    }

    impl Fixture {
        fn new(readonly: bool, pinned: bool, masking: bool) -> Self {
            Self {
                mode: Mode {
                    readonly,
                    pinned,
                    rules: false,
                    masking,
                    timeout: None,
                },
                down: false,
                closed: Arc::default(),
                meet: None,
            }
        }
    }

    impl Source for Fixture {
        async fn redact(&self, message: &str) -> String {
            message.to_owned()
        }

        async fn ping(&self) -> bool {
            if let Some(meet) = &self.meet {
                meet.wait().await;
            }
            !self.down
        }

        async fn shutdown(&self) {
            if let Some(meet) = &self.meet {
                meet.wait().await;
            }
            self.closed.store(true, Ordering::SeqCst);
        }
    }

    impl Features for Fixture {
        const BACKEND: &'static str = "Echo DB";

        fn tools(&self, tools: ToolManager<Self>) -> ToolManager<Self> {
            tools.register::<Echo, Request>(self.mode)
        }

        fn mode(&self) -> Mode {
            self.mode
        }

        fn instructions(&self) -> String {
            INSTRUCTIONS.into()
        }
    }

    #[derive(Deserialize, JsonSchema)]
    struct Request {
        text: String,
    }

    #[derive(Serialize, JsonSchema)]
    struct Response {
        echoed: String,
    }

    /// Returns its argument.
    struct Echo;

    impl ToolDefinition for Echo {
        type Output = Response;
        type Error = ErrorData;

        fn name() -> &'static str {
            "echo"
        }

        fn title() -> &'static str {
            "Echo"
        }

        fn description(_: Mode, prefix: &str) -> String {
            format!("Returns its text; call `{prefix}echo` again for more.")
        }

        fn annotations() -> ToolAnnotations {
            ToolAnnotations::new().read_only(true)
        }
    }

    impl ToolExecution<Fixture, Request> for Echo {
        async fn invoke(_: &Fixture, request: Request) -> Result<Response, ErrorData> {
            Ok(Response { echoed: request.text })
        }
    }

    /// Server with rmcp's default handlers, to own a test peer.
    struct Bare;

    impl ServerHandler for Bare {}

    /// A request context on a live peer; keep the service while it is used.
    fn request() -> (RequestContext<RoleServer>, RunningService<RoleServer, Bare>) {
        let (io, _client) = tokio::io::duplex(64);
        let running = serve_directly::<RoleServer, _, _, _, _>(Bare, io, None);
        let context = RequestContext::new(NumberOrString::Number(1), running.peer().clone());
        (context, running)
    }

    fn echo(text: &str) -> CallToolRequestParams {
        let arguments = serde_json::json!({ "text": text });
        CallToolRequestParams::new("echo").with_arguments(arguments.as_object().expect("object").clone())
    }

    /// Observer keeping each call's source and tool, and counting handshakes.
    #[derive(Clone, Default)]
    struct Recorder {
        calls: Arc<Mutex<Vec<(String, &'static str)>>>,
        handshakes: Arc<AtomicUsize>,
    }

    impl CallObserver for Recorder {
        fn on_call(&self, record: &crate::CallRecord<'_>) {
            let mut calls = self.calls.lock().expect("recorder lock");
            calls.push((record.source.to_owned(), record.tool));
        }

        fn on_initialized(&self) {
            self.handshakes.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn info() -> Implementation {
        Implementation::new("dbmcp", "1.2.3").with_description("SQL databases")
    }

    #[test]
    fn one_mount_advertises_its_instructions_and_the_server_info() {
        let server = Server::new(info(), (), vec![Mount::new("default", Fixture::default())]);

        let config = server.get_info();

        assert_eq!(config.instructions.as_deref(), Some(INSTRUCTIONS));
        assert_eq!(config.server_info, info());
        assert!(config.capabilities.tools.is_some(), "tools capability");
    }

    #[test]
    fn two_mounts_merge_their_instructions_with_one_line_per_source() {
        let server = Server::new(
            info(),
            (),
            vec![
                Mount::new("sales", Fixture::new(true, true, true)),
                Mount::new("crm", Fixture::new(false, false, false)),
                Mount::new("ops", Fixture::new(false, true, false)),
            ],
        );

        let config = server.get_info();

        assert_eq!(
            config.instructions.as_deref(),
            Some(
                "SQL databases, one set of tools per source. Each tool name starts with its source id: \
                 `sales_read` runs `read` on `sales`. Pick the source the question is about; dialect and mode \
                 differ per source.\n\n\
                 - Call the source's `objects` tool (`sales_objects`) before you write SQL. Do not guess table \
                 or column names.\n\
                 - A read-only source refuses every data or schema change. Tell the user; do not look for a way \
                 around it.\n\
                 - On a server source, tools use the active database. Pass `database` to target another.\n\
                 - Some values come back masked. A masked value is final. Do not try to recover it with another \
                 query.\n\n\
                 Sources:\n\
                 - `sales`: Echo DB database, read-only, values masked.\n\
                 - `crm`: Echo DB server.\n\
                 - `ops`: Echo DB database."
            )
        );
    }

    #[test]
    fn merged_instructions_leave_out_modes_no_source_has() {
        let server = Server::new(
            info(),
            (),
            vec![
                Mount::new("app", Fixture::new(false, true, false)),
                Mount::new("reports", Fixture::new(false, true, false)),
            ],
        );

        let config = server.get_info();

        assert_eq!(
            config.instructions.as_deref(),
            Some(
                "SQL databases, one set of tools per source. Each tool name starts with its source id: \
                 `app_read` runs `read` on `app`. Pick the source the question is about; dialect and mode \
                 differ per source.\n\n\
                 - Call the source's `objects` tool (`app_objects`) before you write SQL. Do not guess table \
                 or column names.\n\n\
                 Sources:\n\
                 - `app`: Echo DB database.\n\
                 - `reports`: Echo DB database."
            )
        );
    }

    #[tokio::test]
    async fn one_mount_lists_and_routes_its_tools_under_bare_names() {
        let server = Server::new(info(), (), vec![Mount::new("default", Fixture::default())]);
        let (context, _running) = request();

        let listed = server.list_tools(None, context.clone()).await.expect("lists");
        let called = server.call_tool(echo("hi"), context).await.expect("routes");

        let names: Vec<&str> = listed.tools.iter().map(|tool| &*tool.name).collect();
        assert_eq!(names, ["echo"]);
        assert_eq!(
            server.get_tool("echo").map(|tool| tool.title),
            Some(Some("Echo".into()))
        );
        let CallToolResponse::Complete(result) = called else {
            panic!("a completed call");
        };
        assert_eq!(result.structured_content, Some(serde_json::json!({ "echoed": "hi" })));
        let Some(ContentBlock::Text(text)) = result.content.first() else {
            panic!("a text block");
        };
        assert!(text.text.contains("<untrusted-data-"), "{}", text.text);
    }

    #[tokio::test]
    async fn an_unknown_tool_is_not_found() {
        let server = Server::new(info(), (), vec![Mount::new("default", Fixture::default())]);
        let (context, _running) = request();

        let mut params = echo("hi");
        params.name = "default_echo".into();
        let error = server.call_tool(params, context).await.expect_err("not routed");

        assert_eq!(error, ErrorData::invalid_params("tool not found", None));
        assert!(server.get_tool("default_echo").is_none());
    }

    #[tokio::test]
    async fn two_mounts_name_title_and_describe_each_tool_by_its_source() {
        let server = Server::new(
            info(),
            (),
            vec![
                Mount::new("sales", Fixture::default()),
                Mount::new("crm", Fixture::default()),
            ],
        );
        let (context, _running) = request();

        let listed = server.list_tools(None, context).await.expect("lists");

        let names: Vec<&str> = listed.tools.iter().map(|tool| &*tool.name).collect();
        assert_eq!(names, ["sales_echo", "crm_echo"]);
        let crm = server.get_tool("crm_echo").expect("prefixed tool");
        assert_eq!(crm.title.as_deref(), Some("Echo (crm)"));
        assert_eq!(
            crm.description.as_deref(),
            Some("Source `crm` (Echo DB).\n\nReturns its text; call `crm_echo` again for more.")
        );
    }

    #[tokio::test]
    async fn two_mounts_route_each_prefixed_name_to_its_source_only() {
        let recorder = Recorder::default();
        let server = Server::new(
            info(),
            recorder.clone(),
            vec![
                Mount::new("sales", Fixture::default()),
                Mount::new("crm", Fixture::default()),
            ],
        );
        let (context, _running) = request();
        let named = |name: &str| {
            let mut params = echo("hi");
            params.name = name.to_owned().into();
            params
        };

        let called = server
            .call_tool(named("crm_echo"), context.clone())
            .await
            .expect("routes");
        for name in ["echo", "nope_echo", "crm_nope", "crm"] {
            let error = server.call_tool(named(name), context.clone()).await.expect_err(name);
            assert_eq!(error, ErrorData::invalid_params("tool not found", None), "{name}");
            assert!(server.get_tool(name).is_none(), "{name}");
        }

        let CallToolResponse::Complete(result) = called else {
            panic!("a completed call");
        };
        let Some(ContentBlock::Text(text)) = result.content.first() else {
            panic!("a text block");
        };
        assert!(text.text.contains("<untrusted-data-"), "{}", text.text);
        assert_eq!(
            *recorder.calls.lock().expect("recorder lock"),
            [("crm".to_owned(), "echo")]
        );
    }

    #[test]
    #[should_panic(expected = "mount id \"sales\" is used twice")]
    fn new_refuses_two_mounts_under_one_id() {
        let mounts = vec![
            Mount::new("sales", Fixture::default()),
            Mount::new("sales", Fixture::default()),
        ];
        let _ = Server::new(info(), (), mounts);
    }

    #[test]
    #[should_panic(expected = "mount id \"my_db\" is not [A-Za-z0-9-]{1,32}")]
    fn new_refuses_an_id_that_cannot_prefix_tool_names() {
        let mounts = vec![
            Mount::new("my_db", Fixture::default()),
            Mount::new("crm", Fixture::default()),
        ];
        let _ = Server::new(info(), (), mounts);
    }

    #[test]
    #[should_panic(expected = "a server fronts at least one source")]
    fn new_refuses_no_mounts() {
        let _ = Server::new(info(), (), Vec::new());
    }

    #[test]
    fn valid_id_takes_letters_digits_and_dashes_up_to_32() {
        for id in ["sales", "crm-2", "A1", &"a".repeat(32)] {
            assert!(valid_id(id), "{id}");
        }
        for id in ["", "my_db", "sales db", "säles", "a.b", &"a".repeat(33)] {
            assert!(!valid_id(id), "{id}");
        }
    }

    #[tokio::test]
    async fn ping_and_shutdown_reach_the_mounted_source() {
        let closed = Arc::new(AtomicBool::new(false));
        let up = Server::new(info(), (), vec![Mount::new("default", Fixture::default())]);
        let down = Fixture {
            down: true,
            closed: Arc::clone(&closed),
            ..Fixture::default()
        };
        let down = Server::new(info(), (), vec![Mount::new("default", down)]);

        assert!(up.ping().await, "an answering source");
        assert!(!down.ping().await, "a source that does not answer");
        down.shutdown().await;
        assert!(closed.load(Ordering::SeqCst), "pools closed");
    }

    #[tokio::test]
    async fn ping_and_shutdown_reach_every_mount_at_once() {
        let meet = Arc::new(tokio::sync::Barrier::new(2));
        let closed = Arc::new(AtomicBool::new(false));
        let waiting = |down, closed| Fixture {
            down,
            closed,
            meet: Some(Arc::clone(&meet)),
            ..Fixture::default()
        };
        let server = Server::new(
            info(),
            (),
            vec![
                Mount::new("sales", waiting(false, Arc::default())),
                Mount::new("crm", waiting(true, Arc::clone(&closed))),
            ],
        );
        let at_once = std::time::Duration::from_secs(5);

        let answered = tokio::time::timeout(at_once, server.ping()).await;
        assert_eq!(answered, Ok(false), "one source down: not every source answers");
        tokio::time::timeout(at_once, server.shutdown())
            .await
            .expect("pools close at once");
        assert!(closed.load(Ordering::SeqCst), "every mount closed");
    }

    #[tokio::test]
    async fn the_observer_sees_each_call_with_its_source_and_each_handshake() {
        let recorder = Recorder::default();
        let server = Server::new(
            info(),
            recorder.clone(),
            vec![Mount::new("default", Fixture::default())],
        );
        let (context, _running) = request();

        let _ = server.call_tool(echo("hi"), context).await.expect("routes");
        let (io, mut client) = tokio::io::duplex(256);
        let running = serve_directly::<RoleServer, _, _, _, _>(server, io, None);
        client
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
            .await
            .expect("notification sent");
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while recorder.handshakes.load(Ordering::SeqCst) == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("handshake observed");
        running.cancel().await.expect("server stops");

        assert_eq!(
            *recorder.calls.lock().expect("recorder lock"),
            [("default".to_owned(), "echo")]
        );
        assert_eq!(recorder.handshakes.load(Ordering::SeqCst), 1);
    }
}
