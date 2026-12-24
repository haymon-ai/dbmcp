//! [`Server`], the only [`ServerHandler`], and the [`Mount`]s it routes tool calls to.

use std::fmt;
use std::pin::Pin;
use std::sync::{Arc, PoisonError, RwLock};

use dbmcp_source::Mode;
use rmcp::handler::server::tool::ToolCallContext;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, Implementation, ListToolsResult, PaginatedRequestParams,
    ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::{NotificationContext, RequestContext};
use rmcp::{ErrorData, RoleServer, ServerHandler};
use sailfish::TemplateSimple;
use tokio::sync::watch;
use tokio::task::JoinSet;

use crate::observer::CallObserver;
use crate::tool::{ErrorContext, Features, Routed, ToolManager};

type Boxed<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Cloneable MCP server over its mounted sources.
///
/// Clones share the snapshot, and see every swap [`Server::remount`] makes.
#[derive(Clone)]
pub struct Server {
    info: Arc<Implementation>,
    observer: Arc<dyn CallObserver>,
    /// Swapped whole by [`Server::remount`], so a poisoned lock is safe to recover.
    snapshot: Arc<RwLock<Arc<Snapshot>>>,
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
        let slots: Vec<Slot> = mounts.into_iter().map(Slot::Mount).collect();
        check(&slots, &[]).unwrap_or_else(|error| panic!("{error}"));
        let (snapshot, _) = Snapshot::build(slots, &[]);
        Self {
            info: Arc::new(info),
            observer: Arc::new(observer),
            snapshot: Arc::new(RwLock::new(Arc::new(snapshot))),
        }
    }

    /// Serves `slots` in place of the running sources, in slot order.
    ///
    /// Tools are named as by [`Server::new`]. A [`Slot::Keep`] reuses the
    /// running source and its pools. Swaps are serialized; only sessions
    /// initialized afterwards see the new instructions.
    ///
    /// Returns the removed sources, to [close](Removed::close).
    ///
    /// # Errors
    ///
    /// [`RemountError`] when the slots would not make a valid server; nothing changes.
    pub fn remount(&self, slots: Vec<Slot>) -> Result<Removed, RemountError> {
        let mut current = self.snapshot.write().unwrap_or_else(PoisonError::into_inner);
        // On refusal the guard, a local, drops before `slots`, a parameter.
        check(&slots, &current.routes)?;
        let (next, removed) = Snapshot::build(slots, &current.routes);
        let old = std::mem::replace(&mut *current, Arc::new(next));
        // Unlock before the old snapshot, and maybe a last source, drops.
        drop(current);
        drop(old);
        Ok(Removed { routes: removed })
    }

    /// Returns `true` when every mounted source's default database answers a trivial query; pinged concurrently.
    pub async fn ping(&self) -> bool {
        let snapshot = self.current();
        let mut pings = JoinSet::new();
        for route in &snapshot.routes {
            let source = Arc::clone(&route.source);
            pings.spawn(async move { source.ping().await });
        }
        pings.join_all().await.into_iter().all(|answered| answered)
    }

    /// Closes every mounted source's pools concurrently. Idempotent.
    pub async fn shutdown(&self) {
        let snapshot = self.current();
        let mut closes = JoinSet::new();
        for route in &snapshot.routes {
            let source = Arc::clone(&route.source);
            closes.spawn(async move { source.shutdown().await });
        }
        closes.join_all().await;
    }

    fn current(&self) -> Arc<Snapshot> {
        let snapshot = self.snapshot.read().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(&snapshot)
    }
}

/// What [`Server::remount`] makes of one source, in route order.
#[derive(Debug)]
pub enum Slot {
    /// Keeps the running source with this id, and its pools.
    Keep(String),
    /// Mounts a new source; one under a running id replaces it.
    Mount(Mount),
}

impl Slot {
    fn id(&self) -> &str {
        match self {
            Self::Keep(id) => id,
            Self::Mount(mount) => &mount.id,
        }
    }
}

/// Why [`Server::remount`] refused a swap.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RemountError {
    #[error("a server fronts at least one source")]
    Empty,
    #[error("mount id {0:?} is not [A-Za-z0-9-]{{1,32}}")]
    InvalidId(Arc<str>),
    #[error("mount id {0:?} is used twice")]
    DuplicateId(Arc<str>),
    #[error("no mounted source has id {0:?}")]
    NotMounted(Arc<str>),
}

/// The sources a [`Server::remount`] removed, still open; dropping it without
/// [`close`](Removed::close) closes them ungracefully.
#[must_use = "close the removed sources"]
pub struct Removed {
    routes: Vec<Route>,
}

impl fmt::Debug for Removed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Removed").finish_non_exhaustive()
    }
}

impl Removed {
    /// Waits for calls still running on the removed sources, then shuts them down.
    ///
    /// Unbounded: the caller times it out. Work a call spawns onto another task is not awaited.
    pub async fn close(self) {
        let mut closes = JoinSet::new();
        for route in self.routes {
            closes.spawn(async move {
                route.in_flight.closed().await;
                route.source.shutdown().await;
            });
        }
        closes.join_all().await;
    }
}

/// The routes a [`Server`] serves, and their merged instructions.
struct Snapshot {
    routes: Box<[Route]>,
    instructions: Arc<str>,
}

impl Snapshot {
    /// The snapshot `slots` make of the `running` routes, and the running routes it leaves out.
    ///
    /// One slot names its tools bare; two or more name each `{id}_{name}`.
    /// `slots` must have passed [`check`] against `running`.
    fn build(slots: Vec<Slot>, running: &[Route]) -> (Self, Vec<Route>) {
        let removed = running
            .iter()
            .filter(|route| {
                !slots
                    .iter()
                    .any(|slot| matches!(slot, Slot::Keep(id) if *id == *route.id))
            })
            .cloned()
            .collect();
        let prefixed = slots.len() > 1;
        let routes: Box<[Route]> = slots
            .into_iter()
            .map(|slot| {
                let route = match slot {
                    Slot::Keep(id) => running
                        .iter()
                        .find(|route| *route.id == *id)
                        .expect("check found every kept id")
                        .clone(),
                    Slot::Mount(mount) => mount.route(),
                };
                route.named(prefixed)
            })
            .collect();
        let snapshot = Self {
            instructions: instructions(&routes).into(),
            routes,
        };
        (snapshot, removed)
    }

    /// The route offering tool `name`, and the tool.
    ///
    /// That is the only route, else the one whose id precedes the name's first `_`.
    fn route(&self, name: &str) -> Option<(&Route, &Tool)> {
        let route = match &*self.routes {
            [only] => only,
            routes => {
                let (id, _) = name.split_once('_')?;
                routes.iter().find(|route| &*route.id == id)?
            }
        };
        Some((route, route.source.get(name)?))
    }
}

/// Whether `slots` make a server over the `running` routes: one slot at least;
/// with two or more, ids [valid](valid_id) and distinct; every kept id running.
fn check(slots: &[Slot], running: &[Route]) -> Result<(), RemountError> {
    if slots.is_empty() {
        return Err(RemountError::Empty);
    }
    if slots.len() > 1 {
        let mut seen = std::collections::HashSet::new();
        for id in slots.iter().map(Slot::id) {
            if !valid_id(id) {
                return Err(RemountError::InvalidId(id.into()));
            }
            if !seen.insert(id) {
                return Err(RemountError::DuplicateId(id.into()));
            }
        }
    }
    for slot in slots {
        if let Slot::Keep(id) = slot
            && !running.iter().any(|route| *route.id == **id)
        {
            return Err(RemountError::NotMounted(id.as_str().into()));
        }
    }
    Ok(())
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        let snapshot = self.current();
        let capabilities = ServerCapabilities::builder().enable_tools().build();
        ServerConfig::new(capabilities)
            .with_server_info(Implementation::clone(&self.info))
            .with_instructions(&*snapshot.instructions)
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        mut context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        // Subscribed under the read lock, so no call joins a route after a swap removed it.
        let (route, _in_flight) = {
            let snapshot = self.snapshot.read().unwrap_or_else(PoisonError::into_inner);
            let Some((route, _)) = snapshot.route(&request.name) else {
                return Err(ErrorData::invalid_params("tool not found", None));
            };
            (route.clone(), route.in_flight.subscribe())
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
        let snapshot = self.current();
        let tools = snapshot.routes.iter().flat_map(|route| route.source.list()).collect();
        Ok(ListToolsResult::with_all_items(tools))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.current().route(name).map(|(_, tool)| tool.clone())
    }

    /// Logs the handshake, as rmcp's default does, and tells the observer.
    async fn on_initialized(&self, _context: NotificationContext<RoleServer>) {
        tracing::info!("client initialized");
        self.observer.on_initialized();
    }
}

/// Whether `id` may prefix tool names: 1 to 32 ASCII letters, digits or `-`.
///
/// No `_`, so [`Snapshot::route`] splits a name at its first `_`; the cap keeps
/// `{id}_{name}` within client limits on tool names (64 characters at most).
fn valid_id(id: &str) -> bool {
    (1..=32).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

/// Server instructions: the only mount's own, else shared rules and one line per mount.
fn instructions(mounts: &[Route]) -> String {
    if let [only] = mounts {
        return only.source.instructions();
    }
    Instructions { mounts }
        .render_once()
        .expect("instructions template renders")
}

#[derive(TemplateSimple)]
#[template(path = "server/instructions.md")]
struct Instructions<'a> {
    mounts: &'a [Route],
}

/// One source to be served by a [`Server`], under its id.
pub struct Mount {
    id: Arc<str>,
    /// Its tools named bare.
    source: Arc<dyn Mounted>,
    error_context: Option<ErrorContext>,
}

impl fmt::Debug for Mount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Mount").field("id", &self.id).finish_non_exhaustive()
    }
}

impl Mount {
    /// Mounts `source` under `id`.
    pub fn new<S: Features>(id: &str, source: S) -> Self {
        Self {
            id: id.into(),
            source: Erased::build(Arc::new(source), None),
            error_context: None,
        }
    }

    fn route(self) -> Route {
        Route {
            id: self.id,
            source: self.source,
            prefixed: false,
            error_context: self.error_context,
            in_flight: watch::Sender::new(()),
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
#[derive(Clone)]
struct Route {
    id: Arc<str>,
    source: Arc<dyn Mounted>,
    /// Whether `source` names its tools `{id}_{name}`.
    prefixed: bool,
    error_context: Option<ErrorContext>,
    /// Closed once no running call holds a receiver.
    in_flight: watch::Sender<()>,
}

impl Route {
    /// This route with its tools named `{id}_{name}` when `prefixed`, else bare.
    ///
    /// A rename keeps the source, its pools and its calls in flight.
    fn named(mut self, prefixed: bool) -> Self {
        if self.prefixed != prefixed {
            self.source = self.source.rename(prefixed.then_some(&*self.id));
            self.prefixed = prefixed;
        }
        self
    }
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
    /// The same source with its tools named for the given id, or bare given `None`.
    fn rename(&self, id: Option<&str>) -> Arc<dyn Mounted>;
}

/// [`Mounted`] over source `S`.
struct Erased<S> {
    source: Arc<S>,
    tools: ToolManager<S>,
}

impl<S: Features> Erased<S> {
    fn build(source: Arc<S>, id: Option<&str>) -> Arc<dyn Mounted> {
        let tools = match id {
            None => ToolManager::new(),
            Some(id) => ToolManager::named(id, S::BACKEND),
        };
        Arc::new(Self {
            tools: source.tools(tools),
            source,
        })
    }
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
                .call(ToolCallContext::new(&*self.source, request, context)),
        )
    }

    fn ping(&self) -> Boxed<'_, bool> {
        Box::pin(self.source.ping())
    }

    fn shutdown(&self) -> Boxed<'_, ()> {
        Box::pin(self.source.shutdown())
    }

    fn rename(&self, id: Option<&str>) -> Arc<dyn Mounted> {
        Self::build(Arc::clone(&self.source), id)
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
        /// Barrier `ping` and `shutdown` wait on.
        meet: Option<Arc<tokio::sync::Barrier>>,
        /// Signal `echo` waits on before it returns.
        gate: Option<Arc<tokio::sync::Notify>>,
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
                gate: None,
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
        async fn invoke(fixture: &Fixture, request: Request) -> Result<Response, ErrorData> {
            if let Some(gate) = &fixture.gate {
                gate.notified().await;
            }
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

    fn watched(closed: &Arc<AtomicBool>) -> Fixture {
        Fixture {
            closed: Arc::clone(closed),
            ..Fixture::default()
        }
    }

    async fn names(server: &Server) -> Vec<String> {
        let (context, _running) = request();
        let listed = server.list_tools(None, context).await.expect("lists");
        listed.tools.iter().map(|tool| tool.name.to_string()).collect()
    }

    #[tokio::test]
    async fn remount_keeps_drops_and_adds_in_slot_order() {
        let (sales, crm) = (Arc::default(), Arc::default());
        let server = Server::new(
            info(),
            (),
            vec![Mount::new("sales", watched(&sales)), Mount::new("crm", watched(&crm))],
        );

        let removed = server
            .remount(vec![
                Slot::Mount(Mount::new("hr", Fixture::default())),
                Slot::Keep("sales".into()),
            ])
            .expect("remounts");

        assert_eq!(names(&server).await, ["hr_echo", "sales_echo"]);
        assert!(!crm.load(Ordering::SeqCst), "a dropped source closes only on close");
        removed.close().await;
        assert!(crm.load(Ordering::SeqCst), "the dropped source closed");
        assert!(!sales.load(Ordering::SeqCst), "the kept source stays open");
    }

    #[tokio::test]
    async fn a_replaced_id_closes_its_old_source() {
        let (old, new) = (Arc::default(), Arc::default());
        let server = Server::new(
            info(),
            (),
            vec![
                Mount::new("sales", Fixture::default()),
                Mount::new("crm", watched(&old)),
            ],
        );
        let (context, _running) = request();

        let removed = server
            .remount(vec![
                Slot::Keep("sales".into()),
                Slot::Mount(Mount::new("crm", watched(&new))),
            ])
            .expect("remounts");
        removed.close().await;

        assert!(old.load(Ordering::SeqCst), "the replaced source closed");
        let mut params = echo("hi");
        params.name = "crm_echo".into();
        let called = server.call_tool(params, context).await.expect("routes");
        let CallToolResponse::Complete(result) = called else {
            panic!("a completed call");
        };
        assert_eq!(result.structured_content, Some(serde_json::json!({ "echoed": "hi" })));
        assert!(!new.load(Ordering::SeqCst), "the new source serves");
    }

    #[tokio::test]
    async fn a_keep_across_one_and_many_renames_without_closing() {
        let sales = Arc::default();
        let server = Server::new(info(), (), vec![Mount::new("sales", watched(&sales))]);

        let grown = server
            .remount(vec![
                Slot::Keep("sales".into()),
                Slot::Mount(Mount::new("crm", Fixture::default())),
            ])
            .expect("grows");
        let grown_names = names(&server).await;
        grown.close().await;
        let shrunk = server.remount(vec![Slot::Keep("sales".into())]).expect("shrinks");
        let shrunk_names = names(&server).await;
        shrunk.close().await;

        assert_eq!(grown_names, ["sales_echo", "crm_echo"]);
        assert_eq!(shrunk_names, ["echo"]);
        assert!(!sales.load(Ordering::SeqCst), "the kept source stays open");
    }

    #[tokio::test]
    async fn a_refused_remount_changes_nothing() {
        let (sales, crm) = (Arc::default(), Arc::default());
        let server = Server::new(
            info(),
            (),
            vec![Mount::new("sales", watched(&sales)), Mount::new("crm", watched(&crm))],
        );
        let before = (names(&server).await, server.get_info().instructions);
        let mount = |id: &str| Slot::Mount(Mount::new(id, Fixture::default()));
        let keep = |id: &str| Slot::Keep(id.into());
        let cases: [(Vec<Slot>, &str); 5] = [
            (Vec::new(), "a server fronts at least one source"),
            (
                vec![mount("my_db"), keep("sales")],
                "mount id \"my_db\" is not [A-Za-z0-9-]{1,32}",
            ),
            (vec![keep("sales"), mount("sales")], "mount id \"sales\" is used twice"),
            (vec![keep("crm"), keep("crm")], "mount id \"crm\" is used twice"),
            (vec![keep("hr")], "no mounted source has id \"hr\""),
        ];

        for (slots, message) in cases {
            let error = server.remount(slots).expect_err(message);

            assert_eq!(error.to_string(), message);
            assert_eq!(
                (names(&server).await, server.get_info().instructions),
                before,
                "{message}"
            );
        }
        assert!(!sales.load(Ordering::SeqCst), "sales stays open");
        assert!(!crm.load(Ordering::SeqCst), "crm stays open");
    }

    #[tokio::test]
    async fn a_call_in_flight_finishes_on_its_source_before_close() {
        let gate = Arc::new(tokio::sync::Notify::new());
        let closed = Arc::default();
        let gated = Fixture {
            gate: Some(Arc::clone(&gate)),
            ..watched(&closed)
        };
        let server = Server::new(info(), (), vec![Mount::new("default", gated)]);
        let (context, _running) = request();
        let blocked = std::time::Duration::from_millis(50);
        let at_once = std::time::Duration::from_secs(5);

        let call = server.call_tool(echo("hi"), context);
        tokio::pin!(call);
        assert!(
            tokio::time::timeout(blocked, &mut call).await.is_err(),
            "the call waits on its gate"
        );
        let removed = server
            .remount(vec![Slot::Mount(Mount::new("default", Fixture::default()))])
            .expect("remounts");
        let close = removed.close();
        tokio::pin!(close);
        assert!(
            tokio::time::timeout(blocked, &mut close).await.is_err(),
            "close waits for the call"
        );
        assert!(
            !closed.load(Ordering::SeqCst),
            "the source stays open while its call runs"
        );
        gate.notify_one();
        let called = tokio::time::timeout(at_once, call)
            .await
            .expect("call ends")
            .expect("routes");
        tokio::time::timeout(at_once, close)
            .await
            .expect("close ends once the call does");

        let CallToolResponse::Complete(result) = called else {
            panic!("a completed call");
        };
        assert_eq!(result.structured_content, Some(serde_json::json!({ "echoed": "hi" })));
        assert!(closed.load(Ordering::SeqCst), "the source closed after its call");
    }

    #[tokio::test]
    async fn a_call_in_flight_on_a_renamed_keep_finishes_under_its_old_name() {
        let gate = Arc::new(tokio::sync::Notify::new());
        let closed = Arc::default();
        let gated = Fixture {
            gate: Some(Arc::clone(&gate)),
            ..watched(&closed)
        };
        let server = Server::new(info(), (), vec![Mount::new("sales", gated)]);
        let (context, _running) = request();
        let blocked = std::time::Duration::from_millis(50);
        let at_once = std::time::Duration::from_secs(5);

        let call = server.call_tool(echo("hi"), context);
        tokio::pin!(call);
        assert!(
            tokio::time::timeout(blocked, &mut call).await.is_err(),
            "the call waits on its gate"
        );
        let removed = server
            .remount(vec![
                Slot::Keep("sales".into()),
                Slot::Mount(Mount::new("crm", Fixture::default())),
            ])
            .expect("grows");
        tokio::time::timeout(at_once, removed.close())
            .await
            .expect("nothing removed: close ends at once");
        gate.notify_one();
        let called = tokio::time::timeout(at_once, call)
            .await
            .expect("call ends")
            .expect("routes");

        let CallToolResponse::Complete(result) = called else {
            panic!("a completed call");
        };
        assert_eq!(result.structured_content, Some(serde_json::json!({ "echoed": "hi" })));
        assert_eq!(names(&server).await, ["sales_echo", "crm_echo"]);
        assert!(!closed.load(Ordering::SeqCst), "the kept source stays open");
    }

    #[tokio::test]
    async fn clones_and_instructions_follow_the_swap() {
        let server = Server::new(
            info(),
            (),
            vec![
                Mount::new("sales", Fixture::default()),
                Mount::new("crm", Fixture::default()),
            ],
        );
        let clone = server.clone();

        server
            .remount(vec![Slot::Keep("crm".into())])
            .expect("remounts")
            .close()
            .await;

        assert_eq!(names(&clone).await, ["echo"]);
        assert_eq!(clone.get_info().instructions.as_deref(), Some(INSTRUCTIONS));
    }
}
