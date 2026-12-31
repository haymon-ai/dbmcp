//! [`Server`], the only [`ServerHandler`], and the [`Mount`]s it routes tool calls to.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::ops::ControlFlow;
use std::sync::{Arc, Mutex, PoisonError, RwLock, Weak};
use std::time::Duration;

use dbmcp_source::{Mode, Source as _};
use dbmcp_types::SourceId;
use futures_util::future::BoxFuture;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, DiscoverResult, Implementation, InitializeRequestParams, InitializeResult,
    JsonObject, ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, SubscriptionFilter, Tool,
};
use rmcp::service::{NotificationContext, RequestContext, ServiceError, SubscriptionContext, SubscriptionSendError};
use rmcp::{ErrorData, RoleServer, ServerHandler};
use sailfish::TemplateSimple;
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::guard::{CallGuard, Guards};
use crate::observer::{CallObserver, Facts};
use crate::outcome::Outcome;
use crate::pipe::{self, Caller, Redact, Routed, known, not_found};
use crate::tool::{ErrorContext, Features, Ran, TOOLS, ToolManager};

/// Cloneable MCP server over its mounted sources; clones see every [`Server::remount`].
#[derive(Clone)]
pub struct Server {
    info: Arc<Implementation>,
    observer: Arc<dyn CallObserver>,
    guards: Guards,
    /// Swapped whole by [`Server::remount`], so a poisoned lock is safe to recover.
    snapshot: Arc<RwLock<Arc<Snapshot>>>,
    list_changed: bool,
    stateless: bool,
    /// Holds a token per running tool call; closed by [`Server::finish_calls`].
    calls: TaskTracker,
    /// Signalled when the tool list changes, or may have.
    tool_list: watch::Sender<()>,
    /// Legacy sessions' list-changed notifiers and their stop, both ended by [`Server::shutdown`].
    notifiers: TaskTracker,
    stop: CancellationToken,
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
    /// Without any, it offers no tools until a [`Server::remount`].
    ///
    /// # Panics
    ///
    /// Panics when two or more mounts share an id.
    pub fn new(info: Implementation, observer: impl CallObserver, mounts: Vec<Mount>) -> Self {
        let slots: Vec<Slot> = mounts.into_iter().map(Slot::Mount).collect();
        check(&slots, &[]).unwrap_or_else(|error| panic!("{error}"));
        let (snapshot, _) = Snapshot::build(slots, &[]);
        Self {
            info: Arc::new(info),
            observer: Arc::new(observer),
            guards: Guards::default(),
            snapshot: Arc::new(RwLock::new(Arc::new(snapshot))),
            list_changed: false,
            stateless: false,
            calls: TaskTracker::new(),
            tool_list: watch::Sender::new(()),
            notifiers: TaskTracker::new(),
            stop: CancellationToken::new(),
        }
    }

    /// Adds a guard asked before each tool call, after those added earlier.
    ///
    /// `name` tells it apart in [`CallRecord::verdict`](crate::CallRecord::verdict).
    /// Without guards every call may run; with any, a call runs only if at
    /// least one allows it and none denies it. `tools/list` lists only the
    /// tools the caller may call, and the instructions name only their sources,
    /// though the text of either may still mention another tool. A denied call
    /// still shows that the tool exists; see [`Verdict::hide`](crate::Verdict::hide).
    /// Call [`Server::tool_list_changed`] when a guard changes its mind.
    #[must_use]
    pub fn guard(mut self, name: &'static str, guard: impl CallGuard) -> Self {
        self.guards = self.guards.with(name, guard);
        self
    }

    /// Advertises `tools.listChanged` and notifies legacy stdio sessions and
    /// `subscriptions/listen` streams when the tools they may call
    /// change. Off by default.
    #[must_use]
    pub fn enable_tool_list_changed(mut self) -> Self {
        self.list_changed = true;
        self
    }

    /// Leaves `tools.listChanged` out of the legacy `initialize` result: a
    /// stateless transport drops `initialized`, so those clients are never notified.
    #[must_use]
    pub fn stateless(mut self) -> Self {
        self.stateless = true;
        self
    }

    /// Serves `slots` in place of the running sources, in slot order.
    ///
    /// Swaps are serialized; only sessions initialized afterwards see the new
    /// instructions. Returns the removed sources, to [close](Removed::close).
    ///
    /// Tells each [list-changed](Server::enable_tool_list_changed) subscriber
    /// when the tools it may call (order included) change.
    ///
    /// # Errors
    ///
    /// [`RemountError`] when the slots would not make a valid server; nothing changes.
    pub fn remount(&self, slots: Vec<Slot>) -> Result<Removed, RemountError> {
        let mut current = self.snapshot.write().unwrap_or_else(PoisonError::into_inner);
        // A refused `slots` drops after the guard: locals drop before parameters.
        check(&slots, &current.routes)?;
        let (next, removed) = Snapshot::build(slots, &current.routes);
        let next = Arc::new(next);
        let old = std::mem::replace(&mut *current, Arc::clone(&next));
        // Unlock first: the old snapshot may hold a source's last reference.
        drop(current);
        // Guards may decide on facts, so new ones can change what a caller sees.
        let changed =
            self.tool_list.receiver_count() > 0 && (old.tools() != next.tools() || !old.facts().eq(next.facts()));
        drop(old);
        self.tool_list.send_if_modified(|()| changed);
        Ok(Removed { routes: removed })
    }

    /// Tells [list-changed](Server::enable_tool_list_changed) subscribers whose tools changed.
    ///
    /// Call it when a [guard](Server::guard)'s answers change; it asks the guards again.
    pub fn tool_list_changed(&self) {
        self.tool_list.send_replace(());
    }

    /// Returns `true` once any mounted source's default database answers a trivial query.
    ///
    /// Open sources are pinged at once; [late](Mount::late) ones only while none
    /// answers, one after another in mount order.
    /// A source runs one ping at a time; callers share it, and it outlives a caller that stops waiting.
    pub async fn ping(&self) -> bool {
        let snapshot = self.current();
        let (open, unopened): (Vec<&Route>, Vec<&Route>) =
            snapshot.routes.iter().partition(|route| route.source.is_open());
        let mut pings: JoinSet<bool> = open.into_iter().map(Route::answers).collect();
        for route in unopened {
            if let Ok(true) = tokio::time::timeout(OPEN_NEXT_AFTER, any(&mut pings)).await {
                return true;
            }
            pings.spawn(route.answers());
        }
        any(&mut pings).await
    }

    /// Ends the legacy notifiers and closes every source's pools, concurrently. Idempotent.
    pub async fn shutdown(&self) {
        self.stop.cancel();
        self.notifiers.close();
        let snapshot = self.current();
        let mut closes = JoinSet::new();
        for route in &snapshot.routes {
            let source = Arc::clone(&route.source);
            closes.spawn(async move { source.shutdown().await });
        }
        tokio::join!(closes.join_all(), self.notifiers.wait());
    }

    /// Refuses new tool calls, then waits until the observer has seen every running one.
    ///
    /// Has no time limit, and cancels no call: the transport does.
    pub async fn finish_calls(&self) {
        self.calls.close();
        self.calls.wait().await;
    }

    async fn instructions(&self, caller: &Caller, cancel: &CancellationToken) -> Result<Option<String>, ErrorData> {
        let snapshot = self.current();
        let visible = snapshot.visible(&self.guards, caller, cancel).await?;
        Ok(snapshot.instructions(&visible))
    }

    fn current(&self) -> Arc<Snapshot> {
        let snapshot = self.snapshot.read().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(&snapshot)
    }

    fn watcher(&self, caller: Caller) -> Watcher {
        // Subscribed before the snapshot is read, so no remount is missed.
        let changes = self.tool_list.subscribe();
        Watcher {
            first: self.current(),
            changes,
            snapshot: Arc::downgrade(&self.snapshot),
            guards: self.guards.clone(),
            caller,
        }
    }
}

/// How long [`Server::ping`] waits before it opens another source, so a silent
/// one cannot use up the caller's time limit.
const OPEN_NEXT_AFTER: Duration = Duration::from_millis(250);

async fn any(pings: &mut JoinSet<bool>) -> bool {
    while let Some(answered) = pings.join_next().await {
        if answered.is_ok_and(|answered| answered) {
            return true;
        }
    }
    false
}

/// One list-changed subscriber's view of the tools it may call.
struct Watcher {
    /// The snapshot when it subscribed.
    first: Arc<Snapshot>,
    changes: watch::Receiver<()>,
    /// Weak, so a subscriber that is gone keeps no source alive.
    snapshot: Weak<RwLock<Arc<Snapshot>>>,
    guards: Guards,
    caller: Caller,
}

impl Watcher {
    /// Calls `notify` each time the tools the caller may call change.
    async fn run<F>(mut self, cancel: &CancellationToken, mut notify: impl FnMut() -> F)
    where
        F: Future<Output = ControlFlow<()>>,
    {
        let Ok(mut seen) = self.first.visible_tools(&self.guards, &self.caller, cancel).await else {
            return;
        };
        drop(self.first);
        while let Some(Ok(())) = cancel.run_until_cancelled(self.changes.changed()).await {
            let Some(lock) = self.snapshot.upgrade() else {
                break;
            };
            let current = Arc::clone(&*lock.read().unwrap_or_else(PoisonError::into_inner));
            drop(lock);
            let Ok(tools) = current.visible_tools(&self.guards, &self.caller, cancel).await else {
                break;
            };
            drop(current);
            if tools == seen {
                continue;
            }
            seen = tools;
            let Some(ControlFlow::Continue(())) = cancel.run_until_cancelled(notify()).await else {
                break;
            };
        }
    }
}

/// What [`Server::remount`] makes of one source, in route order.
#[derive(Debug)]
pub enum Slot {
    /// Keeps the running source with this id, and its pools and calls in flight.
    Keep(SourceId),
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

struct Snapshot {
    routes: Box<[Route]>,
}

impl Snapshot {
    /// The snapshot `slots`, passed by [`check`], make of `running`, and the running routes it drops.
    fn build(slots: Vec<Slot>, running: &[Route]) -> (Self, Vec<Route>) {
        let mut left: HashMap<SourceId, Route> =
            running.iter().map(|route| (route.id.clone(), route.clone())).collect();
        let prefixed = slots.len() > 1;
        let renamed = prefixed != (running.len() > 1);
        let routes: Box<[Route]> = slots
            .into_iter()
            .map(|slot| match slot {
                Slot::Keep(id) => {
                    let mut route = left.remove(&id).expect("check found every kept id");
                    if renamed {
                        route.source = route.source.rename(prefixed.then_some(&route.id));
                    }
                    route
                }
                Slot::Mount(mount) => mount.route(prefixed),
            })
            .collect();
        (Self { routes }, left.into_values().collect())
    }

    fn tools(&self) -> Vec<&Tool> {
        self.offered().map(|(_, _, tool)| tool).collect()
    }

    fn facts(&self) -> impl Iterator<Item = &Facts> {
        self.routes.iter().map(|route| &*route.facts)
    }

    /// Every tool after its route and its unprefixed name, in route order.
    fn offered(&self) -> impl Iterator<Item = (&Route, &'static str, &Tool)> {
        self.routes.iter().flat_map(|route| {
            let tools = route.source.list();
            tools.into_iter().map(move |(name, tool)| (route, name, tool))
        })
    }

    async fn visible(
        &self,
        guards: &Guards,
        caller: &Caller,
        cancel: &CancellationToken,
    ) -> Result<Vec<(&Route, &Tool)>, ErrorData> {
        let offered = self
            .offered()
            .map(|(route, name, tool)| (caller.call(None, &route.id, &route.facts, name), (route, tool)));
        cancel
            .run_until_cancelled(guards.visible(&caller.scope(), offered))
            .await
            .ok_or_else(|| ErrorData::internal_error("request cancelled", None))
    }

    async fn visible_tools(
        &self,
        guards: &Guards,
        caller: &Caller,
        cancel: &CancellationToken,
    ) -> Result<Vec<Tool>, ErrorData> {
        let visible = self.visible(guards, caller, cancel).await?;
        Ok(visible.into_iter().map(|(_, tool)| tool.clone()).collect())
    }

    /// The only mount's instructions, else shared rules and a line per source of
    /// `visible`; `None` without any.
    fn instructions(&self, visible: &[(&Route, &Tool)]) -> Option<String> {
        let mut mounts: Vec<&Route> = visible.iter().map(|(route, _)| *route).collect();
        mounts.dedup_by_key(|route| &route.id);
        if mounts.is_empty() {
            return None;
        }
        if let [only] = &*self.routes {
            return Some(only.source.instructions());
        }
        let instructions = Instructions { mounts: &mounts };
        Some(instructions.render_once().expect("instructions template renders"))
    }

    /// The route tool `name` belongs to, whether or not it offers that tool: the only one, else the one its prefix names.
    fn route(&self, name: &str) -> Option<&Route> {
        match &*self.routes {
            [only] => Some(only),
            routes => {
                let (id, _) = SourceId::split_tool(name)?;
                routes.iter().find(|route| &*route.id == id)
            }
        }
    }
}

/// Refuses `slots` that would not make a server over `running`.
///
/// Borrows `slots`, so [`Server::remount`] drops refused ones after unlocking.
fn check(slots: &[Slot], running: &[Route]) -> Result<(), RemountError> {
    let mut seen = HashSet::new();
    let running: HashSet<&str> = running.iter().map(|route| &*route.id).collect();
    for slot in slots {
        let id = slot.id();
        if !seen.insert(id) {
            return Err(RemountError::DuplicateId(id.into()));
        }
        if matches!(slot, Slot::Keep(_)) && !running.contains(id) {
            return Err(RemountError::NotMounted(id.into()));
        }
    }
    Ok(())
}

impl ServerHandler for Server {
    /// Without instructions: they depend on the caller, so `initialize` and `discover` add them.
    fn get_info(&self) -> ServerConfig {
        let mut capabilities = ServerCapabilities::builder().enable_tools().build();
        if let Some(tools) = &mut capabilities.tools {
            tools.list_changed = self.list_changed.then_some(true);
        }
        ServerConfig::new(capabilities).with_server_info(Implementation::clone(&self.info))
    }

    /// Negotiates as rmcp's default does; a [stateless](Server::stateless) server drops `tools.listChanged`.
    async fn initialize(
        &self,
        request: InitializeRequestParams,
        mut context: RequestContext<RoleServer>,
    ) -> Result<InitializeResult, ErrorData> {
        context.peer.set_peer_info(request.clone());
        let mut result = self.negotiate_initialize(&request)?;
        let mut caller = Caller::take(&mut context);
        // The revision just negotiated, which later requests name.
        caller.protocol = known(&result.protocol_version);
        result.instructions = self.instructions(&caller, &context.ct).await?;
        if self.stateless
            && let Some(tools) = &mut result.capabilities.tools
        {
            tools.list_changed = None;
        }
        Ok(result)
    }

    /// Answers as rmcp's default does, with the caller's instructions.
    async fn discover(&self, mut context: RequestContext<RoleServer>) -> Result<DiscoverResult, ErrorData> {
        let mut config = self.get_info();
        let caller = Caller::take(&mut context);
        config.instructions = self.instructions(&caller, &context.ct).await?;
        Ok(DiscoverResult::from_server_info(
            self.supported_protocol_versions().into_owned(),
            config,
        ))
    }

    /// Routes the call to its source; a panic outside the tool (such as in
    /// the observer) answers a value-free internal error and is not observed.
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        mut context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        // Taken before the check, so `finish_calls` waits for every call it does not refuse.
        let _call = self.calls.token();
        if self.calls.is_closed() {
            return Err(ErrorData::internal_error("server is shutting down", None));
        }
        // Subscribed under the read lock, so no call joins a route after a swap removed it.
        let (route, _in_flight) = {
            let snapshot = self.snapshot.read().unwrap_or_else(PoisonError::into_inner);
            let Some(route) = snapshot.route(&request.name) else {
                return Err(not_found());
            };
            (route.clone(), route.in_flight.subscribe())
        };
        let arguments = request.arguments.unwrap_or_default();
        let statement = route
            .source
            .get(&request.name)
            .and_then(|tool| statement(tool, &arguments));
        let Some((tool, running)) = route.source.run(&request.name, arguments) else {
            return Err(not_found());
        };
        let routed = Routed {
            observer: &*self.observer,
            guards: &self.guards,
            source: &route.id,
            facts: &route.facts,
            redact: &*route.source,
            context: route.error_context.as_ref(),
        };
        let caller = Caller::take(&mut context);
        pipe::run(routed, tool, running, caller, statement, context.ct.clone())
            .await
            .map(Into::into)
    }

    /// The list depends on the caller and changes on remount, so no cache
    /// hint is set: rmcp fills the conservative `ttlMs: 0` / `cacheScope: private`.
    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        mut context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let caller = Caller::take(&mut context);
        let tools = self.current().visible_tools(&self.guards, &caller, &context.ct).await?;
        Ok(ListToolsResult::with_all_items(tools))
    }

    /// For rmcp's HTTP check of `Mcp-Param-*` headers. `None` with any guard: it cannot
    /// be asked here, and the check would reveal a [hidden](crate::Verdict::hide) tool.
    fn get_tool(&self, name: &str) -> Option<Tool> {
        if !self.guards.is_empty() {
            return None;
        }
        self.current().route(name)?.source.get(name).cloned()
    }

    fn accepted_subscription_filter(&self, _requested: &SubscriptionFilter) -> Option<SubscriptionFilter> {
        self.list_changed
            .then(|| SubscriptionFilter::builder().tools_list_changed().build())
    }

    async fn listen(&self, context: SubscriptionContext) -> Result<(), ErrorData> {
        if context.accepted().tools_list_changed != Some(true) {
            context.cancelled().await;
            return Ok(());
        }
        let request = context.request_context();
        let watcher = self.watcher(Caller::read(request));
        let sink = context.sink();
        let send = || {
            notify(sink.notify_tool_list_changed(), |error| {
                matches!(
                    error,
                    SubscriptionSendError::SubscriptionClosed
                        | SubscriptionSendError::Service(ServiceError::TransportClosed)
                )
            })
        };
        Box::pin(watcher.run(&request.ct, send)).await;
        Ok(())
    }

    /// Logs the handshake, as rmcp's default does, and tells the observer.
    async fn on_initialized(&self, context: NotificationContext<RoleServer>) {
        tracing::info!("client initialized");
        self.observer.on_initialized();
        if self.list_changed {
            let watcher = self.watcher(Caller::session(&context));
            let peer = context.peer;
            let stop = self.stop.clone();
            self.notifiers.spawn(async move {
                let send = || {
                    notify(peer.notify_tool_list_changed(), |error| {
                        matches!(error, ServiceError::TransportClosed)
                    })
                };
                watcher.run(&stop, send).await;
            });
        }
    }
}

/// The `query` string in `arguments`; `None` when `tool` takes no such argument.
fn statement(tool: &Tool, arguments: &JsonObject) -> Option<String> {
    tool.input_schema.get("properties")?.get("query")?;
    arguments.get("query")?.as_str().map(str::to_owned)
}

/// How long one `notifications/tools/list_changed` may take to send.
const NOTIFY_TIMEOUT: Duration = Duration::from_secs(10);

/// Sends one tool-list notice in time; breaks once the subscriber is gone.
async fn notify<E>(send: impl Future<Output = Result<(), E>>, closed: impl Fn(&E) -> bool) -> ControlFlow<()> {
    match tokio::time::timeout(NOTIFY_TIMEOUT, send).await {
        Ok(Ok(())) => ControlFlow::Continue(()),
        Ok(Err(error)) if closed(&error) => {
            tracing::debug!(reason = "closed", "tool list subscriber gone");
            ControlFlow::Break(())
        }
        Ok(Err(_)) => {
            tracing::warn!(reason = "send failed", "tool list change not sent");
            ControlFlow::Continue(())
        }
        Err(_) => {
            tracing::warn!(reason = "timed out", "tool list change not sent");
            ControlFlow::Continue(())
        }
    }
}

#[derive(TemplateSimple)]
#[template(path = "server/instructions.md")]
struct Instructions<'a> {
    mounts: &'a [&'a Route],
}

/// One source to be served by a [`Server`], under its id.
pub struct Mount {
    id: SourceId,
    /// Its tools named bare; renamed when routed beside other sources.
    source: Arc<dyn Mounted>,
    facts: Facts,
    error_context: Option<ErrorContext>,
}

impl fmt::Debug for Mount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Mount").field("id", &self.id).finish_non_exhaustive()
    }
}

impl Mount {
    /// Mounts `source` under `id`.
    pub fn new<S: Features>(id: SourceId, source: S) -> Self {
        Self::late(id, Arc::new(Ready(Arc::new(source))))
    }

    /// Mounts a source that `provider` opens at its first call or [ping](Server::ping).
    ///
    /// Listing its tools opens nothing. A failed open answers a fixed error that
    /// hides the cause; the next call tries again.
    pub fn late<P: Provider>(id: SourceId, provider: Arc<P>) -> Self {
        Self {
            facts: Facts::of(&id),
            id,
            source: Erased::build(provider, None),
            error_context: None,
        }
    }

    /// Holds the place of a source that cannot serve; it lists no tools.
    ///
    /// Calls of `explain`, `objects`, `read` and `write` answer a fixed error
    /// that hides the cause, so log it. Its ping always fails.
    #[must_use]
    pub fn broken(id: SourceId) -> Self {
        Self {
            facts: Facts::of(&id),
            id,
            source: Arc::new(Broken { prefix: String::new() }),
            error_context: None,
        }
    }

    /// Returns whether the source's default database answers a trivial query; the future owns its source.
    pub fn ping(&self) -> impl Future<Output = bool> + Send + 'static {
        let source = Arc::clone(&self.source);
        async move { source.ping().await }
    }

    /// Closes the pools of a source that will not be served.
    pub fn shutdown(&self) -> impl Future<Output = ()> + Send + 'static {
        let source = Arc::clone(&self.source);
        async move { source.shutdown().await }
    }

    fn route(self, prefixed: bool) -> Route {
        Route {
            source: if prefixed {
                self.source.rename(Some(&self.id))
            } else {
                self.source
            },
            id: self.id,
            facts: Arc::new(self.facts),
            error_context: self.error_context,
            in_flight: watch::Sender::new(()),
            pinging: Arc::default(),
        }
    }

    /// Tells guards and observers `facts` about the source; by default its id is the key.
    #[must_use]
    pub fn with_facts(mut self, facts: Facts) -> Self {
        self.facts = facts;
        self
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
    id: SourceId,
    source: Arc<dyn Mounted>,
    facts: Arc<Facts>,
    error_context: Option<ErrorContext>,
    /// Each running call holds a receiver; [`Removed::close`] waits until none do.
    in_flight: watch::Sender<()>,
    /// The answer of the source's running ping, `None` until it answers.
    pinging: Arc<Mutex<Option<watch::Receiver<Option<bool>>>>>,
}

impl Route {
    fn answers(&self) -> impl Future<Output = bool> + Send + 'static {
        let mut answer = self.ping();
        async move {
            answer
                .wait_for(Option::is_some)
                .await
                .is_ok_and(|answer| *answer == Some(true))
        }
    }

    /// The source's running ping, or a new one; a spawned ping is never cut off mid-handshake.
    fn ping(&self) -> watch::Receiver<Option<bool>> {
        let mut running = self.pinging.lock().unwrap_or_else(PoisonError::into_inner);
        // A sender dropped without an answer (a panicked ping) ends that ping too.
        if let Some(answer) = running
            .as_ref()
            .filter(|answer| answer.borrow().is_none() && answer.has_changed().is_ok())
        {
            return answer.clone();
        }
        let (sender, answer) = watch::channel(None);
        let source = Arc::clone(&self.source);
        tokio::spawn(async move { sender.send_replace(Some(source.ping().await)) });
        *running = Some(answer.clone());
        answer
    }
}

/// Opens one source when first needed; see [`Mount::late`].
pub trait Provider: Send + Sync + 'static {
    type Source: Features;

    /// The mode the source has once open; it must never change.
    fn mode(&self) -> Mode;

    /// The source, opened if needed; concurrent callers must share one open.
    ///
    /// # Errors
    ///
    /// [`Unopened`] when it cannot open; the next call tries again.
    fn open(&self) -> impl Future<Output = Result<Arc<Self::Source>, Unopened>> + Send;

    /// The source, if it is open.
    fn opened(&self) -> Option<Arc<Self::Source>>;

    /// Closes the source, even one still opening; it must not open again. Idempotent.
    fn shutdown(&self) -> impl Future<Output = ()> + Send;
}

/// A [`Provider`] could not open its source; the provider logs why.
#[derive(Debug, thiserror::Error)]
#[error("the source could not be opened")]
pub struct Unopened;

struct Ready<S>(Arc<S>);

impl<S: Features> Provider for Ready<S> {
    type Source = S;

    fn mode(&self) -> Mode {
        self.0.mode()
    }

    async fn open(&self) -> Result<Arc<S>, Unopened> {
        Ok(Arc::clone(&self.0))
    }

    fn opened(&self) -> Option<Arc<S>> {
        Some(Arc::clone(&self.0))
    }

    async fn shutdown(&self) {
        self.0.shutdown().await;
    }
}

/// A source with its tools, its type erased.
trait Mounted: Redact + Send + Sync + 'static {
    fn backend(&self) -> &'static str;
    fn mode(&self) -> Mode;
    fn instructions(&self) -> String;
    /// Each tool after its unprefixed name.
    fn list(&self) -> Vec<(&'static str, &Tool)>;
    fn get(&self, name: &str) -> Option<&Tool>;
    /// Starts tool `name`, with its unprefixed name; opens nothing until polled.
    fn run(&self, name: &str, arguments: JsonObject) -> Option<(&'static str, BoxFuture<'_, Ran>)>;
    /// Whether a ping opens nothing.
    fn is_open(&self) -> bool;
    fn ping(&self) -> BoxFuture<'_, bool>;
    fn shutdown(&self) -> BoxFuture<'_, ()>;
    /// The same source with its tools named for the given id, or bare given `None`.
    fn rename(&self, id: Option<&SourceId>) -> Arc<dyn Mounted>;
}

const NOT_OPENED: &str = "this source could not be opened; an administrator finds the reason in the server log";

struct Erased<P: Provider> {
    provider: Arc<P>,
    tools: ToolManager<P::Source>,
}

impl<P: Provider> Erased<P> {
    fn build(provider: Arc<P>, id: Option<&SourceId>) -> Arc<dyn Mounted> {
        let tools = match id {
            None => ToolManager::new(),
            Some(id) => ToolManager::named(id, P::Source::BACKEND),
        };
        Arc::new(Self {
            tools: P::Source::tools(provider.mode(), tools),
            provider,
        })
    }
}

impl<P: Provider> Mounted for Erased<P> {
    fn backend(&self) -> &'static str {
        P::Source::BACKEND
    }

    fn mode(&self) -> Mode {
        self.provider.mode()
    }

    fn instructions(&self) -> String {
        P::Source::instructions(self.provider.mode())
    }

    fn list(&self) -> Vec<(&'static str, &Tool)> {
        self.tools.offered()
    }

    fn get(&self, name: &str) -> Option<&Tool> {
        self.tools.get(name)
    }

    fn run(&self, name: &str, arguments: JsonObject) -> Option<(&'static str, BoxFuture<'_, Ran>)> {
        let (tool, run) = self.tools.runner(name)?;
        let running = async move {
            match self.provider.open().await {
                Ok(source) => run(&source, arguments).await,
                Err(Unopened) => Ran::Failed {
                    outcome: Outcome::Connection,
                    gate: None,
                    message: NOT_OPENED.to_owned(),
                },
            }
        };
        Some((tool, Box::pin(running)))
    }

    fn is_open(&self) -> bool {
        self.provider.opened().is_some()
    }

    fn ping(&self) -> BoxFuture<'_, bool> {
        Box::pin(async {
            match self.provider.open().await {
                Ok(source) => source.ping().await,
                Err(Unopened) => false,
            }
        })
    }

    fn shutdown(&self) -> BoxFuture<'_, ()> {
        Box::pin(self.provider.shutdown())
    }

    fn rename(&self, id: Option<&SourceId>) -> Arc<dyn Mounted> {
        Self::build(Arc::clone(&self.provider), id)
    }
}

impl<P: Provider> Redact for Erased<P> {
    /// Unopened, nothing here can redact, so only the fixed text goes out.
    fn redact<'a>(&'a self, message: &'a str) -> BoxFuture<'a, String> {
        Box::pin(async move {
            match self.provider.opened() {
                Some(source) => source.redact(message).await,
                None => NOT_OPENED.to_owned(),
            }
        })
    }
}

const NOT_SERVING: &str = "this source is not serving: its configuration has a problem only an administrator can fix";

struct Broken {
    /// Empty when tool names are bare.
    prefix: String,
}

impl Mounted for Broken {
    fn backend(&self) -> &'static str {
        ""
    }

    fn mode(&self) -> Mode {
        Mode {
            readonly: false,
            pinned: false,
            rules: false,
            masking: false,
            timeout: None,
        }
    }

    fn instructions(&self) -> String {
        String::new()
    }

    fn list(&self) -> Vec<(&'static str, &Tool)> {
        Vec::new()
    }

    fn get(&self, _: &str) -> Option<&Tool> {
        None
    }

    fn run(&self, name: &str, _: JsonObject) -> Option<(&'static str, BoxFuture<'_, Ran>)> {
        let bare = name.strip_prefix(self.prefix.as_str())?;
        let tool = TOOLS.into_iter().find(|tool| *tool == bare)?;
        let ran = Ran::Failed {
            outcome: Outcome::Connection,
            gate: None,
            message: NOT_SERVING.to_owned(),
        };
        Some((tool, Box::pin(std::future::ready(ran))))
    }

    fn is_open(&self) -> bool {
        true
    }

    fn ping(&self) -> BoxFuture<'_, bool> {
        Box::pin(std::future::ready(false))
    }

    fn shutdown(&self) -> BoxFuture<'_, ()> {
        Box::pin(std::future::ready(()))
    }

    fn rename(&self, id: Option<&SourceId>) -> Arc<dyn Mounted> {
        let prefix = id.map_or_default(SourceId::tool_prefix);
        Arc::new(Self { prefix })
    }
}

impl Redact for Broken {
    /// Drops what an [`ErrorContext`] appended, as nothing here can redact it.
    fn redact<'a>(&'a self, _: &'a str) -> BoxFuture<'a, String> {
        Box::pin(std::future::ready(NOT_SERVING.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use dbmcp_source::Source;
    use futures_util::FutureExt as _;
    use rmcp::ServiceExt as _;
    use rmcp::model::{CacheScope, ClientCapabilities, ContentBlock, NumberOrString, ToolAnnotations};
    use rmcp::service::{RunningService, ServerInitializeError, serve_directly};
    use schemars::JsonSchema;
    use serde::{Deserialize, Serialize};
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf};

    use super::*;

    use crate::guard::Verdict;
    use crate::pipe::PANICKED;
    use crate::tool::{ToolDefinition, ToolExecution};

    fn source_id(id: &str) -> SourceId {
        SourceId::parse(id).expect("valid id")
    }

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
        /// Whether `echo` panics with its text.
        panics: bool,
        fails: bool,
        #[expect(dead_code, reason = "read only by its Drop")]
        dropped: Probe,
    }

    #[derive(Default)]
    struct Probe(Arc<AtomicBool>);

    impl Drop for Probe {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    impl Default for Fixture {
        fn default() -> Self {
            Self::new(true, true, false)
        }
    }

    const fn mode(readonly: bool, pinned: bool, masking: bool) -> Mode {
        Mode {
            readonly,
            pinned,
            rules: false,
            masking,
            timeout: None,
        }
    }

    impl Fixture {
        fn new(readonly: bool, pinned: bool, masking: bool) -> Self {
            Self {
                mode: mode(readonly, pinned, masking),
                down: false,
                closed: Arc::default(),
                meet: None,
                gate: None,
                panics: false,
                fails: false,
                dropped: Probe::default(),
            }
        }
    }

    impl Source for Fixture {
        async fn redact(&self, message: &str) -> String {
            message.replace("jane@doe.com", "<EMAIL_ADDRESS>")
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
        type Error = ErrorData;

        fn tools(mode: Mode, tools: ToolManager<Self>) -> ToolManager<Self> {
            tools.register::<Echo, Request>(mode)
        }

        fn mode(&self) -> Mode {
            self.mode
        }

        fn instructions(_: Mode) -> String {
            INSTRUCTIONS.into()
        }
    }

    /// Read-only source offering `echo`, `hush` and `read`.
    struct Trio;

    impl Source for Trio {
        async fn redact(&self, message: &str) -> String {
            message.to_owned()
        }

        async fn ping(&self) -> bool {
            true
        }

        async fn shutdown(&self) {}
    }

    impl Features for Trio {
        const BACKEND: &'static str = "Echo DB";
        type Error = ErrorData;

        fn tools(mode: Mode, tools: ToolManager<Self>) -> ToolManager<Self> {
            tools
                .register::<Echo, Request>(mode)
                .register::<Hush, Request>(mode)
                .register::<Read, Query>(mode)
        }

        fn mode(&self) -> Mode {
            mode(true, true, false)
        }

        fn instructions(_: Mode) -> String {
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

    struct Echo;

    impl<S: Source> ToolDefinition<S> for Echo {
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
            assert!(!fixture.panics, "{}", request.text);
            if fixture.fails {
                return Err(ErrorData::internal_error(request.text, None));
            }
            Ok(Response { echoed: request.text })
        }
    }

    impl ToolExecution<Trio, Request> for Echo {
        async fn invoke(_: &Trio, request: Request) -> Result<Response, ErrorData> {
            Ok(Response { echoed: request.text })
        }
    }

    struct Hush;

    impl ToolDefinition<Trio> for Hush {
        type Output = Response;
        type Error = ErrorData;

        fn name() -> &'static str {
            "hush"
        }

        fn title() -> &'static str {
            "Hush"
        }

        fn description(_: Mode, _: &str) -> String {
            "Drops its text.".to_owned()
        }

        fn annotations() -> ToolAnnotations {
            ToolAnnotations::new().read_only(true)
        }
    }

    impl ToolExecution<Trio, Request> for Hush {
        async fn invoke(_: &Trio, _: Request) -> Result<Response, ErrorData> {
            Ok(Response { echoed: String::new() })
        }
    }

    #[derive(Deserialize, JsonSchema)]
    struct Query {
        query: String,
    }

    struct Read;

    impl ToolDefinition<Trio> for Read {
        type Output = Response;
        type Error = ErrorData;

        fn name() -> &'static str {
            "read"
        }

        fn title() -> &'static str {
            "Read"
        }

        fn description(_: Mode, _: &str) -> String {
            "Returns its query.".to_owned()
        }

        fn annotations() -> ToolAnnotations {
            ToolAnnotations::new().read_only(true)
        }
    }

    impl ToolExecution<Trio, Query> for Read {
        async fn invoke(_: &Trio, request: Query) -> Result<Response, ErrorData> {
            Ok(Response { echoed: request.query })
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

    async fn initialized(
        server: &Server,
        (context, _running): (RequestContext<RoleServer>, RunningService<RoleServer, Bare>),
    ) -> InitializeResult {
        let params = InitializeRequestParams::new(ClientCapabilities::default(), info());
        server.initialize(params, context).await.expect("initializes")
    }

    fn echo(text: &str) -> CallToolRequestParams {
        named("echo", text)
    }

    fn named(name: &str, text: &str) -> CallToolRequestParams {
        let arguments = serde_json::json!({ "text": text });
        CallToolRequestParams::new(name.to_owned()).with_arguments(arguments.as_object().expect("object").clone())
    }

    fn echoed(called: CallToolResponse) -> Option<serde_json::Value> {
        let CallToolResponse::Complete(result) = called else {
            panic!("a completed call");
        };
        result.structured_content
    }

    #[derive(Clone, Debug, PartialEq)]
    struct Identity(&'static str);

    #[derive(Clone, Default)]
    struct Recorder {
        calls: Arc<Mutex<Vec<(String, &'static str)>>>,
        callers: Arc<Mutex<Vec<Option<Identity>>>>,
        outcomes: Arc<Mutex<Vec<Outcome>>>,
        handshakes: Arc<AtomicUsize>,
    }

    impl CallObserver for Recorder {
        fn on_call(&self, record: &crate::CallRecord<'_>) {
            let mut calls = self.calls.lock().expect("recorder lock");
            calls.push((record.source.to_owned(), record.tool));
            let caller = record.caller.get::<Identity>().cloned();
            self.callers.lock().expect("callers lock").push(caller);
            self.outcomes.lock().expect("outcomes lock").push(record.outcome);
        }

        fn on_initialized(&self) {
            self.handshakes.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn info() -> Implementation {
        Implementation::new("dbmcp", "1.2.3").with_description("SQL databases")
    }

    #[tokio::test]
    async fn one_mount_advertises_its_instructions_and_the_server_info() {
        let server = Server::new(info(), (), vec![Mount::new(source_id("default"), Fixture::default())]);

        let config = initialized(&server, request()).await;

        assert_eq!(config.instructions.as_deref(), Some(INSTRUCTIONS));
        assert_eq!(config.server_info, info());
        assert!(config.capabilities.tools.is_some(), "tools capability");
    }

    #[tokio::test]
    async fn two_mounts_merge_their_instructions_with_one_line_per_source() {
        let server = Server::new(
            info(),
            (),
            vec![
                Mount::new(source_id("sales"), Fixture::new(true, true, true)),
                Mount::new(source_id("crm"), Fixture::new(false, false, false)),
                Mount::new(source_id("ops"), Fixture::new(false, true, false)),
            ],
        );

        let config = initialized(&server, request()).await;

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

    #[tokio::test]
    async fn merged_instructions_leave_out_modes_no_source_has() {
        let server = Server::new(
            info(),
            (),
            vec![
                Mount::new(source_id("app"), Fixture::new(false, true, false)),
                Mount::new(source_id("reports"), Fixture::new(false, true, false)),
            ],
        );

        let config = initialized(&server, request()).await;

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
        let server = Server::new(info(), (), vec![Mount::new(source_id("default"), Fixture::default())]);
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
        let server = Server::new(info(), (), vec![Mount::new(source_id("default"), Fixture::default())]);
        let (context, _running) = request();

        let error = server
            .call_tool(named("default_echo", "hi"), context)
            .await
            .expect_err("not routed");

        assert_eq!(error, ErrorData::invalid_params("tool not found", None));
        assert!(server.get_tool("default_echo").is_none());
    }

    #[tokio::test]
    async fn two_mounts_name_title_and_describe_each_tool_by_its_source() {
        let server = Server::new(
            info(),
            (),
            vec![
                Mount::new(source_id("sales"), Fixture::default()),
                Mount::new(source_id("crm"), Fixture::default()),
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
                Mount::new(source_id("sales"), Fixture::default()),
                Mount::new(source_id("crm"), Fixture::default()),
            ],
        );
        let (context, _running) = request();

        let called = server
            .call_tool(named("crm_echo", "hi"), context.clone())
            .await
            .expect("routes");
        for name in ["echo", "nope_echo", "crm_nope", "crm"] {
            let error = server
                .call_tool(named(name, "hi"), context.clone())
                .await
                .expect_err(name);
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
            Mount::new(source_id("sales"), Fixture::default()),
            Mount::new(source_id("sales"), Fixture::default()),
        ];
        let _ = Server::new(info(), (), mounts);
    }

    #[tokio::test]
    async fn a_server_without_sources_offers_nothing_and_is_not_ready() {
        let server = Server::new(info(), (), Vec::new());

        assert_eq!(names(&server).await, Vec::<String>::new());
        assert_eq!(initialized(&server, request()).await.instructions, None);
        for name in ["read", "sales_read"] {
            assert_eq!(unknown(&server, name).await, "tool not found", "{name}");
        }
        assert!(!server.ping().await);
        server.shutdown().await;
    }

    async fn unknown(server: &Server, name: &str) -> String {
        let (context, _running) = request();
        let error = server
            .call_tool(named(name, "hi"), context)
            .await
            .expect_err("no such tool");
        error.message.into_owned()
    }

    async fn failure(server: &Server, name: &str) -> String {
        let (context, _running) = request();
        refused(server.call_tool(named(name, "hi"), context).await.expect("routes"))
    }

    #[tokio::test]
    async fn a_broken_source_beside_another_lists_nothing_and_says_that_it_is_not_serving() {
        let recorder = Recorder::default();
        let mounts = vec![
            Mount::new(source_id("sales"), Fixture::default()),
            Mount::broken(source_id("crm")),
        ];
        let server = Server::new(info(), recorder.clone(), mounts);
        let tools = TOOLS;

        assert_eq!(names(&server).await, ["sales_echo"]);
        let instructions = initialized(&server, request())
            .await
            .instructions
            .expect("instructions");
        assert!(instructions.contains("- `sales`: Echo DB"), "{instructions}");
        assert!(!instructions.contains("crm"), "{instructions}");
        for tool in tools {
            let message = failure(&server, &format!("crm_{tool}")).await;
            assert!(message.contains(NOT_SERVING), "{message}");
            assert!(message.contains("<untrusted-data-"), "{message}");
        }
        for name in ["read", "crm_echo", "crm_", "crm", "sales_read"] {
            assert_eq!(unknown(&server, name).await, "tool not found", "{name}");
        }
        assert!(server.ping().await, "the other source answers");
        assert_eq!(
            *recorder.calls.lock().expect("recorder lock"),
            tools.map(|tool| ("crm".to_owned(), tool))
        );
        assert_eq!(
            *recorder.outcomes.lock().expect("outcomes lock"),
            [Outcome::Connection; 4]
        );
    }

    #[tokio::test]
    async fn a_broken_source_drops_its_error_context() {
        let mount = Mount::broken(source_id("crm"))
            .with_error_context(ErrorContext::new(|_| Some("SSH tunnel: secret".to_owned())));
        let server = Server::new(info(), (), vec![mount]);

        let message = failure(&server, "read").await;
        assert!(message.contains(NOT_SERVING), "{message}");
        assert!(!message.contains("secret"), "{message}");
    }

    #[tokio::test]
    async fn a_broken_source_alone_answers_to_bare_names() {
        let server = Server::new(info(), (), vec![Mount::broken(source_id("sales"))]);

        assert_eq!(names(&server).await, Vec::<String>::new());
        assert_eq!(initialized(&server, request()).await.instructions, None);
        let message = failure(&server, "read").await;
        assert!(message.contains(NOT_SERVING), "{message}");
        assert_eq!(unknown(&server, "sales_read").await, "tool not found");
        assert!(!server.ping().await);
    }

    /// Opens its fixture at the first call, after `failures` failed attempts.
    struct Opening {
        fixture: Arc<Fixture>,
        opened: tokio::sync::OnceCell<()>,
        attempts: Arc<AtomicUsize>,
        failures: usize,
        gate: Option<Arc<tokio::sync::Notify>>,
    }

    impl Opening {
        fn new(fixture: Fixture) -> Self {
            Self {
                fixture: Arc::new(fixture),
                opened: tokio::sync::OnceCell::new(),
                attempts: Arc::default(),
                failures: 0,
                gate: None,
            }
        }

        fn failing(failures: usize) -> Self {
            Self {
                failures,
                ..Self::new(Fixture::default())
            }
        }

        /// The mount and its count of open attempts.
        fn mount(self, id: &str) -> (Mount, Arc<AtomicUsize>) {
            let attempts = Arc::clone(&self.attempts);
            (Mount::late(source_id(id), Arc::new(self)), attempts)
        }
    }

    impl Provider for Opening {
        type Source = Fixture;

        fn mode(&self) -> Mode {
            self.fixture.mode
        }

        async fn open(&self) -> Result<Arc<Fixture>, Unopened> {
            let open = async || {
                let attempt = self.attempts.fetch_add(1, Ordering::SeqCst);
                if let Some(gate) = &self.gate {
                    gate.notified().await;
                }
                if attempt < self.failures {
                    return Err(Unopened);
                }
                Ok(())
            };
            self.opened.get_or_try_init(open).await?;
            Ok(Arc::clone(&self.fixture))
        }

        fn opened(&self) -> Option<Arc<Fixture>> {
            self.opened.get().map(|()| Arc::clone(&self.fixture))
        }

        async fn shutdown(&self) {
            if self.opened.initialized() {
                self.fixture.shutdown().await;
            }
        }
    }

    fn down() -> Fixture {
        Fixture {
            down: true,
            ..Fixture::default()
        }
    }

    /// Nothing else waits on its barrier: its ping never returns.
    fn silent() -> Fixture {
        Fixture {
            meet: Some(Arc::new(tokio::sync::Barrier::new(2))),
            ..Fixture::default()
        }
    }

    #[tokio::test]
    async fn a_late_source_is_listed_and_described_unopened_as_an_open_one() {
        let fixture = || Fixture::new(true, false, true);
        let (alone, first) = Opening::new(fixture()).mount("sales");
        let (beside, second) = Opening::new(fixture()).mount("sales");
        let pairs = [
            (vec![alone], vec![Mount::new(source_id("sales"), fixture())]),
            (
                vec![beside, Mount::new(source_id("crm"), fixture())],
                vec![
                    Mount::new(source_id("sales"), fixture()),
                    Mount::new(source_id("crm"), fixture()),
                ],
            ),
        ];

        for (late, open) in pairs {
            let (late, open) = (Server::new(info(), (), late), Server::new(info(), (), open));
            assert_eq!(late.current().tools(), open.current().tools());
            assert_eq!(
                initialized(&late, request()).await.instructions,
                initialized(&open, request()).await.instructions
            );
            assert!(late.get_tool(&names(&open).await[0]).is_some());
        }
        assert_eq!((first.load(Ordering::SeqCst), second.load(Ordering::SeqCst)), (0, 0));
    }

    #[tokio::test]
    async fn two_first_calls_at_once_open_a_late_source_once() {
        let gate = Arc::new(tokio::sync::Notify::new());
        let opening = Opening {
            gate: Some(Arc::clone(&gate)),
            ..Opening::new(Fixture::default())
        };
        let (mount, attempts) = opening.mount("sales");
        let server = Server::new(info(), (), vec![mount]);
        let (context, _running) = request();
        let calls = futures_util::future::join(
            server.call_tool(echo("one"), context.clone()),
            server.call_tool(echo("two"), context),
        );
        tokio::pin!(calls);
        assert!((&mut calls).now_or_never().is_none(), "both wait for the open");

        gate.notify_one();
        let (one, two) = tokio::time::timeout(Duration::from_secs(5), calls)
            .await
            .expect("both calls end");

        assert_eq!(
            echoed(one.expect("routes")),
            Some(serde_json::json!({ "echoed": "one" }))
        );
        assert_eq!(
            echoed(two.expect("routes")),
            Some(serde_json::json!({ "echoed": "two" }))
        );
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_failed_open_answers_a_fixed_text_and_the_next_call_tries_again() {
        let recorder = Recorder::default();
        let (mount, attempts) = Opening::failing(1).mount("sales");
        let mount = mount.with_error_context(ErrorContext::new(|_| Some("secret".to_owned())));
        let server = Server::new(info(), recorder.clone(), vec![mount]);

        let message = failure(&server, "echo").await;
        let (context, _running) = request();
        let called = server.call_tool(echo("hi"), context).await.expect("routes");

        assert!(message.contains(NOT_OPENED), "{message}");
        assert!(message.contains("<untrusted-data-"), "{message}");
        assert!(!message.contains("secret"), "{message}");
        assert_eq!(echoed(called), Some(serde_json::json!({ "echoed": "hi" })));
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert_eq!(
            *recorder.outcomes.lock().expect("outcomes lock"),
            [Outcome::Connection, Outcome::Ok]
        );
    }

    #[tokio::test]
    async fn a_hidden_call_opens_nothing() {
        let (mount, attempts) = Opening::new(Fixture::default()).mount("crm");
        let mounts = vec![mount, Mount::new(source_id("sales"), Fixture::default())];
        let server = Server::new(info(), (), mounts).guard("hiding", Hiding::default());

        assert_eq!(unknown(&server, "crm_echo").await, "tool not found");
        assert_eq!(unknown(&server, "crm_nope").await, "tool not found");
        assert_eq!(attempts.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn an_opened_late_source_redacts_its_errors() {
        let failing = Fixture {
            fails: true,
            ..Fixture::default()
        };
        let (mount, _) = Opening::new(failing).mount("sales");
        let mount = mount.with_error_context(ErrorContext::new(|_| Some("for jane@doe.com".to_owned())));
        let server = Server::new(info(), (), vec![mount]);
        let (context, _running) = request();

        let called = server.call_tool(echo("no jane@doe.com"), context).await;

        let message = refused(called.expect("routes"));
        assert!(
            message.contains("no <EMAIL_ADDRESS> (for <EMAIL_ADDRESS>)"),
            "{message}"
        );
    }

    #[tokio::test]
    async fn a_kept_late_source_is_renamed_and_stays_open() {
        let closed = Arc::default();
        let (mount, attempts) = Opening::new(watched(&closed)).mount("default");
        let server = Server::new(info(), (), vec![mount]);
        let (context, _running) = request();
        let _ = server.call_tool(echo("hi"), context.clone()).await.expect("opens");

        grow(&server).await;
        let called = server.call_tool(named("default_echo", "hi"), context).await;

        assert_eq!(
            echoed(called.expect("routes")),
            Some(serde_json::json!({ "echoed": "hi" }))
        );
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert!(!closed.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn a_replaced_late_source_closes_after_the_call_that_opens_it() {
        let gate = Arc::new(tokio::sync::Notify::new());
        let closed = Arc::default();
        let opening = Opening {
            gate: Some(Arc::clone(&gate)),
            ..Opening::new(watched(&closed))
        };
        let (mount, _) = opening.mount("sales");
        let server = Server::new(info(), (), vec![mount]);
        let (context, _running) = request();
        let mut call = Box::pin(server.call_tool(echo("hi"), context));
        assert!((&mut call).now_or_never().is_none(), "the call waits for the open");

        let mut close = Box::pin(server.remount(Vec::new()).expect("empties").close());
        assert!((&mut close).now_or_never().is_none(), "the close waits for the call");
        gate.notify_one();
        let called = call.await.expect("routes");
        close.await;

        assert_eq!(echoed(called), Some(serde_json::json!({ "echoed": "hi" })));
        assert!(closed.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn ping_opens_no_late_source_while_an_open_one_answers() {
        let (mount, attempts) = Opening::new(Fixture::default()).mount("sales");
        let server = Server::new(
            info(),
            (),
            vec![mount, Mount::new(source_id("crm"), Fixture::default())],
        );

        assert!(server.ping().await);
        assert_eq!(attempts.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn ping_opens_late_sources_in_order_until_one_answers() {
        let (failing, _) = Opening::failing(usize::MAX).mount("failing");
        let (dead, _) = Opening::new(down()).mount("dead");
        let (stalled, _) = Opening::new(silent()).mount("silent");
        let (up, opened) = Opening::new(Fixture::default()).mount("up");
        let (unasked, untouched) = Opening::new(Fixture::default()).mount("unasked");
        let server = Server::new(info(), (), vec![failing, dead, stalled, up, unasked]);
        let start = tokio::time::Instant::now();

        assert!(server.ping().await);

        assert!(
            (OPEN_NEXT_AFTER..OPEN_NEXT_AFTER * 2).contains(&start.elapsed()),
            "only the silent source is waited for: {:?}",
            start.elapsed()
        );
        assert_eq!(opened.load(Ordering::SeqCst), 1);
        assert_eq!(untouched.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn ping_moves_past_an_open_source_that_never_answers() {
        let (up, _) = Opening::new(Fixture::default()).mount("up");
        let server = Server::new(info(), (), vec![Mount::new(source_id("silent"), silent()), up]);

        let answered = tokio::time::timeout(Duration::from_secs(1), server.ping()).await;
        assert_eq!(answered, Ok(true));
    }

    #[tokio::test]
    async fn ping_fails_once_every_late_source_was_tried() {
        let (dead, first) = Opening::new(down()).mount("dead");
        let (failing, second) = Opening::failing(usize::MAX).mount("failing");
        let server = Server::new(info(), (), vec![dead, failing, Mount::broken(source_id("crm"))]);

        assert!(!server.ping().await);
        assert_eq!((first.load(Ordering::SeqCst), second.load(Ordering::SeqCst)), (1, 1));
    }

    #[tokio::test]
    async fn ping_and_shutdown_reach_the_mounted_source() {
        let closed = Arc::new(AtomicBool::new(false));
        let up = Server::new(info(), (), vec![Mount::new(source_id("default"), Fixture::default())]);
        let down = Fixture {
            down: true,
            closed: Arc::clone(&closed),
            ..Fixture::default()
        };
        let down = Server::new(info(), (), vec![Mount::new(source_id("default"), down)]);

        assert!(up.ping().await, "an answering source");
        assert!(!down.ping().await, "a source that does not answer");
        down.shutdown().await;
        assert!(closed.load(Ordering::SeqCst), "pools closed");
    }

    #[tokio::test]
    async fn a_mount_pings_its_source_before_it_is_served() {
        assert!(
            Mount::new(source_id("default"), Fixture::default()).ping().await,
            "an answering source"
        );
        assert!(
            !Mount::new(source_id("default"), down()).ping().await,
            "a source that does not answer"
        );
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
                Mount::new(source_id("sales"), waiting(false, Arc::default())),
                Mount::new(source_id("crm"), waiting(true, Arc::clone(&closed))),
            ],
        );
        let at_once = std::time::Duration::from_secs(5);

        let answered = tokio::time::timeout(at_once, server.ping()).await;
        assert_eq!(answered, Ok(true), "one source down, another answers: ready");
        tokio::time::timeout(at_once, server.shutdown())
            .await
            .expect("pools close at once");
        assert!(closed.load(Ordering::SeqCst), "every mount closed");
    }

    #[tokio::test(start_paused = true)]
    async fn ping_is_ready_without_waiting_for_a_source_that_never_answers() {
        let server = Server::new(
            info(),
            (),
            vec![
                Mount::new(source_id("sales"), silent()),
                Mount::new(source_id("crm"), Fixture::default()),
            ],
        );

        let answered = tokio::time::timeout(std::time::Duration::from_secs(1), server.ping()).await;
        assert_eq!(answered, Ok(true), "the answering source decides at once");
    }

    #[tokio::test]
    async fn ping_runs_one_ping_per_source_and_lets_it_finish() {
        let meet = Arc::new(tokio::sync::Barrier::new(2));
        let slower = Fixture {
            meet: Some(Arc::clone(&meet)),
            ..Fixture::default()
        };
        let server = Server::new(
            info(),
            (),
            vec![
                Mount::new(source_id("sales"), Fixture::default()),
                Mount::new(source_id("crm"), slower),
            ],
        );

        assert!(server.ping().await, "the answering source decides");
        assert!(server.ping().await, "the answering source decides again");
        // A second ping of `crm` would meet the first at the barrier, and this wait would never end.
        tokio::time::timeout(std::time::Duration::from_secs(5), meet.wait())
            .await
            .expect("the one slower ping still runs");
    }

    #[tokio::test]
    async fn ping_is_not_ready_when_no_source_answers() {
        let server = Server::new(
            info(),
            (),
            vec![
                Mount::new(source_id("sales"), down()),
                Mount::new(source_id("crm"), down()),
            ],
        );

        assert!(!server.ping().await, "every source down: not ready");
    }

    #[tokio::test]
    async fn the_observer_sees_each_call_with_its_source_and_each_handshake() {
        let recorder = Recorder::default();
        let server = Server::new(
            info(),
            recorder.clone(),
            vec![Mount::new(source_id("default"), Fixture::default())],
        );
        let (context, _running) = request();

        let _ = server.call_tool(echo("hi"), context).await.expect("routes");
        let (io, mut client) = tokio::io::duplex(256);
        let running = serve_directly::<RoleServer, _, _, _, _>(server, io, None);
        client
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
            .await
            .expect("notification sent");
        eventually(|| recorder.handshakes.load(Ordering::SeqCst) > 0).await;
        running.cancel().await.expect("server stops");

        assert_eq!(
            *recorder.calls.lock().expect("recorder lock"),
            [("default".to_owned(), "echo")]
        );
        assert_eq!(recorder.handshakes.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_panicking_tool_answers_a_value_free_error_and_is_observed() {
        let recorder = Recorder::default();
        let panicking = Fixture {
            panics: true,
            ..Fixture::default()
        };
        let server = Server::new(
            info(),
            recorder.clone(),
            vec![Mount::new(source_id("default"), panicking)],
        );
        let (context, _running) = request();

        let called = server
            .call_tool(echo("jane@doe.com"), context)
            .await
            .expect("an answer");

        let reply = refused(called);
        assert!(reply.contains(PANICKED), "{reply}");
        assert!(!reply.contains("jane@doe.com"), "{reply}");
        assert_eq!(
            *recorder.calls.lock().expect("recorder lock"),
            [("default".to_owned(), "echo")]
        );
    }

    #[tokio::test]
    async fn the_observer_sees_the_caller_an_http_layer_inserted() {
        let recorder = Recorder::default();
        let server = Server::new(
            info(),
            recorder.clone(),
            vec![Mount::new(source_id("default"), Fixture::default())],
        );
        let (over_http, _running) = as_caller("jane");
        let (over_stdio, _running) = request();

        server.call_tool(echo("hi"), over_http).await.expect("routes");
        server.call_tool(echo("hi"), over_stdio).await.expect("routes");

        assert_eq!(
            *recorder.callers.lock().expect("callers lock"),
            [Some(Identity("jane")), None]
        );
    }

    #[derive(Clone, Default)]
    struct Gate(Arc<Mutex<Vec<Asked>>>);

    type Asked = (String, &'static str, Option<Identity>);

    impl CallObserver for Gate {
        fn before<'a>(&'a self, call: &'a crate::Call<'a>) -> crate::Before<'a> {
            let caller = call.caller.get::<Identity>().cloned();
            let passed = match caller {
                Some(Identity("jane")) => Ok(()),
                _ => Err(crate::Refusal::new("not granted")),
            };
            let seen = (call.source.to_owned(), call.tool, caller);
            self.0.lock().expect("gate lock").push(seen);
            Box::pin(std::future::ready(passed))
        }

        fn on_call(&self, _: &crate::CallRecord<'_>) {}
    }

    fn as_caller(name: &'static str) -> (RequestContext<RoleServer>, RunningService<RoleServer, Bare>) {
        let (mut context, running) = request();
        let (mut parts, ()) = http::Request::new(()).into_parts();
        parts.extensions.insert(Identity(name));
        context.extensions.insert(parts);
        (context, running)
    }

    #[tokio::test]
    async fn before_sees_the_routed_source_and_the_caller_and_may_refuse() {
        let gate = Gate::default();
        let server = Server::new(
            info(),
            gate.clone(),
            vec![
                Mount::new(source_id("sales"), Fixture::default()),
                Mount::new(source_id("crm"), Fixture::default()),
            ],
        );

        let (jane, _running) = as_caller("jane");
        let (bob, _running) = as_caller("bob");

        let granted = server.call_tool(named("crm_echo", "hi"), jane).await.expect("routes");
        let bobs = server.call_tool(named("sales_echo", "hi"), bob).await.expect("routes");

        assert_eq!(echoed(granted), Some(serde_json::json!({ "echoed": "hi" })));
        assert!(refused(bobs).contains("not granted"));
        assert_eq!(
            *gate.0.lock().expect("gate lock"),
            [
                ("crm".to_owned(), "echo", Some(Identity("jane"))),
                ("sales".to_owned(), "echo", Some(Identity("bob"))),
            ]
        );
    }

    const NO_ROLE: crate::Refusal = crate::Refusal::new("no role grants it");
    const DENIED: Verdict = Verdict::deny(NO_ROLE);

    #[derive(Clone, Default)]
    struct Ids(Arc<Mutex<Vec<Option<crate::CallId>>>>);

    impl CallGuard for Ids {
        fn check<'a>(&'a self, call: &'a crate::Call<'a>) -> crate::Check<'a> {
            self.0.lock().expect("ids lock").push(call.id);
            Box::pin(std::future::ready(Verdict::allow()))
        }
    }

    #[tokio::test]
    async fn a_guard_asked_for_a_listing_or_the_instructions_sees_no_call_id() {
        let ids = Ids::default();
        let server = one().guard("ids", ids.clone());

        listed(&server, request()).await;
        initialized(&server, request()).await;

        assert_eq!(*ids.0.lock().expect("ids lock"), [None, None]);
    }

    type Hooked = (&'static str, Option<String>);

    /// Guard and observer keeping the statement each hook sees.
    #[derive(Clone, Default)]
    struct Statements(Arc<Mutex<Vec<Hooked>>>);

    impl Statements {
        fn push(&self, hook: &'static str, statement: Option<crate::Statement<'_>>) {
            let text = statement.map(|statement| statement.as_str().to_owned());
            self.0.lock().expect("statements lock").push((hook, text));
        }

        fn take(&self) -> Vec<Hooked> {
            std::mem::take(&mut *self.0.lock().expect("statements lock"))
        }

        /// A server with one [`Trio`], hooked by `self` alone.
        fn server(&self) -> Server {
            Server::new(info(), self.clone(), vec![Mount::new(source_id("default"), Trio)])
                .guard("statements", self.clone())
        }
    }

    impl CallGuard for Statements {
        fn check<'a>(&'a self, call: &'a crate::Call<'a>) -> crate::Check<'a> {
            self.push("check", call.statement);
            Box::pin(std::future::ready(Verdict::allow()))
        }
    }

    impl CallObserver for Statements {
        fn before<'a>(&'a self, call: &'a crate::Call<'a>) -> crate::Before<'a> {
            self.push("before", call.statement);
            Box::pin(std::future::ready(Ok(())))
        }

        fn on_call(&self, record: &crate::CallRecord<'_>) {
            self.push("on_call", record.statement);
        }
    }

    #[tokio::test]
    async fn every_hook_sees_the_statement_the_tool_gets_even_for_a_repeated_key() {
        let statements = Statements::default();
        let (mut wire, _session) = Wire::serve(statements.server());
        wire.initialize().await;
        statements.take();

        for (arguments, got) in [
            (r#"{"query":" SELECT\n1; "}"#, " SELECT\n1; "),
            (r#"{"query":"SELECT 1","query":"SELECT 2"}"#, "SELECT 2"),
        ] {
            let call = format!(
                r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"read","arguments":{arguments}}}}}"#
            );
            wire.writer
                .write_all(format!("{call}\n").as_bytes())
                .await
                .expect("message sent");
            let answer = wire.next().await;

            assert_eq!(answer["result"]["structuredContent"]["echoed"], got, "{answer}");
            assert_eq!(
                statements.take(),
                ["check", "before", "on_call"].map(|hook| (hook, Some(got.to_owned())))
            );
        }
    }

    #[tokio::test]
    async fn no_hook_sees_a_statement_without_a_query_string_the_tool_takes() {
        let statements = Statements::default();
        let server = statements.server();

        for (tool, arguments) in [
            ("echo", serde_json::json!({ "text": "hi", "query": "SELECT 1" })),
            ("read", serde_json::json!({})),
            ("read", serde_json::json!({ "query": 1 })),
        ] {
            let (context, _running) = request();
            let arguments = arguments.as_object().expect("object").clone();
            let call = CallToolRequestParams::new(tool).with_arguments(arguments);
            server.call_tool(call, context).await.expect("routes");

            assert_eq!(
                statements.take(),
                ["check", "before", "on_call"].map(|hook| (hook, None))
            );
        }

        listed(&server, request()).await;
        assert_eq!(statements.take(), vec![("check", None); 3]);
    }

    struct Waiting(Arc<tokio::sync::Notify>);

    impl CallGuard for Waiting {
        fn check<'a>(&'a self, _: &'a crate::Call<'a>) -> crate::Check<'a> {
            Box::pin(async {
                self.0.notified().await;
                Verdict::allow()
            })
        }
    }

    #[tokio::test]
    async fn a_remount_during_the_check_does_not_move_the_call_to_the_new_source() {
        let allow = Arc::new(tokio::sync::Notify::new());
        let server = Server::new(info(), (), vec![Mount::new(source_id("default"), Fixture::default())])
            .guard("waiting", Waiting(Arc::clone(&allow)));
        let unchecked = Fixture {
            panics: true,
            ..Fixture::default()
        };
        let (context, _running) = request();

        let mut call = std::pin::pin!(server.call_tool(echo("hi"), context));
        assert!(call.as_mut().now_or_never().is_none(), "the check waits");
        let _removed = server
            .remount(vec![Slot::Mount(Mount::new(source_id("default"), unchecked))])
            .expect("remounts");
        allow.notify_one();

        let called = call.await.expect("routes");
        assert_eq!(echoed(called), Some(serde_json::json!({ "echoed": "hi" })));
    }

    /// Guard allowing each named caller its `(source, tool)` pairs; panics on source `broken`.
    struct Grants(&'static [(&'static str, &'static str, &'static str)]);

    impl CallGuard for Grants {
        fn check<'a>(&'a self, call: &'a crate::Call<'a>) -> crate::Check<'a> {
            assert_ne!(call.source, "broken");
            let caller = call.caller.get::<Identity>().map_or("", |identity| identity.0);
            let granted = self.0.contains(&(caller, call.source, call.tool));
            Box::pin(std::future::ready(if granted { Verdict::allow() } else { DENIED }))
        }
    }

    fn granting(grants: &'static [(&'static str, &'static str, &'static str)]) -> (Server, Recorder) {
        let recorder = Recorder::default();
        let mounts = ["sales", "crm", "broken"].map(|id| Mount::new(source_id(id), Trio));
        let server = Server::new(info(), recorder.clone(), mounts.into()).guard("grants", Grants(grants));
        (server, recorder)
    }

    async fn names_for(server: &Server, name: &'static str) -> Vec<String> {
        listed(server, as_caller(name)).await
    }

    #[tokio::test]
    async fn each_caller_lists_only_the_tools_a_guard_lets_them_call() {
        let (server, recorder) = granting(&[
            ("jane", "sales", "echo"),
            ("jane", "crm", "hush"),
            ("bob", "crm", "echo"),
            ("bob", "crm", "hush"),
        ]);

        assert_eq!(names_for(&server, "jane").await, ["sales_echo", "crm_hush"]);
        assert_eq!(names_for(&server, "bob").await, ["crm_echo", "crm_hush"]);
        assert_eq!(names_for(&server, "eve").await, Vec::<String>::new());
        assert_eq!(names(&server).await, Vec::<String>::new(), "no caller, as over stdio");
        assert!(
            recorder.calls.lock().expect("recorder lock").is_empty(),
            "a listing is no call"
        );
    }

    #[tokio::test]
    async fn the_instructions_name_only_sources_the_caller_may_call() {
        let (server, _) = granting(&[
            ("jane", "crm", "hush"),
            ("bob", "sales", "echo"),
            ("bob", "crm", "echo"),
            ("bob", "crm", "hush"),
        ]);

        let janes = initialized(&server, as_caller("jane")).await.instructions;
        let bobs = initialized(&server, as_caller("bob")).await.instructions;
        let eves = initialized(&server, as_caller("eve")).await.instructions;

        let janes = janes.expect("jane may call crm");
        assert!(janes.contains("`crm_read` runs `read` on `crm`"), "{janes}");
        assert!(
            janes.ends_with("Sources:\n- `crm`: Echo DB database, read-only."),
            "{janes}"
        );
        assert!(!janes.contains("sales") && !janes.contains("broken"), "{janes}");
        let bobs = bobs.expect("bob may call both");
        assert_eq!(bobs.matches("\n- `").count(), 2, "one line per source: {bobs}");
        assert_eq!(eves, None);
    }

    #[tokio::test]
    async fn discover_reads_the_same_instructions_as_initialize_and_forbids_shared_caching() {
        let (server, _) = granting(&[("jane", "crm", "echo")]);
        let (jane, _running) = as_caller("jane");
        let (eve, _running) = as_caller("eve");

        let janes = server.discover(jane).await.expect("discovers");
        let eves = server.discover(eve).await.expect("discovers");

        assert_eq!(
            janes.instructions,
            initialized(&server, as_caller("jane")).await.instructions
        );
        assert_eq!(janes.server_info(), Some(info()));
        assert_eq!((janes.ttl_ms, janes.cache_scope), (0, CacheScope::Private));
        assert_eq!(eves.instructions, None);
        assert_eq!(server.get_info().instructions, None, "no caller to describe for");
    }

    #[tokio::test]
    async fn a_single_source_keeps_its_own_instructions_while_any_tool_is_allowed() {
        let server = Server::new(info(), (), vec![Mount::new(source_id("default"), Trio)])
            .guard("grants", Grants(&[("jane", "default", "hush")]));

        assert_eq!(names_for(&server, "jane").await, ["hush"]);
        let janes = initialized(&server, as_caller("jane")).await.instructions;
        assert_eq!(janes.as_deref(), Some(INSTRUCTIONS));
        assert_eq!(names_for(&server, "eve").await, Vec::<String>::new());
        assert_eq!(initialized(&server, as_caller("eve")).await.instructions, None);
    }

    /// Guard granting caller `jane` every tool; counts its scopes and checks.
    #[derive(Clone, Default)]
    struct PerCaller {
        scopes: Arc<AtomicUsize>,
        checks: Arc<AtomicUsize>,
    }

    struct Granted(bool);

    impl crate::Decide for Granted {
        fn check(&self, _: &crate::Call<'_>) -> Verdict {
            if self.0 { Verdict::allow() } else { DENIED }
        }
    }

    impl CallGuard for PerCaller {
        fn check<'a>(&'a self, _: &'a crate::Call<'a>) -> crate::Check<'a> {
            self.checks.fetch_add(1, Ordering::SeqCst);
            Box::pin(std::future::ready(Verdict::allow()))
        }

        fn scope<'a>(&'a self, scope: &'a crate::Scope<'a>) -> Option<crate::Scoped<'a>> {
            self.scopes.fetch_add(1, Ordering::SeqCst);
            let jane = scope.caller.get::<Identity>() == Some(&Identity("jane"));
            Some(Box::pin(std::future::ready(
                Box::new(Granted(jane)) as Box<dyn crate::Decide>
            )))
        }
    }

    #[tokio::test]
    async fn a_scoped_guard_is_asked_once_per_listing_and_per_handshake() {
        let guard = PerCaller::default();
        let mounts = ["sales", "crm", "hr"].map(|id| Mount::new(source_id(id), Trio));
        let server = Server::new(info(), (), mounts.into()).guard("per-caller", guard.clone());

        assert_eq!(names_for(&server, "jane").await.len(), 9);
        assert_eq!(names_for(&server, "eve").await, Vec::<String>::new());
        let janes = initialized(&server, as_caller("jane")).await.instructions;

        assert!(janes.is_some_and(|janes| janes.contains("- `hr`")));
        assert_eq!(guard.scopes.load(Ordering::SeqCst), 3);
        assert_eq!(guard.checks.load(Ordering::SeqCst), 0, "a listing asks no tool alone");
    }

    #[tokio::test(start_paused = true)]
    async fn a_guard_that_never_answers_hides_its_tools_and_does_not_block_the_handshake() {
        let server = one().guard("waiting", Waiting(Arc::default()));

        assert_eq!(initialized(&server, request()).await.instructions, None);
        assert_eq!(names(&server).await, Vec::<String>::new());
    }

    /// Guard hiding source `crm`; counts its checks.
    #[derive(Clone, Default)]
    struct Hiding(Arc<AtomicUsize>);

    impl CallGuard for Hiding {
        fn check<'a>(&'a self, call: &'a crate::Call<'a>) -> crate::Check<'a> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(std::future::ready(if call.source == "crm" {
                Verdict::hide()
            } else {
                Verdict::allow()
            }))
        }
    }

    #[tokio::test]
    async fn a_hidden_source_answers_as_one_that_is_not_mounted() {
        let serve = |ids: &[&str]| {
            let mounts = ids
                .iter()
                .map(|id| Mount::new(source_id(id), Fixture::default()))
                .collect();
            Wire::serve(Server::new(info(), (), mounts).guard("hiding", Hiding::default()))
        };
        let (mut hiding, _hiding) = serve(&["sales", "crm", "hr"]);
        let (mut without, _without) = serve(&["sales", "hr"]);

        assert_eq!(hiding.initialize().await, without.initialize().await);

        let list = serde_json::json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" });
        hiding.send(list.clone()).await;
        without.send(list).await;
        let listed = hiding.next().await;
        assert_eq!(listed["result"]["tools"].as_array().map(Vec::len), Some(2), "{listed}");
        assert_eq!(listed, without.next().await);

        let call = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "crm_echo", "arguments": { "text": "hi" } },
        });
        without.send(call.clone()).await;
        let unknown = without.next().await;
        assert_eq!(unknown["error"]["message"], "tool not found", "{unknown}");
        hiding.send(call).await;
        assert_eq!(hiding.next().await, unknown);
    }

    #[tokio::test]
    async fn a_hidden_broken_source_answers_as_one_that_is_not_mounted() {
        let mounts = vec![
            Mount::new(source_id("sales"), Fixture::default()),
            Mount::broken(source_id("crm")),
        ];
        let server = Server::new(info(), (), mounts).guard("hiding", Hiding::default());

        assert_eq!(unknown(&server, "crm_read").await, "tool not found");
    }

    #[tokio::test]
    async fn a_guarded_server_gives_rmcp_no_tool_definition() {
        assert!(one().guard("hiding", Hiding::default()).get_tool("echo").is_none());
    }

    type Told = (&'static str, crate::Facts);

    #[derive(Clone, Default)]
    struct FactLog(Arc<Mutex<Vec<Told>>>);

    impl FactLog {
        fn push(&self, hook: &'static str, facts: Option<&crate::Facts>) {
            let facts = facts.expect("a routed call has facts").clone();
            self.0.lock().expect("facts lock").push((hook, facts));
        }

        fn take(&self) -> Vec<Told> {
            std::mem::take(&mut *self.0.lock().expect("facts lock"))
        }
    }

    impl CallGuard for FactLog {
        fn check<'a>(&'a self, call: &'a crate::Call<'a>) -> crate::Check<'a> {
            self.push("check", call.facts);
            let hr = call
                .facts
                .is_some_and(|facts| facts.labels.get("team").is_some_and(|team| team == "hr"));
            Box::pin(std::future::ready(if hr { DENIED } else { Verdict::allow() }))
        }
    }

    impl CallObserver for FactLog {
        fn before<'a>(&'a self, call: &'a crate::Call<'a>) -> crate::Before<'a> {
            self.push("before", call.facts);
            Box::pin(std::future::ready(Ok(())))
        }

        fn on_call(&self, record: &crate::CallRecord<'_>) {
            self.push("on_call", record.facts);
        }
    }

    fn facts(key: &str, backend: Option<&'static str>, team: &str) -> crate::Facts {
        crate::Facts {
            key: key.to_owned(),
            backend,
            labels: [("team".to_owned(), team.to_owned())].into(),
        }
    }

    #[tokio::test]
    async fn every_hook_sees_the_facts_of_the_source_that_answers() {
        let log = FactLog::default();
        let sales = facts("7", Some("postgres"), "sales");
        let broken = facts("8", None, "sales");
        let mounts = vec![
            Mount::new(source_id("sales"), Fixture::default()).with_facts(sales.clone()),
            Mount::broken(source_id("crm")).with_facts(broken.clone()),
            Mount::new(source_id("bare"), Fixture::default()),
        ];
        let server = Server::new(info(), log.clone(), mounts).guard("facts", log.clone());
        let bare = crate::Facts {
            key: "bare".to_owned(),
            ..crate::Facts::default()
        };

        for (tool, expected) in [("sales_echo", &sales), ("crm_read", &broken), ("bare_echo", &bare)] {
            let (context, _running) = request();
            server.call_tool(named(tool, "hi"), context).await.expect("routes");
            let hooks = ["check", "before", "on_call"].map(|hook| (hook, expected.clone()));
            assert_eq!(log.take(), hooks, "{tool}");
        }

        listed(&server, request()).await;
        assert_eq!(log.take(), [("check", sales), ("check", bare)]);
    }

    #[tokio::test]
    async fn a_guard_that_reads_labels_follows_a_relabelled_source() {
        let log = FactLog::default();
        let mount = |team| Mount::new(source_id("default"), Fixture::default()).with_facts(facts("7", None, team));
        let server = Server::new(info(), (), vec![mount("sales")]).guard("facts", log);

        assert_eq!(names(&server).await, ["echo"]);
        server
            .remount(vec![Slot::Mount(mount("hr"))])
            .expect("remounts")
            .close()
            .await;
        assert_eq!(names(&server).await, Vec::<String>::new());
    }

    fn watch_tools(
        server: &Server,
        stop: &CancellationToken,
    ) -> (tokio::sync::mpsc::UnboundedReceiver<()>, tokio::task::JoinHandle<()>) {
        let (notices, told) = tokio::sync::mpsc::unbounded_channel();
        let watcher = server.watcher(Caller::default());
        let stop = stop.clone();
        let watching = tokio::spawn(async move {
            let notify = move || {
                notices.send(()).expect("receiver open");
                std::future::ready(ControlFlow::Continue(()))
            };
            watcher.run(&stop, notify).await;
        });
        (told, watching)
    }

    #[tokio::test]
    async fn a_subscriber_is_told_only_when_the_tools_it_may_call_change() {
        let hiding = Hiding::default();
        let asked = || hiding.0.load(Ordering::SeqCst);
        let mounts = ["sales", "hr", "crm"].map(|id| Mount::new(source_id(id), Fixture::default()));
        let server = Server::new(info(), (), mounts.into())
            .guard("hiding", hiding.clone())
            .enable_tool_list_changed();
        let stop = CancellationToken::new();
        let (mut told, watching) = watch_tools(&server, &stop);
        eventually(|| asked() > 0).await;
        let remount = |slots: &[&str]| server.remount(slots.iter().map(|id| Slot::Keep(source_id(id))).collect());

        let before = asked();
        remount(&["sales", "hr"]).expect("drops crm").close().await;
        eventually(|| asked() > before).await;
        let hidden = told.try_recv();
        remount(&["hr", "sales"]).expect("reorders").close().await;
        let visible = told.recv().await;

        assert!(hidden.is_err(), "a hidden source changed: not told");
        assert_eq!(visible, Some(()), "its tools changed: told");
        stop.cancel();
        watching.await.expect("watcher ends");
    }

    #[tokio::test]
    async fn a_subscriber_is_told_when_a_source_breaks_or_recovers_unless_it_is_hidden() {
        let ids = ["sales", "hr", "crm"];
        let hiding = Hiding::default();
        let asked = || hiding.0.load(Ordering::SeqCst);
        let server = Server::new(
            info(),
            (),
            ids.map(|id| Mount::new(source_id(id), Fixture::default())).into(),
        )
        .guard("hiding", hiding.clone())
        .enable_tool_list_changed();
        let stop = CancellationToken::new();
        let (mut told, watching) = watch_tools(&server, &stop);
        eventually(|| asked() > 0).await;

        for (id, expected) in [("crm", false), ("hr", true)] {
            for broken in [true, false] {
                let slots = ids.map(|other| match other == id {
                    true if broken => Slot::Mount(Mount::broken(source_id(id))),
                    true => Slot::Mount(Mount::new(source_id(id), Fixture::default())),
                    false => Slot::Keep(source_id(other)),
                });
                let before = asked();
                server.remount(slots.into()).expect("remounts").close().await;
                eventually(|| asked() > before).await;
                for _ in 0..10 {
                    tokio::task::yield_now().await;
                }
                assert_eq!(told.try_recv().is_ok(), expected, "{id}, broken: {broken}");
                assert!(told.try_recv().is_err(), "one notice at most");
            }
        }
        stop.cancel();
        watching.await.expect("watcher ends");
    }

    #[tokio::test]
    async fn a_subscriber_is_told_when_a_guard_hides_a_relabelled_source() {
        let mount = |team| Mount::new(source_id("default"), Fixture::default()).with_facts(facts("7", None, team));
        let log = FactLog::default();
        let server = Server::new(info(), (), vec![mount("sales")])
            .guard("facts", log.clone())
            .enable_tool_list_changed();
        let stop = CancellationToken::new();
        let (mut told, watching) = watch_tools(&server, &stop);
        eventually(|| !log.take().is_empty()).await;

        let removed = server.remount(vec![Slot::Mount(mount("hr"))]).expect("remounts");
        let notice = tokio::time::timeout(Duration::from_secs(5), told.recv()).await;

        assert_eq!(notice, Ok(Some(())));
        removed.close().await;
        stop.cancel();
        watching.await.expect("watcher ends");
    }

    struct Versioned;

    impl CallGuard for Versioned {
        fn check<'a>(&'a self, call: &'a crate::Call<'a>) -> crate::Check<'a> {
            let verdict = call.protocol.map_or(DENIED, |_| Verdict::allow());
            Box::pin(std::future::ready(verdict))
        }
    }

    #[tokio::test]
    async fn a_guard_sees_the_negotiated_revision_on_an_initialize_without_the_header() {
        let server = one().guard("versioned", Versioned);

        let read = initialized(&server, as_caller("jane")).await.instructions;

        assert_eq!(read.as_deref(), Some(INSTRUCTIONS));
    }

    #[tokio::test]
    async fn a_cancelled_listing_stops_waiting_for_the_guards() {
        let server = one().guard("waiting", Waiting(Arc::default()));
        let (context, _running) = request();
        context.ct.cancel();

        let error = server.list_tools(None, context).await.expect_err("cancelled");

        assert_eq!(error, ErrorData::internal_error("request cancelled", None));
    }

    fn refused(called: CallToolResponse) -> String {
        let CallToolResponse::Complete(result) = called else {
            panic!("a completed call");
        };
        assert_eq!(result.is_error, Some(true));
        assert_eq!(result.structured_content, None);
        serde_json::to_string(&result.content).expect("serializes")
    }

    fn watched(closed: &Arc<AtomicBool>) -> Fixture {
        Fixture {
            closed: Arc::clone(closed),
            ..Fixture::default()
        }
    }

    async fn names(server: &Server) -> Vec<String> {
        listed(server, request()).await
    }

    async fn listed(
        server: &Server,
        (context, _running): (RequestContext<RoleServer>, RunningService<RoleServer, Bare>),
    ) -> Vec<String> {
        let listed = server.list_tools(None, context).await.expect("lists");
        listed.tools.iter().map(|tool| tool.name.to_string()).collect()
    }

    #[tokio::test]
    async fn remount_keeps_drops_and_adds_in_slot_order() {
        let (sales, crm) = (Arc::default(), Arc::default());
        let server = Server::new(
            info(),
            (),
            vec![
                Mount::new(source_id("sales"), watched(&sales)),
                Mount::new(source_id("crm"), watched(&crm)),
            ],
        );

        let removed = server
            .remount(vec![
                Slot::Mount(Mount::new(source_id("hr"), Fixture::default())),
                Slot::Keep(source_id("sales")),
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
                Mount::new(source_id("sales"), Fixture::default()),
                Mount::new(source_id("crm"), watched(&old)),
            ],
        );
        let (context, _running) = request();

        let removed = server
            .remount(vec![
                Slot::Keep(source_id("sales")),
                Slot::Mount(Mount::new(source_id("crm"), watched(&new))),
            ])
            .expect("remounts");
        removed.close().await;

        assert!(old.load(Ordering::SeqCst), "the replaced source closed");
        let called = server
            .call_tool(named("crm_echo", "hi"), context)
            .await
            .expect("routes");
        assert_eq!(echoed(called), Some(serde_json::json!({ "echoed": "hi" })));
        assert!(!new.load(Ordering::SeqCst), "the new source serves");
    }

    #[tokio::test]
    async fn a_keep_across_one_and_many_renames_without_closing() {
        let sales = Arc::default();
        let server = Server::new(info(), (), vec![Mount::new(source_id("sales"), watched(&sales))]);

        let grown = server
            .remount(vec![
                Slot::Keep(source_id("sales")),
                Slot::Mount(Mount::new(source_id("crm"), Fixture::default())),
            ])
            .expect("grows");
        let grown_names = names(&server).await;
        grown.close().await;
        let shrunk = server.remount(vec![Slot::Keep(source_id("sales"))]).expect("shrinks");
        let shrunk_names = names(&server).await;
        shrunk.close().await;

        assert_eq!(grown_names, ["sales_echo", "crm_echo"]);
        assert_eq!(shrunk_names, ["echo"]);
        assert!(!sales.load(Ordering::SeqCst), "the kept source stays open");
    }

    #[tokio::test]
    async fn a_kept_broken_source_is_renamed() {
        let mounts = vec![
            Mount::new(source_id("sales"), Fixture::default()),
            Mount::broken(source_id("crm")),
        ];
        let server = Server::new(info(), (), mounts);

        let shrunk = server.remount(vec![Slot::Keep(source_id("crm"))]);
        shrunk.expect("shrinks").close().await;

        let message = failure(&server, "read").await;
        assert!(message.contains(NOT_SERVING), "{message}");
    }

    #[tokio::test]
    async fn the_last_source_can_go_and_another_come() {
        let server = one();

        server.remount(Vec::new()).expect("empties").close().await;
        let emptied = names(&server).await;
        let added = server.remount(vec![Slot::Mount(Mount::new(source_id("crm"), Fixture::default()))]);
        added.expect("adds").close().await;

        assert_eq!(emptied, Vec::<String>::new());
        assert_eq!(names(&server).await, ["echo"]);
    }

    #[tokio::test]
    async fn a_call_runs_on_while_another_source_is_replaced_and_closed() {
        let (gate, sales, crm) = (Arc::new(tokio::sync::Notify::new()), Arc::default(), Arc::default());
        let gated = Fixture {
            gate: Some(Arc::clone(&gate)),
            ..watched(&sales)
        };
        let mounts = vec![
            Mount::new(source_id("sales"), gated),
            Mount::new(source_id("crm"), watched(&crm)),
        ];
        let server = Server::new(info(), (), mounts);
        let (context, _running) = request();
        let call = server.call_tool(named("sales_echo", "hi"), context);
        tokio::pin!(call);
        assert!((&mut call).now_or_never().is_none(), "the call waits on its gate");

        let slots = vec![
            Slot::Keep(source_id("sales")),
            Slot::Mount(Mount::broken(source_id("crm"))),
        ];
        let close = server.remount(slots).expect("remounts").close();
        tokio::time::timeout(Duration::from_secs(5), close)
            .await
            .expect("close does not wait for the call on sales");
        assert!(crm.load(Ordering::SeqCst), "the replaced source closed");
        gate.notify_one();

        let called = call.await.expect("routes");
        assert_eq!(echoed(called), Some(serde_json::json!({ "echoed": "hi" })));
        assert!(!sales.load(Ordering::SeqCst), "the kept source stays open");
    }

    #[tokio::test]
    async fn a_refused_remount_changes_nothing() {
        let (sales, crm) = (Arc::default(), Arc::default());
        let server = Server::new(
            info(),
            (),
            vec![
                Mount::new(source_id("sales"), watched(&sales)),
                Mount::new(source_id("crm"), watched(&crm)),
            ],
        );
        let before = (names(&server).await, initialized(&server, request()).await.instructions);
        let mount = |id: &str| Slot::Mount(Mount::new(source_id(id), Fixture::default()));
        let keep = |id: &str| Slot::Keep(source_id(id));
        let cases: [(Vec<Slot>, &str); 3] = [
            (vec![keep("sales"), mount("sales")], "mount id \"sales\" is used twice"),
            (vec![keep("crm"), keep("crm")], "mount id \"crm\" is used twice"),
            (vec![keep("hr")], "no mounted source has id \"hr\""),
        ];

        for (slots, message) in cases {
            let error = server.remount(slots).expect_err(message);

            assert_eq!(error.to_string(), message);
            assert_eq!(
                (names(&server).await, initialized(&server, request()).await.instructions),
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
        let server = Server::new(info(), (), vec![Mount::new(source_id("default"), gated)]);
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
            .remount(vec![Slot::Mount(Mount::new(source_id("default"), Fixture::default()))])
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

        assert_eq!(echoed(called), Some(serde_json::json!({ "echoed": "hi" })));
        assert!(closed.load(Ordering::SeqCst), "the source closed after its call");
    }

    #[tokio::test]
    async fn finished_calls_are_observed_and_later_ones_refused() {
        let recorder = Recorder::default();
        let gate = Arc::new(tokio::sync::Notify::new());
        let gated = Fixture {
            gate: Some(Arc::clone(&gate)),
            ..Fixture::default()
        };
        let server = Server::new(info(), recorder.clone(), vec![Mount::new(source_id("default"), gated)]);
        let (context, _running) = request();
        let blocked = std::time::Duration::from_millis(50);
        let at_once = std::time::Duration::from_secs(5);

        let call = tokio::spawn({
            let server = server.clone();
            async move { server.call_tool(echo("hi"), context).await }
        });
        tokio::time::sleep(blocked).await;
        assert!(
            recorder.calls.lock().expect("recorder lock").is_empty(),
            "the call waits on its gate"
        );
        let _removed = server
            .remount(vec![Slot::Mount(Mount::new(source_id("default"), Fixture::default()))])
            .expect("remounts");
        let finish = server.finish_calls();
        tokio::pin!(finish);
        assert!(
            tokio::time::timeout(blocked, &mut finish).await.is_err(),
            "a call on a removed source is waited for too"
        );
        gate.notify_one();
        tokio::time::timeout(at_once, finish)
            .await
            .expect("ends once the call does");
        assert_eq!(recorder.calls.lock().expect("recorder lock").len(), 1);

        let (context, _running) = request();
        let late = server.call_tool(echo("late"), context).await;

        assert!(late.is_err(), "a later call is refused");
        assert_eq!(
            recorder.calls.lock().expect("recorder lock").len(),
            1,
            "and not observed"
        );
        call.await.expect("no panic").expect("routes");
    }

    #[tokio::test]
    async fn a_call_in_flight_on_a_renamed_keep_finishes_under_its_old_name() {
        let gate = Arc::new(tokio::sync::Notify::new());
        let closed = Arc::default();
        let gated = Fixture {
            gate: Some(Arc::clone(&gate)),
            ..watched(&closed)
        };
        let server = Server::new(info(), (), vec![Mount::new(source_id("sales"), gated)]);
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
                Slot::Keep(source_id("sales")),
                Slot::Mount(Mount::new(source_id("crm"), Fixture::default())),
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

        assert_eq!(echoed(called), Some(serde_json::json!({ "echoed": "hi" })));
        assert_eq!(names(&server).await, ["sales_echo", "crm_echo"]);
        assert!(!closed.load(Ordering::SeqCst), "the kept source stays open");
    }

    #[tokio::test]
    async fn clones_and_instructions_follow_the_swap() {
        let server = Server::new(
            info(),
            (),
            vec![
                Mount::new(source_id("sales"), Fixture::default()),
                Mount::new(source_id("crm"), Fixture::default()),
            ],
        );
        let clone = server.clone();

        server
            .remount(vec![Slot::Keep(source_id("crm"))])
            .expect("remounts")
            .close()
            .await;

        assert_eq!(names(&clone).await, ["echo"]);
        assert_eq!(
            initialized(&clone, request()).await.instructions.as_deref(),
            Some(INSTRUCTIONS)
        );
    }

    type Session = tokio::task::JoinHandle<Result<RunningService<RoleServer, Server>, ServerInitializeError>>;

    /// Raw JSON-RPC client end of a served [`Server`], one message per line.
    struct Wire {
        writer: WriteHalf<DuplexStream>,
        lines: Lines<BufReader<ReadHalf<DuplexStream>>>,
    }

    impl Wire {
        /// Serves `server` over a duplex pipe; the handle yields the service once a lifecycle starts.
        fn serve(server: Server) -> (Self, Session) {
            let (io, client) = tokio::io::duplex(4096);
            let session = tokio::spawn(server.serve(io));
            let (reader, writer) = tokio::io::split(client);
            let lines = BufReader::new(reader).lines();
            (Self { writer, lines }, session)
        }

        async fn send(&mut self, message: serde_json::Value) {
            let mut line = message.to_string();
            line.push('\n');
            self.writer.write_all(line.as_bytes()).await.expect("message sent");
        }

        async fn next(&mut self) -> serde_json::Value {
            let line = tokio::time::timeout(Duration::from_secs(5), self.lines.next_line())
                .await
                .expect("a message in time")
                .expect("pipe readable")
                .expect("pipe open");
            serde_json::from_str(&line).expect("one JSON-RPC message")
        }

        async fn initialize(&mut self) -> serde_json::Value {
            self.send(serde_json::json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-11-25",
                    "capabilities": {},
                    "clientInfo": { "name": "wire", "version": "0.0.1" },
                },
            }))
            .await;
            let response = self.next().await;
            self.send(serde_json::json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
                .await;
            response["result"].clone()
        }
    }

    /// A 2026-07-28 request, its lifecycle inline in `_meta`.
    fn inline(id: u64, method: &str, mut params: serde_json::Value) -> serde_json::Value {
        params["_meta"] = serde_json::json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientInfo": { "name": "wire", "version": "0.0.1" },
            "io.modelcontextprotocol/clientCapabilities": {},
        });
        serde_json::json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
    }

    fn listen(id: u64) -> serde_json::Value {
        inline(
            id,
            "subscriptions/listen",
            serde_json::json!({ "notifications": { "toolsListChanged": true } }),
        )
    }

    fn one() -> Server {
        Server::new(info(), (), vec![Mount::new(source_id("default"), Fixture::default())])
    }

    #[tokio::test]
    async fn by_default_no_list_changed_is_advertised_and_listen_is_not_found() {
        let (mut legacy, _legacy) = Wire::serve(one());
        let (mut modern, _modern) = Wire::serve(one());

        let initialized = legacy.initialize().await;
        modern.send(listen(7)).await;
        let listened = modern.next().await;

        assert_eq!(initialized["capabilities"]["tools"], serde_json::json!({}));
        assert_eq!(listened["id"], 7);
        assert_eq!(listened["error"]["code"], -32601, "{listened}");
    }

    #[tokio::test]
    async fn opted_in_both_lifecycles_advertise_list_changed() {
        let (mut legacy, _legacy) = Wire::serve(one().enable_tool_list_changed());
        let (mut modern, _modern) = Wire::serve(one().enable_tool_list_changed());

        let initialized = legacy.initialize().await;
        modern.send(inline(1, "server/discover", serde_json::json!({}))).await;
        let discovered = modern.next().await;

        assert_eq!(
            initialized["capabilities"]["tools"]["listChanged"], true,
            "{initialized}"
        );
        assert_eq!(
            discovered["result"]["capabilities"]["tools"]["listChanged"], true,
            "{discovered}"
        );
    }

    #[tokio::test]
    async fn stateless_drops_list_changed_from_legacy_initialize_only() {
        let stateless = || one().enable_tool_list_changed().stateless();
        let (mut legacy, _legacy) = Wire::serve(stateless());
        let (mut modern, _modern) = Wire::serve(stateless());

        let initialized = legacy.initialize().await;
        modern.send(inline(1, "server/discover", serde_json::json!({}))).await;
        let discovered = modern.next().await;

        assert_eq!(
            initialized["capabilities"]["tools"],
            serde_json::json!({}),
            "{initialized}"
        );
        assert_eq!(
            discovered["result"]["capabilities"]["tools"]["listChanged"], true,
            "{discovered}"
        );
    }

    async fn eventually(condition: impl Fn() -> bool) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !condition() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("condition met in time");
    }

    async fn subscribed(server: &Server, count: usize) {
        eventually(|| server.tool_list.receiver_count() == count).await;
    }

    /// Remounts `server` with a second source, renaming every tool.
    async fn grow(server: &Server) {
        server
            .remount(vec![
                Slot::Keep(source_id("default")),
                Slot::Mount(Mount::new(source_id("crm"), Fixture::default())),
            ])
            .expect("grows")
            .close()
            .await;
    }

    #[tokio::test]
    async fn a_legacy_session_is_told_when_a_remount_changes_the_tools() {
        let server = one().enable_tool_list_changed();
        let (mut wire, _session) = Wire::serve(server.clone());

        wire.initialize().await;
        subscribed(&server, 1).await;
        grow(&server).await;
        let notice = wire.next().await;

        assert_eq!(
            notice,
            serde_json::json!({ "jsonrpc": "2.0", "method": "notifications/tools/list_changed" })
        );
    }

    #[tokio::test]
    async fn a_listen_stream_is_told_when_a_remount_changes_the_tools() {
        let server = one().enable_tool_list_changed();
        let (mut wire, _session) = Wire::serve(server.clone());

        wire.send(listen(7)).await;
        let acknowledged = wire.next().await;
        subscribed(&server, 1).await;
        grow(&server).await;
        let notice = wire.next().await;

        assert_eq!(
            acknowledged["params"]["notifications"],
            serde_json::json!({ "toolsListChanged": true }),
            "{acknowledged}"
        );
        assert_eq!(notice["method"], "notifications/tools/list_changed", "{notice}");
        assert_eq!(
            notice["params"]["_meta"]["io.modelcontextprotocol/subscriptionId"], 7,
            "{notice}"
        );
    }

    #[tokio::test]
    async fn no_change_is_signalled_without_a_tool_list_change_or_without_opting_in() {
        let server = Server::new(
            info(),
            (),
            vec![
                Mount::new(source_id("sales"), Fixture::default()),
                Mount::new(source_id("crm"), Fixture::default()),
            ],
        )
        .enable_tool_list_changed();
        let changes = server.tool_list.subscribe();
        let instructions = initialized(&server, request()).await.instructions;
        let recorder = Recorder::default();
        let off = Server::new(
            info(),
            recorder.clone(),
            vec![Mount::new(source_id("default"), Fixture::default())],
        );
        let (mut wire, _session) = Wire::serve(off.clone());

        server.remount(vec![Slot::Keep(source_id("hr"))]).expect_err("refused");
        server
            .remount(vec![
                Slot::Keep(source_id("sales")),
                Slot::Mount(Mount::new(source_id("crm"), Fixture::new(true, true, true))),
            ])
            .expect("remounts")
            .close()
            .await;
        wire.initialize().await;
        eventually(|| recorder.handshakes.load(Ordering::SeqCst) > 0).await;

        assert_ne!(
            initialized(&server, request()).await.instructions,
            instructions,
            "instructions changed"
        );
        assert!(!changes.has_changed().expect("server alive"), "same tools: no signal");
        assert_eq!(off.tool_list.receiver_count(), 0, "not opted in: no subscriber");
    }

    #[tokio::test]
    async fn a_remount_that_only_reorders_the_tools_signals_a_change() {
        let server = Server::new(
            info(),
            (),
            vec![
                Mount::new(source_id("sales"), Fixture::default()),
                Mount::new(source_id("crm"), Fixture::default()),
            ],
        )
        .enable_tool_list_changed();
        let changes = server.tool_list.subscribe();

        server
            .remount(vec![Slot::Keep(source_id("crm")), Slot::Keep(source_id("sales"))])
            .expect("reorders")
            .close()
            .await;

        assert_eq!(names(&server).await, ["crm_echo", "sales_echo"]);
        assert!(changes.has_changed().expect("server alive"), "new order: signalled");
    }

    #[tokio::test]
    async fn tool_list_changed_signals_without_a_remount() {
        let server = one().enable_tool_list_changed();
        let changes = server.tool_list.subscribe();

        server.tool_list_changed();

        assert!(changes.has_changed().expect("server alive"), "signalled");
    }

    #[tokio::test]
    async fn a_closed_session_stops_watching_at_the_next_change() {
        let server = one().enable_tool_list_changed();
        let (mut wire, session) = Wire::serve(server.clone());
        wire.initialize().await;
        subscribed(&server, 1).await;
        let running = session.await.expect("serve task").expect("initialized");

        drop(wire);
        running.waiting().await.expect("service ends");
        grow(&server).await;

        subscribed(&server, 0).await;
    }

    #[tokio::test(start_paused = true)]
    async fn stdio_eof_with_an_open_listen_ends_the_session_after_the_drain() {
        let server = one().enable_tool_list_changed();
        let (mut wire, session) = Wire::serve(server.clone());
        wire.send(listen(7)).await;
        wire.next().await;
        let running = session.await.expect("serve task").expect("inline lifecycle");
        subscribed(&server, 1).await;
        let eof = tokio::time::Instant::now();

        drop(wire);
        running.waiting().await.expect("service ends");

        assert!(eof.elapsed() >= Duration::from_secs(5), "{:?}", eof.elapsed());
        subscribed(&server, 0).await;
    }

    #[tokio::test]
    async fn shutdown_ends_every_legacy_session_notifier() {
        let server = one().enable_tool_list_changed();
        let (mut wire, _session) = Wire::serve(server.clone());
        wire.initialize().await;
        subscribed(&server, 1).await;

        server.shutdown().await;

        assert_eq!(server.tool_list.receiver_count(), 0, "no notifier outlives shutdown");
    }

    #[tokio::test]
    async fn a_legacy_session_notifier_keeps_no_source_alive() {
        let dropped = Arc::new(AtomicBool::new(false));
        let probed = Fixture {
            dropped: Probe(Arc::clone(&dropped)),
            ..Fixture::default()
        };
        let server = Server::new(info(), (), vec![Mount::new(source_id("default"), probed)]).enable_tool_list_changed();
        let (mut wire, session) = Wire::serve(server.clone());
        wire.initialize().await;
        subscribed(&server, 1).await;
        let running = session.await.expect("serve task").expect("initialized");

        drop(wire);
        running.waiting().await.expect("service ends");
        drop(server);

        assert!(
            dropped.load(Ordering::SeqCst),
            "the source dropped with the last server handle"
        );
    }

    /// Guard granting caller `jane` every tool; each check reads a store once.
    #[derive(Clone, Default)]
    struct Store(Arc<AtomicUsize>);

    impl Store {
        async fn read(&self) -> bool {
            self.0.fetch_add(1, Ordering::Relaxed);
            tokio::task::yield_now().await;
            true
        }
    }

    impl CallGuard for Store {
        fn check<'a>(&'a self, call: &'a crate::Call<'a>) -> crate::Check<'a> {
            Box::pin(async move {
                let jane = call.caller.get::<Identity>() == Some(&Identity("jane"));
                if self.read().await && jane {
                    Verdict::allow()
                } else {
                    DENIED
                }
            })
        }
    }

    /// Prints the time and store reads of one `tools/list` with 100 sources of three tools.
    async fn measure(name: &str, guard: impl CallGuard + Clone, reads: &Arc<AtomicUsize>) {
        const LISTINGS: u32 = 200;
        let mounts = (0..100)
            .map(|n| Mount::new(source_id(&format!("s{n}")), Trio))
            .collect();
        let server = Server::new(info(), (), mounts).guard("store", guard);
        assert_eq!(names_for(&server, "jane").await.len(), 300);
        reads.store(0, Ordering::Relaxed);

        let started = std::time::Instant::now();
        for _ in 0..LISTINGS {
            names_for(&server, "jane").await;
        }
        let each = started.elapsed() / LISTINGS;

        let per_listing = reads.load(Ordering::Relaxed) / LISTINGS as usize;
        println!("{name}: {each:?} and {per_listing} store reads per tools/list");
    }

    /// [`Store`] reading the store once per listing.
    #[derive(Clone, Default)]
    struct StoreOnce(Store);

    impl CallGuard for StoreOnce {
        fn check<'a>(&'a self, call: &'a crate::Call<'a>) -> crate::Check<'a> {
            self.0.check(call)
        }

        fn scope<'a>(&'a self, scope: &'a crate::Scope<'a>) -> Option<crate::Scoped<'a>> {
            Some(Box::pin(async move {
                let jane = scope.caller.get::<Identity>() == Some(&Identity("jane"));
                Box::new(Granted(self.0.read().await && jane)) as Box<dyn crate::Decide>
            }))
        }
    }

    #[tokio::test]
    #[ignore = "benchmark; run with --run-ignored only"]
    async fn bench_tools_list_with_100_sources() {
        let store = Store::default();
        measure("check per tool", store.clone(), &store.0).await;
        let once = StoreOnce::default();
        measure("scope per listing", once.clone(), &once.0.0).await;
    }
}
