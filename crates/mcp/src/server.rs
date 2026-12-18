//! The MCP server the transports serve, and the sources it fronts.
//!
//! [`Server`] is the only [`ServerHandler`]: it advertises the caller's
//! server info and its [`Mount`]'s [`Features::instructions`], routes calls
//! to the mount's [`Features::tools`], and reports each call and handshake
//! to its [`CallObserver`]. A [`Mount`] is one source's routed tools, its
//! type erased.

use std::fmt;
use std::pin::Pin;
use std::sync::Arc;

use rmcp::handler::server::tool::ToolCallContext;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, Implementation, ListToolsResult, PaginatedRequestParams,
    ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::{NotificationContext, RequestContext};
use rmcp::{ErrorData, RoleServer, ServerHandler};

use crate::observer::CallObserver;
use crate::tool::{ErrorContext, Features, SourceId, ToolManager};

/// Boxed future of a [`Mounted`] method.
type Boxed<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Cloneable MCP server over its mounted sources.
///
/// Clones share each source's [`Arc`], and with it the connection pools.
#[derive(Clone)]
pub struct Server {
    info: Arc<Implementation>,
    observer: Arc<dyn CallObserver>,
    mounts: Arc<[Mount]>,
}

impl fmt::Debug for Server {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Server").finish_non_exhaustive()
    }
}

impl Server {
    /// Serves `mounts`; `info` is the handshake's `serverInfo`, `observer`
    /// sees every routed call and client handshake.
    pub fn new(info: Implementation, observer: impl CallObserver, mounts: Vec<Mount>) -> Self {
        debug_assert_eq!(mounts.len(), 1, "a server fronts exactly one source");
        Self {
            info: Arc::new(info),
            observer: Arc::new(observer),
            mounts: mounts.into(),
        }
    }

    /// Returns `true` when every mounted source's default database answers a trivial query.
    pub async fn ping(&self) -> bool {
        for mount in self.mounts.iter() {
            if !mount.source.ping().await {
                return false;
            }
        }
        true
    }

    /// Closes every live connection pool of every mounted source. Idempotent.
    pub async fn shutdown(&self) {
        for mount in self.mounts.iter() {
            mount.source.shutdown().await;
        }
    }

    /// The mount routing the tool `name`.
    fn route(&self, name: &str) -> Option<&Mount> {
        self.mounts.iter().find(|mount| mount.source.get(name).is_some())
    }
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        let capabilities = ServerCapabilities::builder().enable_tools().build();
        let config = ServerConfig::new(capabilities).with_server_info(Implementation::clone(&self.info));
        match self.mounts.first() {
            Some(mount) => config.with_instructions(mount.source.instructions()),
            None => config,
        }
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        mut context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let Some(mount) = self.route(&request.name) else {
            return Err(ErrorData::invalid_params("tool not found", None));
        };
        if let Some(error_context) = &mount.error_context {
            context.extensions.insert(error_context.clone());
        }
        context.extensions.insert(Arc::clone(&self.observer));
        context.extensions.insert(SourceId(Arc::clone(&mount.id)));
        mount.source.call(request, context).await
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
        let tools = self.mounts.iter().flat_map(|mount| mount.source.list()).collect();
        Ok(ListToolsResult::with_all_items(tools))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.route(name)?.source.get(name).cloned()
    }

    /// Logs the handshake, as rmcp's default does, and tells the observer.
    async fn on_initialized(&self, _context: NotificationContext<RoleServer>) {
        tracing::info!("client initialized");
        self.observer.on_initialized();
    }
}

/// One source's routed tools and instructions, served by a [`Server`].
#[derive(Clone)]
pub struct Mount {
    id: Arc<str>,
    source: Arc<dyn Mounted>,
    error_context: Option<ErrorContext>,
}

impl fmt::Debug for Mount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Mount").field("id", &self.id).finish_non_exhaustive()
    }
}

impl Mount {
    /// Builds `source`'s tools and instructions once, under the source id `id`.
    pub fn new<S: Features>(id: &str, source: S) -> Self {
        Self {
            id: id.into(),
            source: Arc::new(Erased {
                tools: source.tools(),
                instructions: source.instructions(),
                source,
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

/// A source with its tools and instructions, its type erased.
trait Mounted: Send + Sync + 'static {
    fn instructions(&self) -> &str;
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
    instructions: String,
}

impl<S: Features> Mounted for Erased<S> {
    fn instructions(&self) -> &str {
        &self.instructions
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
        Box::pin(self.tools.0.call(ToolCallContext::new(&self.source, request, context)))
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
    use std::sync::atomic::{AtomicBool, Ordering};

    use dbmcp_source::{Mode, Source};
    use rmcp::model::{ContentBlock, NumberOrString, ToolAnnotations};
    use rmcp::service::{RunningService, serve_directly};
    use schemars::JsonSchema;
    use serde::{Deserialize, Serialize};
    use tokio::io::AsyncWriteExt as _;

    use super::*;
    use crate::tool::{ToolDefinition, ToolExecution};

    const INSTRUCTIONS: &str = "Call `echo` first.";

    /// Source offering one tool, with fixed instructions.
    #[derive(Default)]
    struct Fixture {
        down: bool,
        closed: Arc<AtomicBool>,
    }

    impl Source for Fixture {
        async fn redact(&self, message: &str) -> String {
            message.to_owned()
        }

        async fn ping(&self) -> bool {
            !self.down
        }

        async fn shutdown(&self) {
            self.closed.store(true, Ordering::SeqCst);
        }
    }

    impl Features for Fixture {
        fn tools(&self) -> ToolManager<Self> {
            ToolManager::new().register::<Echo, Request>(Mode {
                readonly: true,
                pinned: true,
                rules: false,
                masking: false,
                timeout: None,
            })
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

        fn description(_: Mode) -> String {
            "Returns its text.".into()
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

    /// Records nothing.
    struct Ignore;

    impl CallObserver for Ignore {
        fn on_call(&self, _: &crate::CallRecord<'_>) {}
    }

    /// Observer keeping each call's source and tool, and counting handshakes.
    #[derive(Clone, Default)]
    struct Recorder {
        calls: Arc<std::sync::Mutex<Vec<(String, &'static str)>>>,
        handshakes: Arc<std::sync::atomic::AtomicUsize>,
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
        let server = Server::new(info(), Ignore, vec![Mount::new("default", Fixture::default())]);

        let config = server.get_info();

        assert_eq!(config.instructions.as_deref(), Some(INSTRUCTIONS));
        assert_eq!(config.server_info, info());
        assert!(config.capabilities.tools.is_some(), "tools capability");
    }

    #[tokio::test]
    async fn one_mount_lists_and_routes_its_tools_under_bare_names() {
        let server = Server::new(info(), Ignore, vec![Mount::new("default", Fixture::default())]);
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
        let server = Server::new(info(), Ignore, vec![Mount::new("default", Fixture::default())]);
        let (context, _running) = request();

        let mut params = echo("hi");
        params.name = "default_echo".into();
        let error = server.call_tool(params, context).await.expect_err("not routed");

        assert_eq!(error, ErrorData::invalid_params("tool not found", None));
        assert!(server.get_tool("default_echo").is_none());
    }

    #[tokio::test]
    async fn ping_and_shutdown_reach_the_mounted_source() {
        let closed = Arc::new(AtomicBool::new(false));
        let up = Server::new(info(), Ignore, vec![Mount::new("default", Fixture::default())]);
        let down = Fixture {
            down: true,
            closed: Arc::clone(&closed),
        };
        let down = Server::new(info(), Ignore, vec![Mount::new("default", down)]);

        assert!(up.ping().await, "an answering source");
        assert!(!down.ping().await, "a source that does not answer");
        down.shutdown().await;
        assert!(closed.load(Ordering::SeqCst), "pools closed");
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
