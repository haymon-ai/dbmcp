//! [`run`]: the lifecycle loop, from the first load until the process ends.
//!
//! One loop owns the process. Its [`State`] is [`Starting`], [`Live`] or
//! [`End`]ed, and only the loop publishes the [`Status`]. A live process is
//! in one [`Step`]: listening (the first load settles), then up (the
//! [`Reloader`] runs, reloads or retries), then draining, then closing.
//!
//! The loop runs each step inside `catch_unwind`. A step changes its state
//! only once it is done. A failed or panicked start step ends the process
//! [`Failed`], answered once. Before the sources build, the first such failure
//! starts again once on the storage's fallback ([`Retry`]); if that fails too,
//! the first failure is answered. A panicked live step leaves the step it began
//! in, and what serves still drains and closes in order. A reload runs inside
//! its step, raced against the stop signal and the transport's end, so neither
//! waits for it; either drops it.
#![warn(clippy::wildcard_enum_match_arm)]

use std::io::Write as _;
use std::panic::{AssertUnwindSafe, resume_unwind};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use dbmcp_config::{Broken, Entries, LoadOptions};
use dbmcp_mcp::Server;
use dbmcp_telemetry::{ExitReason, Telemetry};
use dbmcp_types::{Config, Transport};
use futures_util::FutureExt as _;
use rmcp::model::Implementation;
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, Interval};
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, info, warn};

use crate::answer::{Answer, Stage};
use crate::app::Initialise;
use crate::contributions::Contributions;
use crate::error::{Cause, ErrorKind, SourceError};
use crate::fleet::Fleet;
use crate::follower::{Feed, Followed};
use crate::metrics::Metrics;
use crate::observers::Observers;
use crate::phase::{self, Conditions, Phase, Status};
use crate::reload::{self, Reloader, Start, blocking};
use crate::spare::Spare;
use crate::{App, announcer, http, stdio};

/// The time a stop request allows before a hard kill (Docker's default).
const STOP_TIMEOUT: Duration = Duration::from_secs(10);

/// How long open HTTP connections may drain after a shutdown signal.
pub(crate) const DRAIN_TIMEOUT: Duration = Duration::from_secs(4);

/// How long closing the connection pools and the extensions may take at shutdown.
///
/// A connection still running a statement is waited for; cancelled tool
/// calls usually release theirs first.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(3);

/// How much of [`CLOSE_TIMEOUT`] the extensions may wait for the last tool calls.
const CALLS_TIMEOUT: Duration = Duration::from_secs(1);

/// Unbudgeted teardown after the last step: drops, runtime shutdown, exit.
const HEADROOM: Duration = Duration::from_millis(500);

// Drain, then pools and extensions beside telemetry, then teardown, all inside the stop timeout.
const _: () = assert!(
    DRAIN_TIMEOUT.as_millis() + Telemetry::SHUTDOWN_BOUND.as_millis() + HEADROOM.as_millis()
        <= STOP_TIMEOUT.as_millis()
);
const _: () =
    assert!(DRAIN_TIMEOUT.as_millis() + CLOSE_TIMEOUT.as_millis() + HEADROOM.as_millis() <= STOP_TIMEOUT.as_millis());
const _: () = assert!(CALLS_TIMEOUT.as_millis() < CLOSE_TIMEOUT.as_millis());

/// How serving ended so far: `Err` once the transport failed or a step panicked.
type Served = Result<(), ErrorKind>;

/// The stop signal; dropped before it fires, it restores each signal's previous action.
type Signal = Pin<Box<dyn Future<Output = ()> + Send>>;

/// Loads and initialises `app` from `options`, then serves it until the process ends.
///
/// # Errors
///
/// Why it failed, already answered once on stderr and to a waiting stdio client.
pub(crate) async fn run(app: &mut App, options: LoadOptions) -> Result<(), ErrorKind> {
    drive(app, State::Starting(Starting::Loading(Box::new(options)))).await
}

/// Like [`run`], from the build step.
#[cfg(test)]
async fn serve(app: &mut App, start: Start, seed: Seed) -> Result<(), ErrorKind> {
    let building = Starting::Building(Box::new(start), Box::new(seed), Contributions::default());
    drive(app, State::Starting(building)).await
}

/// What the start load read for [`build`] alone; it never reaches the [`Reloader`].
pub(crate) struct Seed {
    pub(crate) feed: Option<Feed>,
    /// What every [`ExtensionInit::entries`](crate::ExtensionInit::entries) follows.
    pub(crate) entries: watch::Sender<Arc<Entries>>,
    pub(crate) broken: Vec<Broken>,
    pub(crate) spare: Spare,
    /// Closed once no extension holds an [`Announcer`](crate::Announcer).
    pub(crate) tool_changes: watch::Receiver<()>,
}

/// Builds the sources and the transport; `Ok` once the transport listens.
///
/// Pools open on the first tool call, so the server starts with the database down.
async fn build(app: &App, start: Start, seed: Seed, contributions: Contributions) -> Result<Serving, Box<Failed>> {
    let config = start.live.borrow().clone();
    let telemetry = dbmcp_telemetry::start(&config);
    // Bypass the subscriber so no log level hides the notice.
    if let Some(notice) = telemetry.notice() {
        let _ = writeln!(std::io::stderr().lock(), "{notice}");
    }

    let Seed {
        feed,
        entries,
        broken,
        spare,
        tool_changes,
    } = seed;
    let configured = Arc::clone(&config);
    let load = move || spare.load(configured.sources.iter().filter_map(|source| source.privacy.as_ref()));
    let process = match blocking(load).await {
        Ok(process) => Arc::new(process),
        Err(error) => {
            dbmcp_telemetry::started(&config, &config.sources);
            return Err(Failed::built(SourceError::Privacy(error).into(), config, telemetry));
        }
    };
    let metrics = Metrics::default();
    let mut info = Implementation::new(app.name, app.version);
    info.description = app.description.map(Into::into);
    info.website_url = app.homepage.map(Into::into);
    let watching = config.hotreload && (!start.watched.is_empty() || start.stored.exists());
    let server = Server::new(info, Observers::new(metrics.clone(), &contributions), Vec::new());
    let mut server = contributions.guards(server);
    let announcing = contributions.guarded() && tool_changes.has_changed().is_ok();
    if watching || announcing || feed.is_some() {
        server = server.enable_tool_list_changed();
    }
    let built = Fleet::start(
        feed,
        entries,
        &config.sources,
        broken,
        Arc::clone(&process),
        server.clone(),
        metrics,
    );
    let fleet = match built.await {
        Ok(fleet) => fleet,
        Err(error) => {
            dbmcp_telemetry::started(&config, &config.sources);
            return Err(Failed::built(error, config, telemetry));
        }
    };
    dbmcp_telemetry::started(&config, fleet.valid());
    let readable = fleet.readable();
    let mut reloader = Reloader::new(start, process, server.clone(), fleet);

    // Installed before the transport starts, so a signal never takes the
    // OS default once a client can talk to the server.
    let shutdown: Signal = Box::pin(dbmcp_shutdown::signal());
    let drain = CancellationToken::new();
    // Until `Serving` owns the transport, a dropped future still tells it to end.
    let dropped = drain.clone().drop_guard();
    let contributions = Arc::new(contributions);
    let (listening, listened) = oneshot::channel();
    let serving = transport(
        server.clone(),
        Arc::clone(&config),
        Arc::clone(&contributions),
        listening,
        drain.clone(),
        app.status.subscribe(),
        readable,
    );
    let transport = tokio::spawn(async move {
        tokio::select! {
            ended = serving => ended,
            never = announcer::forward(tool_changes, server) => match never {},
        }
    });
    if listened.await.is_err() {
        // It ended before it listened, as a failed bind does.
        let error = joined(transport).await.err().unwrap_or(ErrorKind::Task);
        return Err(Failed::built(error, config, telemetry));
    }
    reloader.fleet_mut().follow(drain.clone());
    let drain = dropped.disarm();
    Ok(Serving {
        transport: Some(transport),
        drain,
        shutdown: Some(shutdown),
        telemetry: Some(telemetry),
        ticks: watching.then(reload::ticks),
        contributions,
        reloader,
    })
}

/// Serves `server` over `config`'s transport until `drain` is cancelled or the transport ends.
///
/// Sends on `listening` once a client can connect: for HTTP once the port is bound.
async fn transport(
    server: Server,
    config: Arc<Config>,
    contributions: Arc<Contributions>,
    listening: oneshot::Sender<()>,
    drain: CancellationToken,
    status: watch::Receiver<Status>,
    readable: Option<watch::Receiver<Followed>>,
) -> Served {
    let signal = drain.cancelled_owned();
    let listened = move || {
        let _ = listening.send(());
    };
    match config.transport {
        Transport::Stdio => {
            listened();
            stdio::serve(server, signal).await
        }
        Transport::Http => {
            let http_config = config
                .http
                .as_ref()
                .expect("http config is built when transport is http");
            http::serve(
                &server.stateless(),
                http_config,
                &contributions,
                listened,
                signal,
                status,
                readable,
            )
            .await
        }
    }
}

/// The lifecycle loop, from `state` until it ends; publishes each state on `app`'s status.
async fn drive(app: &mut App, mut state: State) -> Result<(), ErrorKind> {
    let mut retry = match &state {
        State::Starting(Starting::Loading(options)) if app.storage.is_some() => Retry::Ready((**options).clone()),
        State::Starting(_) | State::Live(_) | State::Ended(_) => Retry::Spent,
    };
    loop {
        let (phase, conditions) = state.status();
        phase::publish(&app.status, phase, conditions);
        let from = state.name();
        // A panic payload may quote values, so it is dropped unread.
        state = match state {
            State::Starting(starting) => {
                let reached = starting.stage();
                let falls_back = !matches!(reached, Stage::Building(_));
                if !falls_back {
                    retry = Retry::Spent;
                }
                let advanced = AssertUnwindSafe(starting.advance(app, retry.left()))
                    .catch_unwind()
                    .await
                    .unwrap_or_else(|_| {
                        error!(step = from, "a lifecycle step panicked");
                        Err(ErrorKind::Panicked)
                    });
                match advanced {
                    Ok(next) => next,
                    Err(error) if falls_back => retry.after(app, error, reached).await,
                    Err(error) => State::Ended(End::failed(error, reached)),
                }
            }
            State::Live(mut live) => match AssertUnwindSafe(live.step()).catch_unwind().await {
                Ok(None) => State::Live(live),
                // What served drops here: server before tunnels.
                Ok(Some(served)) => State::Ended(End::from(served)),
                Err(_) => {
                    error!(step = live.name(), "a lifecycle step panicked");
                    live.recover()
                }
            },
            State::Ended(End::Stopped) => return Ok(()),
            State::Ended(End::Failed(failed)) => return Err(failed.answer().await),
        };
        let to = state.name();
        if from != to {
            debug!(from, to, "lifecycle step");
        }
    }
}

/// Where the process is; [`Phase`] is what `/readyz` answers.
enum State {
    Starting(Starting),
    Live(Box<Live>),
    Ended(End),
}

/// The start steps, run once in order.
///
/// No signal handler exists before [`Building`](Self::Building) installs the
/// stop signal, so until then a signal takes the OS default.
enum Starting {
    Loading(Box<LoadOptions>),
    Initialising(Box<Initialise>),
    Building(Box<Start>, Box<Seed>, Contributions),
}

enum End {
    Stopped,
    Failed(Box<Failed>),
}

/// A failed start or serve, answered once the loop ends.
struct Failed {
    error: ErrorKind,
    stage: Stage,
    /// `Some` only after a failed build; a panicked one drops it.
    telemetry: Option<Telemetry>,
}

/// What serves, and the step it is in.
struct Live {
    serving: Serving,
    step: Step,
}

#[derive(Debug)]
enum Step {
    /// The transport listens; the first load has yet to settle.
    Listening,
    /// The sources serve.
    Up,
    /// The transport drains its connections.
    Draining(Served),
    /// The pools and the extensions close beside the telemetry flush.
    Closing(Served),
}

/// What serves; fields drop in declaration order.
struct Serving {
    /// `None` once it ended.
    transport: Option<JoinHandle<Served>>,
    /// Tells the transport to drain and the catalog to stop.
    drain: CancellationToken,
    /// `None` once the drain starts.
    shutdown: Option<Signal>,
    /// `None` once flushed.
    telemetry: Option<Telemetry>,
    /// The checks of the watched files; `None` without hotreload.
    ticks: Option<Interval>,
    /// The extensions to close.
    contributions: Arc<Contributions>,
    /// Last: holds the server, then the tunnels its pools connect through.
    reloader: Reloader,
}

impl State {
    fn name(&self) -> &'static str {
        match self {
            Self::Starting(starting) => starting.name(),
            Self::Live(live) => live.name(),
            Self::Ended(End::Stopped) => "stopped",
            Self::Ended(End::Failed(_)) => "failed",
        }
    }

    /// The phase, and the conditions beside it.
    fn status(&self) -> (Phase, Conditions) {
        match self {
            Self::Starting(_) => (Phase::Starting, Conditions::default()),
            Self::Live(live) => (live.step.phase(), live.conditions()),
            Self::Ended(End::Stopped) => (Phase::Stopped, Conditions::default()),
            Self::Ended(End::Failed(_)) => (Phase::Failed, Conditions::default()),
        }
    }
}

impl Starting {
    const fn name(&self) -> &'static str {
        match self {
            Self::Loading(_) => "loading",
            Self::Initialising(_) => "initialising",
            Self::Building(..) => "building",
        }
    }

    fn stage(&self) -> Stage {
        match self {
            Self::Loading(options) => Stage::loading(&options.environment),
            Self::Initialising(init) => Stage::Loaded(init.transport()),
            Self::Building(start, ..) => Stage::Building(start.live.borrow().clone()),
        }
    }

    /// `left`: why the newest stored documents failed, once `Loading` holds the fallback.
    async fn advance(self, app: &mut App, left: Option<&'static str>) -> Result<State, ErrorKind> {
        Ok(match self {
            Self::Loading(options) => State::Starting(Self::Initialising(Box::new(app.load(*options, left).await?))),
            Self::Initialising(init) => {
                let (start, seed, contributions) = app.initialise(*init).await?;
                State::Starting(Self::Building(Box::new(start), Box::new(seed), contributions))
            }
            Self::Building(start, seed, contributions) => match build(app, *start, *seed, contributions).await {
                Ok(serving) => State::Live(Box::new(Live {
                    serving,
                    step: Step::Listening,
                })),
                Err(failed) => State::Ended(End::Failed(failed)),
            },
        })
    }
}

/// One more start on the storage's fallback after the newest documents failed.
enum Retry {
    /// The start's options, before any failure.
    Ready(LoadOptions),
    /// The newest documents' failure, answered if the fallback fails too.
    Retrying(ErrorKind, Stage),
    Spent,
}

impl Retry {
    fn left(&self) -> Option<&'static str> {
        match self {
            Self::Retrying(error, _) => Some(left(error)),
            Self::Ready(_) | Self::Spent => None,
        }
    }

    /// The state after a start step failed with `error` at `stage`.
    async fn after(&mut self, app: &App, error: ErrorKind, stage: Stage) -> State {
        match std::mem::replace(self, Self::Spent) {
            Self::Ready(mut options) => {
                if let Some(documents) = app.fallback().await {
                    options.documents = documents;
                    *self = Self::Retrying(error, stage);
                    return State::Starting(Starting::Loading(Box::new(options)));
                }
            }
            Self::Retrying(first, first_stage) => {
                warn!(left = left(&error), "the storage's fallback failed to start too");
                return State::Ended(End::failed(first, first_stage));
            }
            Self::Spent => {}
        }
        State::Ended(End::failed(error, stage))
    }
}

/// Why a start left the stored documents, as logged and settled: value-free.
fn left(error: &ErrorKind) -> &'static str {
    match error {
        ErrorKind::Storage(_) => "storage",
        ErrorKind::Refused { class: "extension", .. } => "extension",
        ErrorKind::Panicked => "panicked",
        ErrorKind::Config(_) | ErrorKind::Refused { .. } | ErrorKind::Source(_) | ErrorKind::Unserved { .. } => "load",
        ErrorKind::Transport(_) | ErrorKind::Bind(_) | ErrorKind::Io(_) | ErrorKind::Task | ErrorKind::Catalog(_) => {
            "start"
        }
    }
}

impl End {
    fn failed(error: ErrorKind, stage: Stage) -> Self {
        Self::Failed(Box::new(Failed {
            error,
            stage,
            telemetry: None,
        }))
    }
}

impl From<Served> for End {
    fn from(served: Served) -> Self {
        match served {
            Ok(()) => Self::Stopped,
            Err(error) => Self::failed(error, Stage::Serving),
        }
    }
}

impl Failed {
    fn built(error: ErrorKind, config: Arc<Config>, telemetry: Telemetry) -> Box<Self> {
        Box::new(Self {
            error,
            stage: Stage::Building(config),
            telemetry: Some(telemetry),
        })
    }

    /// Answers the error once beside the telemetry close, then returns it.
    ///
    /// The client does not wait for the export. A panicked answer is not
    /// retried: the stderr line comes first.
    async fn answer(self) -> ErrorKind {
        let Self {
            error,
            stage,
            telemetry,
        } = self;
        let answer = Answer::new(&error, &stage);
        let respond = async move {
            let _ = tokio::task::spawn_blocking(move || answer.send()).await;
        };
        let reason = exit_reason(Some(&error));
        let flush = async move {
            if let Some(telemetry) = telemetry {
                telemetry.shutdown(reason).await;
            }
        };
        tokio::join!(flush, respond);
        error
    }
}

impl Live {
    /// The step as logged; private names, never a contract.
    fn name(&self) -> &'static str {
        match self.step {
            Step::Listening => "listening",
            Step::Up => self.serving.reloader.name(),
            Step::Draining(_) => "draining",
            Step::Closing(_) => "closing",
        }
    }

    fn conditions(&self) -> Conditions {
        let reloader = &self.serving.reloader;
        match self.step {
            Step::Listening | Step::Up => reloader.conditions(),
            Step::Draining(_) | Step::Closing(_) => Conditions {
                degraded: reloader.degraded(),
                ..Conditions::default()
            },
        }
    }

    /// Waits for what the step asks for and takes the transition.
    ///
    /// Returns how serving ended once the pools are closed. The step changes
    /// only at the end: a panic leaves the step it began in.
    async fn step(&mut self) -> Option<Served> {
        let Self { serving, step } = self;
        let next = match step {
            Step::Listening => {
                serving.reloader.started();
                Step::Up
            }
            Step::Up => match serving.advance().await {
                Some(stop) => serving.stop(stop),
                None => Step::Up,
            },
            Step::Draining(served) => {
                let ended = serving.transport_ended().await;
                Step::Closing(std::mem::replace(served, Ok(())).and(ended))
            }
            Step::Closing(served) => {
                serving.close(served.as_ref().err()).await;
                return Some(std::mem::replace(served, Ok(())));
            }
        };
        *step = next;
        None
    }

    /// The state after a step panicked: what serves still drains and closes in order.
    fn recover(mut self: Box<Self>) -> State {
        let panicked = Err(ErrorKind::Panicked);
        let next = match std::mem::replace(&mut self.step, Step::Closing(Ok(()))) {
            Step::Listening | Step::Up => {
                self.serving.start_draining();
                Step::Draining(panicked)
            }
            Step::Draining(served) => Step::Closing(served.and(panicked)),
            // What served drops here: server before tunnels.
            Step::Closing(served) => return State::Ended(End::from(served.and(panicked))),
        };
        self.step = next;
        State::Live(self)
    }
}

impl Step {
    const fn phase(&self) -> Phase {
        match self {
            Self::Listening | Self::Up => Phase::Serving,
            Self::Draining(_) | Self::Closing(_) => Phase::Stopping,
        }
    }
}

/// The transport and the catalog follower are tasks of their own, so a dropped
/// [`App::serve`] future would leave them serving.
impl Drop for Serving {
    fn drop(&mut self) {
        self.drain.cancel();
        if let Some(transport) = &self.transport {
            transport.abort();
        }
    }
}

impl Serving {
    /// Takes one transition of the reloader, raced against a stop and the
    /// transport's end; returns how serving ended once either comes first.
    async fn advance(&mut self) -> Option<Served> {
        let Self {
            transport,
            shutdown,
            ticks,
            reloader,
            ..
        } = self;
        tokio::select! {
            biased;
            stopped = stopped(shutdown, transport) => Some(stopped),
            () = reloader.advance(ticks.as_mut()) => None,
        }
    }

    fn stop(&mut self, served: Served) -> Step {
        self.start_draining();
        Step::Draining(served)
    }

    /// Tells the transport to drain and lets go of the stop signal, so a
    /// signal during the drain and close is not swallowed.
    fn start_draining(&mut self) {
        self.drain.cancel();
        self.shutdown = None;
    }

    /// Waits for the transport to end; `Ok` once it already has.
    async fn transport_ended(&mut self) -> Served {
        match self.transport.take() {
            Some(transport) => joined(transport).await,
            None => Ok(()),
        }
    }

    /// Closes the pools and the extensions beside the telemetry flush; `error`: why serving failed.
    async fn close(&mut self, error: Option<&ErrorKind>) {
        let deadline = Instant::now() + CLOSE_TIMEOUT;
        let reason = exit_reason(error);
        let telemetry = self.telemetry.take();
        let flush = async move {
            if let Some(telemetry) = telemetry {
                telemetry.shutdown(reason).await;
            }
        };
        let server = self.reloader.server().clone();
        let fleet = self.reloader.fleet_mut();
        let close = async {
            if tokio::time::timeout_at(deadline, fleet.close(&server)).await.is_ok() {
                info!("All connection pools closed.");
            } else {
                warn!("connection pools still busy {CLOSE_TIMEOUT:?} after shutdown began; leaving them");
            }
        };
        let contributions = &self.contributions;
        let extensions = async {
            if !contributions.any() {
                return;
            }
            // Not the pools: one can stay busy long after its last call ended.
            if tokio::time::timeout(CALLS_TIMEOUT, server.finish_calls())
                .await
                .is_err()
            {
                warn!("tool calls still running {CALLS_TIMEOUT:?} after closing began; closing the extensions");
            }
            contributions.close(deadline).await;
        };
        // A panic here must not cut the extensions off, so it unwinds after them.
        let closed = AssertUnwindSafe(async { tokio::join!(flush, close) }).catch_unwind();
        let (closed, ()) = tokio::join!(closed, extensions);
        if let Err(panic) = closed {
            resume_unwind(panic);
        }
    }
}

/// Resolves once the stop signal fires (`Ok`) or the transport ends (how it ended); cancel-safe.
///
/// Neither resolves once it has, nor once it is `None`.
async fn stopped(shutdown: &mut Option<Signal>, transport: &mut Option<JoinHandle<Served>>) -> Served {
    let signal = async {
        match shutdown {
            Some(signal) => signal.as_mut().await,
            None => std::future::pending().await,
        }
    };
    let ended = async {
        match transport {
            Some(handle) => {
                let ended = joined(handle).await;
                *transport = None;
                ended
            }
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        biased;
        () = signal => Ok(()),
        ended = ended => ended,
    }
}

/// How the transport task ended; a panic payload may quote values, so the `JoinError` is dropped.
async fn joined(transport: impl Future<Output = Result<Served, tokio::task::JoinError>>) -> Served {
    transport.await.unwrap_or(Err(ErrorKind::Task))
}

/// A live process serving through `reloader` with `transport`, stopped by `stop`.
#[cfg(test)]
fn live(reloader: Reloader, transport: Option<JoinHandle<Served>>, stop: &CancellationToken) -> Box<Live> {
    Box::new(Live {
        serving: Serving {
            transport,
            drain: CancellationToken::new(),
            shutdown: Some(Box::pin(stop.clone().cancelled_owned())),
            telemetry: None,
            ticks: Some(reload::ticks()),
            contributions: Arc::default(),
            reloader,
        },
        step: Step::Up,
    })
}

/// Runs the lifecycle loop over `reloader` with no transport until `stop`.
#[cfg(test)]
pub(crate) async fn watch(reloader: Reloader, stop: CancellationToken) {
    let mut app = App::new("dbmcp", "0.0.0");
    drive(&mut app, State::Live(live(reloader, None, &stop)))
        .await
        .expect("a stop ends cleanly");
}

fn exit_reason(error: Option<&ErrorKind>) -> ExitReason {
    match error {
        None => ExitReason::Stopped,
        Some(ErrorKind::Source(SourceError::Ssh(_))) => ExitReason::Ssh,
        Some(ErrorKind::Unserved { reasons, .. })
            if reasons
                .iter()
                .any(|reason| matches!(reason.cause, Cause::SetUp(SourceError::Ssh(_)))) =>
        {
            ExitReason::Ssh
        }
        Some(ErrorKind::Source(SourceError::Privacy(_))) => ExitReason::Privacy,
        Some(ErrorKind::Bind(_)) => ExitReason::Bind,
        Some(ErrorKind::Transport(_)) => ExitReason::Transport,
        Some(
            ErrorKind::Io(_)
            | ErrorKind::Task
            | ErrorKind::Panicked
            | ErrorKind::Config(_)
            | ErrorKind::Refused { .. }
            | ErrorKind::Storage(_)
            | ErrorKind::Catalog(_)
            | ErrorKind::Source(SourceError::Closed)
            | ErrorKind::Unserved { .. },
        ) => ExitReason::Other,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use dbmcp_config::Document;
    use dbmcp_mcp::Outcome;
    use dbmcp_sql::ErrorKind;

    use super::{Seed, Spare};
    use crate::ReloadOutcome;
    use crate::reload::tests::APPLIED;
    use crate::sources::tests::{configured, http_config, sqlite, sqlite_memory};
    use crate::storage::tests::Recording;
    use crate::storage::{BoxFuture, Storage};

    impl Seed {
        /// A seed with no feed, broken entry, model or announcer.
        fn for_test() -> Self {
            Self {
                feed: None,
                entries: crate::follower::tests::served(),
                broken: Vec::new(),
                spare: Spare::None,
                tool_changes: tokio::sync::watch::Sender::new(()).subscribe(),
            }
        }
    }

    /// The outcome each error kind must count as; a new kind fails to compile here.
    const fn counted(kind: ErrorKind) -> Outcome {
        match kind {
            ErrorKind::Refused => Outcome::Refused,
            ErrorKind::DbError => Outcome::DbError,
            ErrorKind::Timeout => Outcome::Timeout,
            ErrorKind::Connection => Outcome::Connection,
        }
    }

    #[test]
    fn each_serve_ending_maps_to_its_exit_reason() {
        use dbmcp_telemetry::ExitReason;

        use super::exit_reason;
        use crate::error::{ErrorKind, SourceError};

        let bind = std::io::Error::from(std::io::ErrorKind::AddrInUse);
        let transport = rmcp::service::ServerInitializeError::ConnectionClosed("initialize request".into());
        let mut options = dbmcp_config::LoadOptions::default();
        options.config_files = vec!["/nonexistent/dbmcp.yaml".into()];
        let config = dbmcp_config::load(&options).expect_err("missing config file");
        let cases = [
            (Ok(()), ExitReason::Stopped),
            (Err(ErrorKind::Task), ExitReason::Other),
            (Err(ErrorKind::Panicked), ExitReason::Other),
            (
                Err(ErrorKind::from(SourceError::Ssh(Box::new(
                    dbmcp_ssh::SshError::MissingCredentials,
                )))),
                ExitReason::Ssh,
            ),
            (
                Err(ErrorKind::from(SourceError::Privacy(
                    dbmcp_policy::RedactorInitError::Ner("model failed to load".into()),
                ))),
                ExitReason::Privacy,
            ),
            (Err(ErrorKind::Bind(bind)), ExitReason::Bind),
            (Err(ErrorKind::Transport(Box::new(transport))), ExitReason::Transport),
            (Err(ErrorKind::Config(config)), ExitReason::Other),
        ];
        for (ended, reason) in cases {
            assert_eq!(exit_reason(ended.as_ref().err()), reason, "{ended:?}");
        }
    }

    async fn start_failure(
        sources: Vec<dbmcp_types::Source>,
        storage: Option<Box<dyn crate::storage::Storage>>,
    ) -> crate::error::ErrorKind {
        let mut app = crate::App::new("dbmcp", "0.0.0")
            .description("test")
            .homepage("https://example.invalid");
        failed_start(&mut app, sources, storage).await
    }

    async fn failed_start(
        app: &mut crate::App,
        sources: Vec<dbmcp_types::Source>,
        storage: Option<Box<dyn crate::storage::Storage>>,
    ) -> crate::error::ErrorKind {
        tokio::time::timeout(
            Duration::from_secs(5),
            super::serve(app, http_start(sources, storage), Seed::for_test()),
        )
        .await
        .expect("fails before serving")
        .expect_err("the start fails")
    }

    fn http_start(
        sources: Vec<dbmcp_types::Source>,
        storage: Option<Box<dyn crate::storage::Storage>>,
    ) -> crate::reload::Start {
        http_start_on(0, sources, storage)
    }

    fn http_start_on(
        port: u16,
        sources: Vec<dbmcp_types::Source>,
        storage: Option<Box<dyn crate::storage::Storage>>,
    ) -> crate::reload::Start {
        use dbmcp_types::{Config, Transport, http, telemetry};

        use crate::reload::Start;
        use crate::storage::Stored;

        let config = Config {
            transport: Transport::Http,
            sources,
            http: Some(http::Config {
                allow_unauthenticated: true,
                ..http_config(port)
            }),
            telemetry: Err(telemetry::Off::Mode),
            hotreload: storage.is_some(),
        };
        Start {
            // No revision yet, so the storage's first read is a change.
            stored: Stored::new(storage, Vec::new(), None),
            ..Start::for_test(config)
        }
    }

    #[derive(Debug)]
    struct Panicking;

    impl crate::storage::Storage for Panicking {
        fn load(&self) -> crate::storage::BoxFuture<'_, Result<Vec<dbmcp_config::Document>, String>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn revision(&self) -> crate::storage::BoxFuture<'_, Result<i64, String>> {
            Box::pin(async { panic!("the storage broke") })
        }
    }

    #[tokio::test]
    async fn a_panic_in_a_step_drains_closes_and_fails() {
        use crate::error::ErrorKind;

        let mut app = crate::App::new("dbmcp", "0.0.0");
        let start = http_start(vec![sqlite("default")], Some(Box::new(Panicking)));
        let ended = tokio::time::timeout(Duration::from_secs(10), super::serve(&mut app, start, Seed::for_test()))
            .await
            .expect("serving ends once a step panicked")
            .expect_err("serving fails");

        assert!(matches!(ended, ErrorKind::Panicked), "{ended:?}");
        assert_eq!(app.status.borrow().phase(), crate::phase::Phase::Failed);
    }

    #[tokio::test]
    async fn built_sources_serve() {
        let mut app = crate::App::new("dbmcp", "0.0.0");
        let mut status = app.status.subscribe();
        let start = http_start(vec![sqlite("default")], None);
        let serving = tokio::spawn(async move { super::serve(&mut app, start, Seed::for_test()).await });

        let served = tokio::time::timeout(Duration::from_secs(5), status.wait_for(|now| now.phase().serves())).await;
        serving.abort();

        served.expect("serves in time").expect("the app lives");
    }

    #[tokio::test]
    async fn a_failed_build_never_serves() {
        let mut app = crate::App::new("dbmcp", "0.0.0");

        failed_start(&mut app, vec![unreachable("default")], None).await;

        assert_eq!(app.status.borrow().phase(), crate::phase::Phase::Failed);
    }

    /// Set for a child that runs one of the answered-once tests.
    const ANSWER_CHILD: &str = "DBMCP_APP_ANSWER_CHILD";

    /// Runs `test` again as a child for `case`, with a client's handshake on
    /// stdin, then checks it wrote `line` to stderr once and `answers` replies
    /// to stdout, which it returns.
    fn answered_once(test: &str, case: &str, line: &str, answers: usize) -> String {
        use std::io::Write as _;
        use std::process::Stdio;

        let mut child = dbmcp_testing::process::rerun(&format!("lifecycle::tests::{test}"))
            .arg("--nocapture")
            .env(ANSWER_CHILD, case)
            // Only the load's environment may select the transport.
            .env_remove("DBMCP_TRANSPORT")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("child runs");
        let mut stdin = child.stdin.take().expect("stdin is piped");
        // A child that answers no one may be gone already.
        let _ = stdin.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"initialize\"}\n");
        drop(stdin);
        let output = child.wait_with_output().expect("child ends");
        dbmcp_testing::process::assert_one_passed(&output);
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(stderr.matches(line).count(), 1, "{case}: {stderr}");
        assert_eq!(stdout.matches("jsonrpc").count(), answers, "{case}: {stdout}");
        stdout
    }

    fn block_on<F: Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime builds")
            .block_on(future)
    }

    /// A bad port under the HTTP transport: no stdio client waits for the answer.
    fn bad_port() -> dbmcp_config::LoadOptions {
        let mut options = dbmcp_config::LoadOptions::default();
        options.environment = [("DBMCP_TRANSPORT", "http"), ("DBMCP_DB_PORT", "abc")]
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect();
        options
    }

    #[test]
    fn a_load_failure_is_answered_once_on_stderr() {
        use crate::error::ErrorKind;

        if std::env::var_os(ANSWER_CHILD).is_none() {
            let line = ErrorKind::Config(dbmcp_config::load(&bad_port()).expect_err("bad port")).to_string();
            answered_once("a_load_failure_is_answered_once_on_stderr", "1", &line, 0);
            return;
        }
        let mut app = crate::App::new("dbmcp", "0.0.0");
        let ended = block_on(super::run(&mut app, bad_port()));

        assert!(matches!(ended, Err(ErrorKind::Config(_))), "{ended:?}");
        assert_eq!(app.status.borrow().phase(), crate::phase::Phase::Failed);
    }

    #[derive(Debug)]
    struct PanickingLoad;

    impl Storage for PanickingLoad {
        fn load(&self) -> BoxFuture<'_, Result<Vec<Document>, String>> {
            Box::pin(async { panic!("the storage broke") })
        }

        fn revision(&self) -> BoxFuture<'_, Result<i64, String>> {
            Box::pin(async { Ok(0) })
        }
    }

    /// Panics as its first load settles.
    #[derive(Debug)]
    struct PanickingSettle;

    impl Storage for PanickingSettle {
        fn load(&self) -> BoxFuture<'_, Result<Vec<Document>, String>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn revision(&self) -> BoxFuture<'_, Result<i64, String>> {
            Box::pin(async { Ok(0) })
        }

        fn settled(&self, _: &ReloadOutcome) {
            panic!("the storage broke");
        }
    }

    #[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
    struct PanickingSections {
        #[expect(dead_code, reason = "only its presence gives the check a section to take")]
        broken: Option<bool>,
    }

    impl dbmcp_config::Configuration for PanickingSections {
        fn validate(&self, _: &mut Vec<String>) {
            panic!("the check broke");
        }
    }

    #[derive(Debug)]
    struct PanickingCheck;

    impl crate::Extension for PanickingCheck {
        type Config = PanickingSections;
    }

    /// Panics where nothing but the step catches it.
    #[derive(Debug)]
    struct PanickingGuard;

    impl crate::Extension for PanickingGuard {
        type Config = ();

        fn guard(&self) -> Option<Arc<dyn crate::CallGuard>> {
            panic!("the extension broke");
        }
    }

    #[test]
    fn a_panicked_start_step_is_answered_to_a_stdio_client() {
        use crate::error::ErrorKind;

        if let Ok(case) = std::env::var(ANSWER_CHILD) {
            let (step, transport) = case.split_once(' ').expect("a step and a transport");
            let app = crate::App::new("dbmcp", "0.0.0");
            let mut app = match step {
                "loading" => app.storage(PanickingLoad),
                "checking" => app.extension(PanickingCheck),
                _ => app.extension(PanickingGuard),
            };
            let mut options = dbmcp_config::LoadOptions::default();
            options.environment = [
                ("DBMCP_TRANSPORT", transport),
                ("DBMCP_DB_BACKEND", "sqlite"),
                ("DBMCP_DB_NAME", ":memory:"),
            ]
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .into();
            let ended = block_on(super::run(&mut app, options));
            assert!(matches!(ended, Err(ErrorKind::Panicked)), "{ended:?}");
            assert_eq!(app.status.borrow().phase(), crate::phase::Phase::Failed);
            return;
        }
        // A whole line: the log says the same words.
        let line = format!("\n{}\n", ErrorKind::Panicked);
        for (case, answers) in [
            ("loading stdio", 1),
            ("checking stdio", 1),
            ("initialising stdio", 1),
            ("loading http", 0),
            ("checking http", 0),
            ("initialising http", 0),
        ] {
            let stdout = answered_once(
                "a_panicked_start_step_is_answered_to_a_stdio_client",
                case,
                &line,
                answers,
            );
            assert_eq!(
                stdout.matches("dbmcp could not start: internal error: ").count(),
                answers,
                "{case}: {stdout}"
            );
            assert!(
                !stdout.contains("broke"),
                "{case}: the payload may quote values: {stdout}"
            );
        }
    }

    #[test]
    fn a_failed_build_is_answered_once_on_stderr() {
        if std::env::var_os(ANSWER_CHILD).is_none() {
            let line = format!(
                "server initialisation failed: {}",
                dbmcp_ssh::SshError::MissingCredentials
            );
            answered_once("a_failed_build_is_answered_once_on_stderr", "1", &line, 0);
            return;
        }
        let mut app = crate::App::new("dbmcp", "0.0.0");

        block_on(failed_start(&mut app, vec![unreachable("default")], None));

        assert_eq!(app.status.borrow().phase(), crate::phase::Phase::Failed);
    }

    async fn get(port: u16, path: &str) -> String {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("connects");
        let request = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.expect("sends");
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await.expect("answers");
        answer
    }

    /// The source cannot open, but a catalog's sources open at their first call.
    #[tokio::test]
    async fn a_catalog_serves_before_its_sources_open_and_is_ready_while_it_can_be_read() {
        use crate::follower::tests::{Fake, tunnelled};

        let unopenable = tunnelled("1", "one", "/missing/key".into(), dbmcp_testing::net::free_port());
        let fake = Fake::new(vec![unopenable]);
        let port = dbmcp_testing::net::free_port();
        let mut options = dbmcp_config::LoadOptions::default();
        let yaml = format!("transport: http\nhttp:\n  port: {port}\n");
        options.documents = vec![Document::new("dbmcp.yaml", yaml)];
        let mut app = crate::App::new("dbmcp", "0.0.0").catalog(fake.clone());
        let mut status = app.status.subscribe();
        let serving = tokio::spawn(async move { super::run(&mut app, options).await });

        let ready = tokio::time::timeout(Duration::from_secs(10), async {
            status
                .wait_for(|now| now.phase().serves())
                .await
                .expect("the app lives");
            let before = get(port, "/readyz").await.starts_with("HTTP/1.1 200");
            // Later reads bring nothing, which ends an outage: keep it going.
            for _ in 0..20 {
                fake.push(Err("store unreachable".to_owned()));
            }
            status.wait_for(|now| now.degraded()).await.expect("the app lives");
            // Past the time a ping's answer is kept.
            tokio::time::sleep(Duration::from_millis(1100)).await;
            [before, get(port, "/readyz").await.starts_with("HTTP/1.1 200")]
        })
        .await
        .expect("answers in time");
        serving.abort();

        assert_eq!(ready, [true, false]);
    }

    #[tokio::test]
    async fn an_unreadable_catalog_fails_the_start_and_leaves_the_storage_unsettled() {
        use crate::follower::tests::{Fake, feed};

        let storage = Recording::default();
        let settled = Arc::clone(&storage.0);
        let start = http_start(Vec::new(), Some(Box::new(storage)));
        let seed = Seed {
            feed: Some(feed(Fake::default(), crate::catalog::Setup::Start)),
            ..Seed::for_test()
        };
        let mut app = crate::App::new("dbmcp", "0.0.0");

        let ended = super::serve(&mut app, start, seed).await;

        assert!(matches!(ended, Err(crate::error::ErrorKind::Catalog(_))), "{ended:?}");
        assert!(settled.lock().expect("settled lock").is_empty());
    }

    /// Answers one HTTP request with `200` and sends its body.
    fn collector() -> (u16, std::sync::mpsc::Receiver<Vec<u8>>) {
        use std::io::{BufRead as _, BufReader, Read as _, Write as _};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
        let port = listener.local_addr().expect("a bound address").port();
        let (sent, body) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("a request comes");
            let mut reader = BufReader::new(stream);
            let mut length = 0;
            let mut line = String::new();
            // The request line, each header, then the empty line.
            while reader.read_line(&mut line).expect("a line") > 2 {
                if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    length = value.trim().parse().expect("a length");
                }
                line.clear();
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).expect("the whole body");
            let answer = b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
            reader.get_mut().write_all(answer).expect("the answer is sent");
            sent.send(body).expect("the test waits");
        });
        (port, body)
    }

    /// Asserts that the collector got a `dbmcp.source.count` of `count`, one character.
    fn assert_counted(body: &std::sync::mpsc::Receiver<Vec<u8>>, count: &str) {
        let body = body.recv_timeout(Duration::from_secs(10)).expect("an export comes");
        // An OTLP string attribute: the key, then the value in its `AnyValue`.
        let attribute = [b"dbmcp.source.count\x12\x03\x0a\x01", count.as_bytes()].concat();
        assert!(
            body.windows(attribute.len()).any(|window| window == attribute),
            "{}",
            String::from_utf8_lossy(&body)
        );
    }

    /// A start with no source that exports to the collector at `port`.
    fn exporting(port: u16) -> crate::reload::Start {
        use dbmcp_types::telemetry::{Channel, Config, Destination, Sink};

        let start = http_start(Vec::new(), None);
        start.live.send_modify(|config| {
            Arc::make_mut(config).telemetry = Ok(Config {
                sink: Sink::Otlp,
                destination: Destination::Own {
                    endpoint: format!("http://127.0.0.1:{port}/v1/metrics"),
                    headers: std::collections::BTreeMap::new(),
                    ssl_ca: None,
                    resource_attributes: std::collections::BTreeMap::new(),
                },
                channel: Channel::Direct,
            });
        });
        start
    }

    #[tokio::test]
    async fn a_start_with_a_catalog_counts_the_sources_whose_settings_are_valid() {
        use crate::follower::tests::{Fake, broken, feed, sqlite as listed};

        let (port, body) = collector();
        let start = exporting(port);
        let sources = vec![listed("1", "one"), listed("2", "two"), broken("3", "three")];
        let seed = Seed {
            feed: Some(feed(Fake::new(sources), crate::catalog::Setup::FirstCall)),
            ..Seed::for_test()
        };
        let app = crate::App::new("dbmcp", "0.0.0");

        let Ok(mut serving) = super::build(&app, start, seed, crate::contributions::Contributions::default()).await
        else {
            panic!("the build fails");
        };
        serving.drain.cancel();
        serving.close(None).await;

        assert_counted(&body, "2");
    }

    #[tokio::test]
    async fn a_failed_start_with_a_catalog_counts_a_start_with_no_source() {
        use crate::follower::tests::{Fake, feed};

        let (port, body) = collector();
        let seed = Seed {
            feed: Some(feed(Fake::default(), crate::catalog::Setup::FirstCall)),
            ..Seed::for_test()
        };
        let app = crate::App::new("dbmcp", "0.0.0");

        let Err(failed) = super::build(
            &app,
            exporting(port),
            seed,
            crate::contributions::Contributions::default(),
        )
        .await
        else {
            panic!("the build succeeds");
        };
        failed.answer().await;

        assert_counted(&body, "0");
    }

    #[tokio::test]
    async fn a_start_that_built_its_sources_settles_the_storage_as_applied() {
        let storage = Recording::default();
        let settled = Arc::clone(&storage.0);
        let start = http_start(vec![sqlite("default")], Some(Box::new(storage)));
        let mut app = crate::App::new("dbmcp", "0.0.0");
        let serving = tokio::spawn(async move { super::serve(&mut app, start, Seed::for_test()).await });

        for _ in 0..50 {
            if !settled.lock().expect("settled lock").is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        serving.abort();

        assert_eq!(*settled.lock().expect("settled lock"), [APPLIED]);
    }

    #[tokio::test]
    async fn a_start_whose_sources_fail_leaves_the_storage_unsettled() {
        let storage = Recording::default();
        let settled = Arc::clone(&storage.0);

        start_failure(vec![unreachable("default")], Some(Box::new(storage))).await;

        assert!(settled.lock().expect("settled lock").is_empty());
    }

    #[tokio::test]
    async fn a_start_whose_port_is_taken_leaves_the_storage_unsettled() {
        let taken = std::net::TcpListener::bind((dbmcp_types::http::Config::DEFAULT_HOST, 0)).expect("a free port");
        let port = taken.local_addr().expect("bound").port();
        let storage = Recording::default();
        let settled = Arc::clone(&storage.0);
        let start = http_start_on(port, vec![sqlite("default")], Some(Box::new(storage)));
        let mut app = crate::App::new("dbmcp", "0.0.0");

        let ended = tokio::time::timeout(Duration::from_secs(5), super::serve(&mut app, start, Seed::for_test()))
            .await
            .expect("fails before serving");

        assert!(matches!(ended, Err(crate::error::ErrorKind::Bind(_))), "{ended:?}");
        assert!(settled.lock().expect("settled lock").is_empty());
    }

    #[tokio::test]
    async fn a_panic_as_the_first_load_settles_stops_what_listens() {
        use crate::error::ErrorKind;

        // `free_port` can race: retry on a fresh one.
        let mut attempts = 3;
        let (port, ended) = loop {
            let port = dbmcp_testing::net::free_port();
            let start = http_start_on(port, vec![sqlite("default")], Some(Box::new(PanickingSettle)));
            let mut app = crate::App::new("dbmcp", "0.0.0");
            let serving = super::serve(&mut app, start, Seed::for_test());
            let ended = tokio::time::timeout(Duration::from_secs(10), serving)
                .await
                .expect("serving ends once the storage panicked");
            attempts -= 1;
            if attempts == 0 || !matches!(ended, Err(ErrorKind::Bind(_))) {
                break (port, ended);
            }
        };

        assert!(matches!(ended, Err(ErrorKind::Panicked)), "{ended:?}");
        assert!(dbmcp_testing::net::is_free(port), "the transport let go of its port");
    }

    /// Loads `newest`, offers `older` as its fallback, and records each fallback call and settle.
    #[derive(Debug)]
    struct Fallback {
        newest: Result<&'static str, &'static str>,
        older: Option<&'static str>,
        calls: Arc<AtomicUsize>,
        settled: Arc<Mutex<Vec<ReloadOutcome>>>,
    }

    impl Fallback {
        fn new(newest: Result<&'static str, &'static str>, older: Option<&'static str>) -> Self {
            Self {
                newest,
                older,
                calls: Arc::default(),
                settled: Arc::default(),
            }
        }
    }

    impl Storage for Fallback {
        fn load(&self) -> BoxFuture<'_, Result<Vec<Document>, String>> {
            let newest = self
                .newest
                .map(|text| vec![Document::new("stored.yaml", text)])
                .map_err(str::to_owned);
            Box::pin(async move { newest })
        }

        fn revision(&self) -> BoxFuture<'_, Result<i64, String>> {
            Box::pin(async { Ok(0) })
        }

        fn settled(&self, outcome: &ReloadOutcome) {
            self.settled.lock().expect("settled lock").push(outcome.clone());
        }

        fn fallback(&self) -> BoxFuture<'_, Option<Vec<Document>>> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            let older = self.older.map(|text| vec![Document::new("stored.yaml", text)]);
            Box::pin(async move { older })
        }
    }

    #[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
    struct PickySections {
        picky: Option<bool>,
    }

    impl dbmcp_config::Configuration for PickySections {}

    /// Refuses its `init` while `picky` is `true`; counts its `init` calls.
    #[derive(Debug, Default)]
    struct Picky(Arc<AtomicUsize>);

    impl crate::Extension for Picky {
        type Config = PickySections;

        async fn init(&mut self, init: crate::ExtensionInit<PickySections>, _: &mut crate::Hub) -> Result<(), String> {
            self.0.fetch_add(1, Ordering::Relaxed);
            if init.config.picky == Some(true) {
                return Err("picky: refused".to_owned());
            }
            Ok(())
        }
    }

    /// Counts its `init` calls.
    #[derive(Debug, Default)]
    struct Witness(Arc<AtomicUsize>);

    impl crate::Extension for Witness {
        type Config = ();

        async fn init(&mut self, _: crate::ExtensionInit<()>, _: &mut crate::Hub) -> Result<(), String> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
    }

    /// Options for an in-memory SQLite source served over HTTP on `port`.
    fn http_options(port: u16) -> dbmcp_config::LoadOptions {
        let mut options = dbmcp_config::LoadOptions::default();
        options.environment = [
            ("DBMCP_TRANSPORT", "http".to_owned()),
            ("DBMCP_HTTP_PORT", port.to_string()),
            ("DBMCP_DB_BACKEND", "sqlite".to_owned()),
            ("DBMCP_DB_NAME", ":memory:".to_owned()),
        ]
        .map(|(name, value)| (name.to_owned(), value))
        .into();
        options
    }

    /// Runs `app` until the storage's first load settled; returns how it settled.
    async fn settles(mut app: crate::App, settled: &Arc<Mutex<Vec<ReloadOutcome>>>) -> Vec<ReloadOutcome> {
        let serving =
            tokio::spawn(async move { super::run(&mut app, http_options(dbmcp_testing::net::free_port())).await });
        for _ in 0..250 {
            if !settled.lock().expect("settled lock").is_empty() || serving.is_finished() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!serving.is_finished(), "the start serves: {:?}", serving.await);
        serving.abort();
        settled.lock().expect("settled lock").clone()
    }

    fn refused(kind: &'static str) -> ReloadOutcome {
        ReloadOutcome::Refused {
            kind,
            pending_restart: Vec::new(),
        }
    }

    const VALID: &str = "log_level: warn\n";

    #[tokio::test]
    async fn a_newest_config_that_fails_to_load_starts_on_the_fallback() {
        let storage = Fallback::new(Ok("database: [\n"), Some(VALID));
        let (calls, settled) = (Arc::clone(&storage.calls), Arc::clone(&storage.settled));

        let outcomes = settles(crate::App::new("dbmcp", "0.0.0").storage(storage), &settled).await;

        assert_eq!(outcomes, [refused("load")]);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn a_failed_storage_load_starts_on_the_fallback() {
        let storage = Fallback::new(Err("store unreachable"), Some(VALID));
        let settled = Arc::clone(&storage.settled);

        let outcomes = settles(crate::App::new("dbmcp", "0.0.0").storage(storage), &settled).await;

        assert_eq!(outcomes, [refused("storage")]);
    }

    #[tokio::test]
    async fn a_refused_init_starts_every_extension_again_on_the_fallback() {
        let storage = Fallback::new(Ok("picky: true\n"), Some("picky: false\n"));
        let settled = Arc::clone(&storage.settled);
        let (first, picky) = (Witness::default(), Picky::default());
        let (first_inits, picky_inits) = (Arc::clone(&first.0), Arc::clone(&picky.0));
        let app = crate::App::new("dbmcp", "0.0.0")
            .storage(storage)
            .extension(first)
            .extension(picky);

        let outcomes = settles(app, &settled).await;

        assert_eq!(outcomes, [refused("extension")]);
        assert_eq!(first_inits.load(Ordering::Relaxed), 2);
        assert_eq!(picky_inits.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn a_newest_config_that_serves_settles_as_applied_without_the_fallback() {
        let storage = Fallback::new(Ok(VALID), Some(VALID));
        let (calls, settled) = (Arc::clone(&storage.calls), Arc::clone(&storage.settled));

        let outcomes = settles(crate::App::new("dbmcp", "0.0.0").storage(storage), &settled).await;

        assert_eq!(outcomes, [APPLIED]);
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }

    /// Runs `app` until its start fails.
    async fn fails(app: &mut crate::App, options: dbmcp_config::LoadOptions) -> crate::error::ErrorKind {
        tokio::time::timeout(Duration::from_secs(10), super::run(app, options))
            .await
            .expect("fails before serving")
            .expect_err("the start fails")
    }

    #[tokio::test]
    async fn a_start_without_a_fallback_fails_with_the_newest_failure() {
        let storage = Fallback::new(Err("store unreachable"), None);
        let calls = Arc::clone(&storage.calls);

        let error = fails(&mut crate::App::new("dbmcp", "0.0.0").storage(storage), http_options(0)).await;

        assert!(matches!(&error, crate::error::ErrorKind::Storage(_)), "{error:?}");
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn a_failing_fallback_fails_the_start_with_the_first_failure() {
        let storage = Fallback::new(Err("store unreachable"), Some("database: [\n"));
        let (calls, settled) = (Arc::clone(&storage.calls), Arc::clone(&storage.settled));
        let mut app = crate::App::new("dbmcp", "0.0.0").storage(storage);
        let status = app.status.subscribe();

        let error = fails(&mut app, http_options(0)).await;

        assert!(
            matches!(&error, crate::error::ErrorKind::Storage(reason) if reason == "store unreachable"),
            "{error:?}"
        );
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(settled.lock().expect("settled lock").is_empty());
        assert_eq!(status.borrow().phase(), crate::phase::Phase::Failed);
    }

    #[tokio::test]
    async fn a_failed_bind_does_not_ask_for_the_fallback() {
        let taken = std::net::TcpListener::bind((dbmcp_types::http::Config::DEFAULT_HOST, 0)).expect("a free port");
        let port = taken.local_addr().expect("bound").port();
        let storage = Fallback::new(Ok(VALID), Some(VALID));
        let calls = Arc::clone(&storage.calls);

        let error = fails(
            &mut crate::App::new("dbmcp", "0.0.0").storage(storage),
            http_options(port),
        )
        .await;

        assert!(matches!(&error, crate::error::ErrorKind::Bind(_)), "{error:?}");
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }

    /// An in-memory SQLite source behind [`no_credentials`].
    fn unreachable(id: &str) -> dbmcp_types::Source {
        configured(id, sqlite_memory(), None, Some(no_credentials()))
    }

    /// A bastion without credentials: starting its tunnel fails as SSH.
    fn no_credentials() -> dbmcp_types::ssh::Config {
        crate::probe::tests::bastion(None, None)
    }

    #[tokio::test]
    async fn every_privacy_builds_before_any_tunnel_starts() {
        use dbmcp_types::privacy;

        use crate::error::{ErrorKind, SourceError};

        let bad_model = privacy::Config {
            model: Some("/nonexistent/ner".into()),
            ..privacy::Config::default()
        };
        let failed = start_failure(
            vec![
                unreachable("sales"),
                configured("crm", sqlite_memory(), Some(bad_model), None),
            ],
            None,
        )
        .await;

        assert!(
            matches!(failed, ErrorKind::Source(SourceError::Privacy(_))),
            "{failed:?}"
        );
        assert!(
            failed.to_string().starts_with("server initialisation failed: NER"),
            "a shared model failure names no source: {failed}"
        );
    }

    #[tokio::test]
    async fn a_failing_source_is_named_only_beside_others() {
        let two = start_failure(vec![unreachable("sales"), unreachable("crm")], None).await;
        let one = start_failure(vec![unreachable("default")], None).await;

        assert_eq!(
            two.to_string(),
            format!(
                "no source can be set up:\n  - source `sales`: {0}\n  - source `crm`: {0}",
                dbmcp_ssh::SshError::MissingCredentials
            )
        );
        assert_eq!(
            one.to_string(),
            format!(
                "server initialisation failed: {}",
                dbmcp_ssh::SshError::MissingCredentials
            )
        );
    }

    #[test]
    fn every_error_kind_counts_as_its_outcome() {
        for kind in [
            ErrorKind::Refused,
            ErrorKind::DbError,
            ErrorKind::Timeout,
            ErrorKind::Connection,
        ] {
            assert_eq!(Outcome::from_kind(kind.as_str()), Some(counted(kind)), "{kind:?}");
        }
    }

    /// One input per test: a state, the input, the next state and its phase.
    mod transitions {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::{Arc, Mutex, OnceLock, Weak};
        use std::time::Duration;

        use axum::body::Body;
        use axum::http::Request;
        use dbmcp_config::Document;
        use dbmcp_mcp::{Before, Call, CallObserver, CallRecord, Features, Mount, Refusal, Server, Slot, ToolManager};
        use dbmcp_policy::Process;
        use dbmcp_source::Mode;
        use dbmcp_ssh::TunnelHandle;
        use dbmcp_types::{Source, SourceId, database, ssh};
        use rmcp::model::Implementation;
        use tokio::sync::{Notify, OnceCell, oneshot};
        use tokio::task::JoinHandle;
        use tokio::time::Instant;
        use tokio_util::sync::CancellationToken;
        use tower::ServiceExt as _;

        use super::super::{End, Live, Served, State, Step, drive};
        use super::{http_start, no_credentials, sqlite};
        use crate::answer::Stage;
        use crate::contributions::{Contributions, contribution};
        use crate::error::ErrorKind;
        use crate::fleet::Fleet;
        use crate::metrics::Metrics;
        use crate::phase::Phase;
        use crate::reload::Reloader;
        use crate::reload::tests::{reloading, retrying};
        use crate::storage::{BoxFuture, Storage};
        use crate::{Extension, ReloadOutcome};

        /// A reloader over `sources` and `storage`.
        async fn reloader(sources: Vec<Source>, storage: Option<Box<dyn Storage>>) -> Reloader {
            observed(sources, storage, |metrics| metrics).await
        }

        /// As [`reloader`], its server observed by what `observer` makes of the metrics.
        async fn observed<O: CallObserver>(
            sources: Vec<Source>,
            storage: Option<Box<dyn Storage>>,
            observer: impl FnOnce(Metrics) -> O,
        ) -> Reloader {
            let start = http_start(sources, storage);
            let config = start.live.borrow().clone();
            let process = Arc::new(Process::new(std::iter::empty()).expect("process builds"));
            let metrics = Metrics::default();
            let server = Server::new(Implementation::new("test", "0"), observer(metrics.clone()), Vec::new());
            let fleet = Fleet::start(
                None,
                crate::follower::tests::served(),
                &config.sources,
                Vec::new(),
                Arc::clone(&process),
                server.clone(),
                metrics,
            );
            let fleet = fleet.await.expect("sources are set up");
            Reloader::new(start, process, server, fleet)
        }

        /// A live process over one in-memory SQLite source with `transport`, and the token that stops it.
        async fn live(transport: Option<JoinHandle<Served>>) -> (Box<Live>, CancellationToken) {
            let stop = CancellationToken::new();
            let reloader = reloader(vec![sqlite("default")], None).await;
            (super::super::live(reloader, transport, &stop), stop)
        }

        /// As [`live`], with no checks of the watched files: only a stop or the transport's end comes.
        async fn quiet(transport: Option<JoinHandle<Served>>) -> (Box<Live>, CancellationToken) {
            let (mut live, stop) = live(transport).await;
            live.serving.ticks = None;
            (live, stop)
        }

        #[tokio::test]
        async fn a_stop_ends_the_catalog_and_closes_what_it_replaced() {
            use crate::catalog::Setup;
            use crate::follower::tests::{Fake, delta, feed, sqlite as listed};

            let fake = Fake::new(vec![listed("1", "one")]);
            let process = Arc::new(Process::new([]).expect("process builds"));
            let server = Server::new(Implementation::new("test", "0"), (), Vec::new());
            let feed = feed(fake.clone(), Setup::Start);
            let fleet = Fleet::start(
                Some(feed),
                crate::follower::tests::served(),
                &[],
                Vec::new(),
                Arc::clone(&process),
                server.clone(),
                Metrics::default(),
            );
            let fleet = fleet.await.expect("the catalog is read");
            let reloader = Reloader::new(http_start(Vec::new(), None), process, server, fleet);
            let stop = CancellationToken::new();
            let mut live = super::super::live(reloader, None, &stop);
            let drain = live.serving.drain.clone();
            let fleet = live.serving.reloader.fleet_mut();
            fleet.follow(drain);
            let closing = fleet.closing();
            let mut state = fleet.readable().expect("a catalog is readable");
            // The broken source tells when the change is in.
            let change = delta(vec![crate::follower::tests::broken("2", "two")], &["1"], 2);
            fake.push(Ok(change));
            state
                .wait_for(|now| !now.broken.is_empty())
                .await
                .expect("the catalog is followed");
            assert!(live.step().await.is_none(), "it only refreshes the status");
            assert!(matches!(live.step, Step::Up) && live.serving.reloader.degraded());

            stop.cancel();
            let ended = async { while live.step().await.is_none() {} };
            tokio::time::timeout(Duration::from_secs(5), ended)
                .await
                .expect("ends in time");

            assert!(closing.is_closed() && closing.is_empty(), "the replaced source closed");
            fake.asked();
            tokio::time::sleep(Duration::from_millis(1100)).await;
            assert!(fake.asked().is_empty(), "it is no longer asked");
        }

        #[tokio::test]
        async fn a_drop_while_running_ends_the_transport_and_the_catalog() {
            let (held, ended) = tokio::sync::oneshot::channel::<()>();
            let transport = tokio::spawn(async move {
                let _held = held;
                std::future::pending::<Served>().await
            });
            let (live, _stop) = quiet(Some(transport)).await;
            let drain = live.serving.drain.clone();

            drop(live);

            assert!(drain.is_cancelled(), "the catalog is told to stop");
            assert!(ended.await.is_err(), "the transport task ended");
        }

        #[tokio::test(start_paused = true)]
        async fn a_stop_while_running_drains() {
            let (mut live, stop) = quiet(None).await;
            stop.cancel();

            assert!(live.step().await.is_none());

            assert!(matches!(live.step, Step::Draining(Ok(()))), "{:?}", live.step);
            assert_eq!(live.step.phase(), Phase::Stopping);
            assert!(live.serving.drain.is_cancelled(), "the transport is told to drain");
        }

        #[tokio::test(start_paused = true)]
        async fn a_transport_ending_while_running_drains_with_its_result() {
            let (mut live, _stop) = quiet(Some(tokio::spawn(async { Err(ErrorKind::Task) }))).await;

            live.step().await;

            assert!(
                matches!(live.step, Step::Draining(Err(ErrorKind::Task))),
                "{:?}",
                live.step
            );
            assert_eq!(live.step.phase(), Phase::Stopping);
            assert!(
                live.serving.transport.is_none(),
                "an ended transport is not awaited again"
            );
        }

        #[tokio::test(start_paused = true)]
        async fn a_transport_ending_lets_go_of_the_stop_signal() {
            let (mut live, _stop) = quiet(Some(tokio::spawn(async { Ok(()) }))).await;
            let held = Arc::new(());
            let signal = Arc::clone(&held);
            live.serving.shutdown = Some(Box::pin(async move {
                std::future::pending::<()>().await;
                drop(signal);
            }));

            live.step().await;

            assert!(matches!(live.step, Step::Draining(Ok(()))), "{:?}", live.step);
            assert_eq!(
                Arc::strong_count(&held),
                1,
                "a signal during the drain takes its previous action again"
            );
        }

        #[tokio::test(start_paused = true)]
        async fn a_stop_while_retrying_drops_the_retry() {
            let (mut live, stop) = quiet(None).await;
            retrying(&mut live.serving.reloader);
            stop.cancel();

            live.step().await;

            assert!(matches!(live.step, Step::Draining(Ok(()))), "{:?}", live.step);
        }

        #[tokio::test(start_paused = true)]
        async fn a_stop_while_reloading_wins_and_keeps_the_running_config() {
            let (mut live, stop) = quiet(None).await;
            let running = live.serving.reloader.watched();
            reloading(&mut live.serving.reloader);
            stop.cancel();

            live.step().await;

            assert!(matches!(live.step, Step::Draining(Ok(()))), "{:?}", live.step);
            assert_eq!(live.serving.reloader.watched(), running);
        }

        #[tokio::test(start_paused = true)]
        async fn a_transport_ending_while_reloading_drains() {
            let (mut live, _stop) = quiet(Some(tokio::spawn(async { Ok(()) }))).await;
            reloading(&mut live.serving.reloader);

            live.step().await;

            assert!(matches!(live.step, Step::Draining(Ok(()))), "{:?}", live.step);
        }

        #[tokio::test]
        async fn a_concluded_reload_runs_again() {
            let (mut live, _stop) = quiet(None).await;
            let reloads = live.serving.reloader.reloads();
            reloading(&mut live.serving.reloader);

            live.step().await;

            assert!(matches!(live.step, Step::Up), "{:?}", live.step);
            assert!(!live.conditions().reload_pending);
            assert_eq!(live.step.phase(), Phase::Serving);
            assert!(
                reloads.has_changed().expect("reloader lives"),
                "the outcome is reported"
            );
        }

        #[tokio::test(start_paused = true)]
        async fn draining_waits_for_the_transport_then_closes() {
            let (mut live, _stop) = quiet(Some(tokio::spawn(async { Err(ErrorKind::Task) }))).await;
            live.step = Step::Draining(Ok(()));

            live.step().await;

            assert!(
                matches!(live.step, Step::Closing(Err(ErrorKind::Task))),
                "{:?}",
                live.step
            );
            assert_eq!(live.step.phase(), Phase::Stopping);
        }

        #[tokio::test(start_paused = true)]
        async fn draining_keeps_the_first_error() {
            let (mut live, _stop) = quiet(Some(tokio::spawn(async { Err(ErrorKind::Task) }))).await;
            live.step = Step::Draining(Err(ErrorKind::Panicked));

            live.step().await;

            assert!(
                matches!(live.step, Step::Closing(Err(ErrorKind::Panicked))),
                "{:?}",
                live.step
            );
        }

        #[tokio::test(start_paused = true)]
        async fn closing_ends_with_how_serving_ended() {
            let (mut live, _stop) = quiet(None).await;
            live.step = Step::Closing(Err(ErrorKind::Task));

            let ended = live.step().await;

            assert!(matches!(ended, Some(Err(ErrorKind::Task))), "{ended:?}");
            let state = State::Ended(End::from(ended.expect("ended")));
            assert_eq!(state.status().0, Phase::Failed);
            assert_eq!(State::Ended(End::Stopped).status().0, Phase::Stopped);
        }

        /// Counts its closes after a moment, then ends them its way.
        #[derive(Debug)]
        struct Closer {
            ending: Ending,
            closed: Arc<AtomicUsize>,
        }

        #[derive(Clone, Copy, Debug)]
        enum Ending {
            Returns,
            Panics,
            Hangs,
        }

        impl Extension for Closer {
            type Config = ();

            async fn close(&self, _: Instant) {
                tokio::time::sleep(Duration::from_millis(100)).await;
                self.closed.fetch_add(1, Ordering::SeqCst);
                match self.ending {
                    Ending::Returns => {}
                    Ending::Panics => panic!("the extension broke"),
                    Ending::Hangs => std::future::pending().await,
                }
            }
        }

        /// One [`Closer`] per ending, and the counter they share.
        fn closers(endings: &[Ending]) -> (Arc<Contributions>, Arc<AtomicUsize>) {
            let closed = Arc::new(AtomicUsize::new(0));
            let contributions = endings.iter().map(|&ending| {
                let closed = Arc::clone(&closed);
                contribution(Closer { ending, closed })
            });
            (Arc::new(contributions.collect()), closed)
        }

        async fn drive_to_end(live: Box<Live>) -> Result<(), ErrorKind> {
            let mut app = crate::App::new("dbmcp", "0.0.0");
            tokio::time::timeout(Duration::from_secs(20), drive(&mut app, State::Live(live)))
                .await
                .expect("the loop ends")
        }

        #[tokio::test(start_paused = true)]
        async fn an_extension_closes_once_however_serving_ended() {
            let ends: [(Step, Served); 3] = [
                (Step::Draining(Ok(())), Ok(())),
                (Step::Draining(Ok(())), Err(ErrorKind::Task)),
                (Step::Draining(Err(ErrorKind::Panicked)), Ok(())),
            ];
            for (step, transport) in ends {
                let failed = transport.is_err() || matches!(step, Step::Draining(Err(_)));
                let (mut live, _stop) = quiet(Some(tokio::spawn(async { transport }))).await;
                live.step = step;
                let (contributions, closed) = closers(&[Ending::Returns]);
                live.serving.contributions = contributions;

                let ended = drive_to_end(live).await;

                assert_eq!(ended.is_err(), failed, "{ended:?}");
                assert_eq!(closed.load(Ordering::SeqCst), 1, "{ended:?}");
            }
        }

        #[tokio::test(start_paused = true)]
        async fn a_panicking_or_hanging_close_skips_no_other_and_ends_in_time() {
            let (mut live, stop) = quiet(None).await;
            let (contributions, closed) = closers(&[Ending::Panics, Ending::Hangs, Ending::Returns]);
            live.serving.contributions = contributions;
            stop.cancel();
            let stopped = Instant::now();

            let ended = drive_to_end(live).await;

            assert!(ended.is_ok(), "{ended:?}");
            assert_eq!(closed.load(Ordering::SeqCst), 3, "each closes");
            assert_eq!(stopped.elapsed().as_secs(), 3, "the hanging one is cut off");
        }

        /// Keeps the deadline it gets, then works until just before it.
        #[derive(Debug)]
        struct Diligent(Arc<Mutex<Option<Instant>>>);

        impl Extension for Diligent {
            type Config = ();

            async fn close(&self, deadline: Instant) {
                *self.0.lock().expect("deadline lock") = Some(deadline);
                tokio::time::sleep_until(deadline - Duration::from_millis(10)).await;
                *self.0.lock().expect("deadline lock") = None;
            }
        }

        #[tokio::test(start_paused = true)]
        async fn an_extension_may_work_until_the_deadline_it_gets() {
            let (mut live, stop) = quiet(None).await;
            let kept = Arc::default();
            live.serving.contributions = Arc::new([contribution(Diligent(Arc::clone(&kept)))].into_iter().collect());
            stop.cancel();
            let stopped = Instant::now();

            let ended = drive_to_end(live).await;

            assert!(ended.is_ok(), "{ended:?}");
            assert!(
                kept.lock().expect("deadline lock").is_none(),
                "it finished before the deadline"
            );
            assert_eq!(stopped.elapsed(), Duration::from_secs(3) - Duration::from_millis(10));
        }

        #[tokio::test(start_paused = true)]
        async fn the_deadline_is_three_seconds_after_closing_began() {
            #[derive(Debug)]
            struct Keeps(Arc<Mutex<Option<Instant>>>);

            impl Extension for Keeps {
                type Config = ();

                async fn close(&self, deadline: Instant) {
                    *self.0.lock().expect("deadline lock") = Some(deadline);
                }
            }

            let (mut live, stop) = quiet(None).await;
            let kept = Arc::default();
            live.serving.contributions = Arc::new([contribution(Keeps(Arc::clone(&kept)))].into_iter().collect());
            stop.cancel();
            let stopped = Instant::now();

            let ended = drive_to_end(live).await;

            assert!(ended.is_ok(), "{ended:?}");
            let deadline = kept.lock().expect("deadline lock").expect("close ran");
            assert_eq!(deadline - stopped, Duration::from_secs(3));
        }

        /// A source that panics as its pools close.
        struct Broken;

        impl dbmcp_source::Source for Broken {
            async fn redact(&self, message: &str) -> String {
                message.to_owned()
            }

            async fn ping(&self) -> bool {
                true
            }

            async fn shutdown(&self) {
                panic!("the source broke");
            }
        }

        impl Features for Broken {
            const BACKEND: &'static str = "Broken DB";
            type Error = rmcp::ErrorData;

            fn tools(_: Mode, tools: ToolManager<Self>) -> ToolManager<Self> {
                tools
            }

            fn mode(&self) -> Mode {
                Mode {
                    readonly: true,
                    pinned: true,
                    rules: false,
                    masking: false,
                    timeout: None,
                }
            }

            fn instructions(_: Mode) -> String {
                String::new()
            }
        }

        #[tokio::test(start_paused = true)]
        async fn a_panic_while_the_pools_close_still_closes_the_extensions() {
            let (mut live, _stop) = quiet(None).await;
            let _removed = live
                .serving
                .reloader
                .server()
                .remount(vec![Slot::Mount(Mount::new(SourceId::default(), Broken))])
                .expect("remounts");
            live.step = Step::Closing(Ok(()));
            let (contributions, closed) = closers(&[Ending::Returns]);
            live.serving.contributions = contributions;

            let ended = drive_to_end(live).await;

            assert!(matches!(ended, Err(ErrorKind::Panicked)), "{ended:?}");
            assert_eq!(closed.load(Ordering::SeqCst), 1);
        }

        /// What happened, in order.
        type Events = Arc<Mutex<Vec<&'static str>>>;

        /// Holds each call in `before` until released, then refuses it.
        struct Holding {
            held: Arc<Notify>,
            release: Arc<Notify>,
            events: Events,
        }

        impl CallObserver for Holding {
            fn before<'a>(&'a self, _: &'a Call<'a>) -> Before<'a> {
                self.held.notify_one();
                Box::pin(async {
                    self.release.notified().await;
                    Err(Refusal::new("released"))
                })
            }

            fn on_call(&self, _: &CallRecord<'_>) {
                self.events.lock().expect("events lock").push("call");
            }
        }

        #[derive(Debug)]
        struct Closing(Events);

        impl Extension for Closing {
            type Config = ();

            async fn close(&self, _: Instant) {
                self.0.lock().expect("events lock").push("close");
            }
        }

        /// Stops with a call running that ends after `release`; returns the events and the time taken.
        async fn stop_during_a_call(release: Duration) -> (Vec<&'static str>, Duration) {
            let events = Events::default();
            let (held, released) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
            let reloader = observed(vec![sqlite("default")], None, |_| Holding {
                held: Arc::clone(&held),
                release: Arc::clone(&released),
                events: Arc::clone(&events),
            })
            .await;
            let start = http_start(Vec::new(), None);
            let http = start.live.borrow().http.clone().expect("the http transport");
            let server = reloader.server().clone().stateless();
            let router = crate::http::router(move || server.clone(), &http, &CancellationToken::new());
            let call = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"read","arguments":{"query":"SELECT 1"}}}"#;
            let request = Request::post("/mcp")
                .header("host", "localhost")
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream")
                .body(Body::from(call))
                .expect("request builds");
            let _call = tokio::spawn(router.oneshot(request));
            tokio::time::timeout(Duration::from_secs(5), held.notified())
                .await
                .expect("the call is held");
            let mut live = super::super::live(reloader, None, &CancellationToken::new());
            live.step = Step::Closing(Ok(()));
            live.serving.contributions = Arc::new([contribution(Closing(Arc::clone(&events)))].into_iter().collect());
            tokio::spawn(async move {
                tokio::time::sleep(release).await;
                released.notify_one();
            });
            let stopped = Instant::now();

            let ended = drive_to_end(live).await;

            assert!(ended.is_ok(), "{ended:?}");
            let events = events.lock().expect("events lock").clone();
            (events, stopped.elapsed())
        }

        #[tokio::test(start_paused = true)]
        async fn extensions_close_once_the_last_call_is_observed() {
            let (events, took) = stop_during_a_call(Duration::from_millis(500)).await;

            assert_eq!(events, ["call", "close"]);
            assert!(took < Duration::from_secs(1), "{took:?}");
        }

        #[tokio::test(start_paused = true)]
        async fn a_call_that_never_ends_leaves_the_extensions_time_to_close() {
            let (events, took) = stop_during_a_call(Duration::from_secs(60)).await;

            assert_eq!(events, ["close"]);
            assert_eq!(took.as_secs(), 1, "the wait for the call is cut off");
        }

        #[tokio::test(start_paused = true)]
        async fn a_panic_while_up_drains_as_failed() {
            let (live, _stop) = quiet(None).await;

            let State::Live(live) = live.recover() else {
                panic!("what serves survives the panic");
            };

            assert!(
                matches!(live.step, Step::Draining(Err(ErrorKind::Panicked))),
                "{:?}",
                live.step
            );
            assert!(live.serving.drain.is_cancelled(), "the transport is told to drain");
        }

        #[tokio::test(start_paused = true)]
        async fn a_panic_while_draining_closes_keeping_the_first_error() {
            let (mut live, _stop) = quiet(None).await;
            live.step = Step::Draining(Err(ErrorKind::Task));

            let State::Live(live) = live.recover() else {
                panic!("the pools still close");
            };

            assert!(
                matches!(live.step, Step::Closing(Err(ErrorKind::Task))),
                "{:?}",
                live.step
            );
        }

        #[tokio::test(start_paused = true)]
        async fn a_panic_while_closing_ends_failed() {
            let (mut live, _stop) = quiet(None).await;
            live.step = Step::Closing(Ok(()));

            let state = live.recover();

            assert!(matches!(
                state,
                State::Ended(End::Failed(failed))
                    if matches!((&failed.error, &failed.stage), (ErrorKind::Panicked, Stage::Serving))
            ));
        }

        #[tokio::test(start_paused = true)]
        async fn a_stopping_process_has_no_reload_pending() {
            let (mut live, _stop) = quiet(None).await;
            let at = retrying(&mut live.serving.reloader);
            assert_eq!(live.conditions().retry_at, Some(at), "up, the reloader's");

            for step in [Step::Draining(Ok(())), Step::Closing(Ok(()))] {
                live.step = step;
                let conditions = live.conditions();
                assert!(!conditions.reload_pending, "{:?}", live.step);
                assert_eq!(conditions.retry_at, None, "{:?}", live.step);
            }
        }

        /// Records, as the server drops, whether the tunnel still lives.
        struct Dropped {
            tunnel: Arc<OnceLock<Weak<OnceCell<TunnelHandle>>>>,
            alive: Arc<Mutex<Option<bool>>>,
        }

        impl CallObserver for Dropped {
            fn on_call(&self, _: &CallRecord<'_>) {}
        }

        impl Drop for Dropped {
            fn drop(&mut self) {
                *self.alive.lock().expect("alive lock") = Some(
                    self.tunnel
                        .get()
                        .expect("the source is set up")
                        .upgrade()
                        .is_some_and(|tunnel| tunnel.initialized()),
                );
            }
        }

        #[tokio::test]
        async fn what_serves_drops_the_server_before_the_tunnels() {
            let source = Source {
                id: SourceId::parse("sales").expect("valid id"),
                database: database::Config {
                    backend: database::Backend::Postgres,
                    host: "db.internal".into(),
                    ..database::Config::default()
                },
                privacy: None,
                ssh: Some(ssh::Config {
                    password: Some("secret".to_owned().into()),
                    strict_host_key_checking: ssh::StrictHostKeyChecking::No,
                    ..no_credentials()
                }),
            };
            let alive = Arc::new(Mutex::new(None));
            let tunnel = Arc::new(OnceLock::new());
            let reloader = observed(vec![source], None, |_| Dropped {
                tunnel: Arc::clone(&tunnel),
                alive: Arc::clone(&alive),
            })
            .await;
            let running = reloader.sources().tunnel("sales").expect("it has a tunnel");
            tunnel.set(Arc::downgrade(&running)).expect("set once");
            drop(running);
            let live = super::super::live(reloader, None, &CancellationToken::new());

            drop(live);

            assert_eq!(
                *alive.lock().expect("alive lock"),
                Some(true),
                "the tunnel outlives the server"
            );
            let tunnel = tunnel.get().expect("set above");
            assert!(tunnel.upgrade().is_none(), "the tunnel drops too");
        }

        /// A storage that changes once, then hangs in its load.
        #[derive(Debug, Default)]
        struct Hanging {
            loading: Arc<Notify>,
        }

        impl Storage for Hanging {
            fn load(&self) -> BoxFuture<'_, Result<Vec<dbmcp_config::Document>, String>> {
                self.loading.notify_one();
                Box::pin(std::future::pending())
            }

            fn revision(&self) -> BoxFuture<'_, Result<i64, String>> {
                Box::pin(async { Ok(1) })
            }
        }

        #[tokio::test]
        async fn a_shutdown_during_a_reload_drops_it_and_stops() {
            let storage = Hanging::default();
            let loading = Arc::clone(&storage.loading);
            let reloader = reloader(vec![sqlite("default")], Some(Box::new(storage))).await;
            let stop = CancellationToken::new();
            let mut app = crate::App::new("dbmcp", "0.0.0");
            let seen = app.status.subscribe();
            let state = State::Live(super::super::live(reloader, None, &stop));
            let running = tokio::spawn(async move { drive(&mut app, state).await });

            tokio::time::timeout(Duration::from_secs(5), loading.notified())
                .await
                .expect("the reload loads the storage");
            assert!(seen.borrow().reload_pending());
            stop.cancel();
            let ended = tokio::time::timeout(Duration::from_secs(5), running)
                .await
                .expect("the stop is not held behind the reload")
                .expect("the loop does not panic");

            assert!(ended.is_ok(), "{ended:?}");
            assert_eq!(seen.borrow().phase(), Phase::Stopped);
            assert!(!seen.borrow().reload_pending());
        }

        /// A storage that changes once to two new sources, then panics as their applied reload settles it.
        #[derive(Debug, Default)]
        struct Settling {
            applied: Arc<AtomicBool>,
        }

        impl Storage for Settling {
            fn load(&self) -> BoxFuture<'_, Result<Vec<Document>, String>> {
                let replaced = "transport: http\nhttp:\n  port: 0\n  allow_unauthenticated: true\nprivacy:\n  mode: none\n\
                                sources:\n  sales:\n    database:\n      backend: sqlite\n      name: ':memory:'\n  \
                                crm:\n    database:\n      backend: sqlite\n      name: ':memory:'\n";
                Box::pin(async move { Ok(vec![Document::new("settings", replaced)]) })
            }

            fn revision(&self) -> BoxFuture<'_, Result<i64, String>> {
                Box::pin(async { Ok(1) })
            }

            fn settled(&self, outcome: &ReloadOutcome) {
                if matches!(outcome, ReloadOutcome::Applied { .. }) {
                    self.applied.store(true, Ordering::SeqCst);
                    panic!("the storage broke");
                }
            }
        }

        #[tokio::test]
        async fn a_panic_after_a_reload_swapped_drains_closes_the_old_and_new_pools_and_fails() {
            let storage = Settling::default();
            let applied = Arc::clone(&storage.applied);
            let reloader = reloader(vec![sqlite("default")], Some(Box::new(storage))).await;
            let server = reloader.server().clone();
            assert!(server.ping().await, "the pool to replace is open");
            let closing = reloader.sources().closing();
            let mut live = super::super::live(reloader, None, &CancellationToken::new());
            let drain = live.serving.drain.clone();
            let draining = drain.clone();
            live.serving.transport = Some(tokio::spawn(async move {
                draining.cancelled().await;
                Ok(())
            }));
            let mut app = crate::App::new("dbmcp", "0.0.0");
            let seen = app.status.subscribe();

            let ended = tokio::time::timeout(Duration::from_secs(10), drive(&mut app, State::Live(live)))
                .await
                .expect("the loop ends once the reload panicked");

            assert!(
                applied.load(Ordering::SeqCst),
                "the panic comes after the new sources swapped in"
            );
            assert!(matches!(ended, Err(ErrorKind::Panicked)), "{ended:?}");
            assert_eq!(seen.borrow().phase(), Phase::Failed);
            assert!(drain.is_cancelled(), "the transport is told to drain");
            assert!(closing.is_closed() && closing.is_empty(), "the replaced source closed");
            assert!(!server.ping().await, "the new sources' pools are closed");
        }

        #[tokio::test]
        async fn a_transport_end_drains_closes_and_ends_with_its_result() {
            for (result, phase) in [(Ok(()), Phase::Stopped), (Err(ErrorKind::Task), Phase::Failed)] {
                let failed = result.is_err();
                let (end, ended) = oneshot::channel::<Served>();
                let transport = tokio::spawn(async move { ended.await.unwrap_or(Ok(())) });
                let (live, _stop) = live(Some(transport)).await;
                let mut app = crate::App::new("dbmcp", "0.0.0");
                let mut seen = app.status.subscribe();
                let running = tokio::spawn(async move { drive(&mut app, State::Live(live)).await });

                seen.wait_for(|status| status.phase().serves()).await.expect("serves");
                end.send(result).expect("the transport waits");
                let served = tokio::time::timeout(Duration::from_secs(5), running)
                    .await
                    .expect("the loop ends")
                    .expect("the loop does not panic");

                assert_eq!(served.is_err(), failed, "{served:?}");
                assert_eq!(seen.borrow().phase(), phase);
            }
        }
    }

    mod announcements {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::{Arc, OnceLock};
        use std::time::Duration;

        use dbmcp_config::{Document, LoadOptions};
        use dbmcp_mcp::{Call, CallGuard, Check, Refusal, Server, Verdict};
        use rmcp::ServiceExt as _;
        use serde_json::{Value, json};
        use tokio::io::{
            AsyncBufReadExt as _, AsyncWriteExt as _, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf,
        };

        use super::super::{Serving, build};
        use crate::announcer::{Announcer, forward};
        use crate::{App, Extension, ExtensionInit, Hub};

        /// Denies `explain` once shut.
        #[derive(Debug, Default)]
        struct Switch {
            shut: AtomicBool,
            explain_checks: AtomicUsize,
        }

        impl CallGuard for Switch {
            fn check<'a>(&'a self, call: &'a Call<'a>) -> Check<'a> {
                let explain = call.tool == "explain";
                self.explain_checks.fetch_add(usize::from(explain), Ordering::SeqCst);
                let verdict = if explain && self.shut.load(Ordering::SeqCst) {
                    Verdict::deny(Refusal::new("not granted"))
                } else {
                    Verdict::allow()
                };
                Box::pin(std::future::ready(verdict))
            }
        }

        #[derive(Debug, Default)]
        struct Access {
            guard: Option<Arc<Switch>>,
            /// `None`: `init` drops the announcer.
            kept: Option<Arc<OnceLock<Announcer>>>,
        }

        impl Extension for Access {
            type Config = ();

            async fn init(&mut self, init: ExtensionInit<()>, _: &mut Hub) -> Result<(), String> {
                init.announcer.tools_changed();
                if let Some(kept) = &self.kept {
                    kept.set(init.announcer).expect("init runs once");
                }
                Ok(())
            }

            fn guard(&self) -> Option<Arc<dyn CallGuard>> {
                self.guard.clone().map(|guard| guard as Arc<dyn CallGuard>)
            }
        }

        async fn start(app: App) -> Serving {
            let yaml = "hotreload: false\ntransport: http\nhttp:\n  port: 0\n\
                        database:\n  backend: sqlite\n  name: ':memory:'\n";
            let mut options = LoadOptions::default();
            options.documents = vec![Document::new("dbmcp.yaml", yaml)];
            start_with(app, options).await
        }

        pub(super) async fn start_with(mut app: App, options: LoadOptions) -> Serving {
            let init = app.load(options, None).await.expect("the config loads");
            let (start, seed, contributions) = app.initialise(init).await.expect("the extensions initialise");
            let Ok(serving) = build(&app, start, seed, contributions).await else {
                panic!("the build fails");
            };
            serving
        }

        async fn guarded() -> (Serving, Arc<Switch>, Announcer) {
            let switch = Arc::new(Switch::default());
            let kept = Arc::default();
            let serving = start(App::new("dbmcp", "0.0.0").extension(Access {
                guard: Some(Arc::clone(&switch)),
                kept: Some(Arc::clone(&kept)),
            }))
            .await;
            let announcer = kept.get().expect("init ran").clone();
            (serving, switch, announcer)
        }

        struct Client {
            writer: WriteHalf<DuplexStream>,
            lines: Lines<BufReader<ReadHalf<DuplexStream>>>,
            advertised: bool,
        }

        impl Client {
            async fn connect(server: Server) -> Self {
                let (io, client) = tokio::io::duplex(65536);
                tokio::spawn(async move { server.serve(io).await.expect("the handshake ends").waiting().await });
                let (reader, writer) = tokio::io::split(client);
                let lines = BufReader::new(reader).lines();
                let mut client = Self {
                    writer,
                    lines,
                    advertised: false,
                };
                client
                    .send(json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                        "protocolVersion": "2025-11-25",
                        "capabilities": {},
                        "clientInfo": { "name": "test", "version": "0" },
                    } }))
                    .await;
                let answer = client.next().await.expect("an answer");
                client.advertised = answer["result"]["capabilities"]["tools"]["listChanged"] == true;
                client
                    .send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
                    .await;
                // Lets the subscriber read its first list.
                assert_eq!(client.next().await, None);
                client
            }

            async fn send(&mut self, message: Value) {
                let line = format!("{message}\n");
                self.writer.write_all(line.as_bytes()).await.expect("message sent");
            }

            /// `None` after 5 quiet (paused) seconds.
            async fn next(&mut self) -> Option<Value> {
                let line = tokio::time::timeout(Duration::from_secs(5), self.lines.next_line())
                    .await
                    .ok()?
                    .expect("pipe readable")
                    .expect("pipe open");
                Some(serde_json::from_str(&line).expect("one JSON-RPC message"))
            }

            /// How many list-changed notices come until none does.
            async fn notices(&mut self) -> usize {
                let mut notices = 0;
                while let Some(message) = self.next().await {
                    assert_eq!(message["method"], "notifications/tools/list_changed", "{message}");
                    notices += 1;
                }
                notices
            }
        }

        #[tokio::test(start_paused = true)]
        async fn a_client_hears_of_a_changed_guard_without_hotreload() {
            let (serving, switch, announcer) = guarded().await;
            let mut client = Client::connect(serving.reloader.server().clone()).await;

            switch.shut.store(true, Ordering::SeqCst);
            announcer.tools_changed();
            assert_eq!(client.notices().await, 1);

            let checks = switch.explain_checks.load(Ordering::SeqCst);
            announcer.tools_changed();
            assert_eq!(client.notices().await, 0, "its tools stayed the same");
            assert_eq!(
                switch.explain_checks.load(Ordering::SeqCst),
                checks + 1,
                "the guard was asked"
            );
        }

        #[tokio::test(start_paused = true)]
        async fn many_announcements_in_a_row_lead_to_few_checks() {
            let (serving, switch, announcer) = guarded().await;
            let mut client = Client::connect(serving.reloader.server().clone()).await;
            let before = switch.explain_checks.load(Ordering::SeqCst);

            for round in 0..100 {
                switch.shut.store(round % 2 == 0, Ordering::SeqCst);
                announcer.tools_changed();
                // Lets the server take each one.
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            switch.shut.store(true, Ordering::SeqCst);
            announcer.tools_changed();

            assert!(client.notices().await >= 1);
            let checks = switch.explain_checks.load(Ordering::SeqCst) - before;
            assert!((1..=2).contains(&checks), "{checks} checks");
        }

        #[tokio::test(start_paused = true)]
        async fn an_early_announcement_is_kept_until_the_server_takes_it() {
            let (serving, switch, _announcer) = guarded().await;
            let server = serving.reloader.server().clone();
            let mut client = Client::connect(server.clone()).await;
            let (announcer, tool_changes) = Announcer::new();

            switch.shut.store(true, Ordering::SeqCst);
            announcer.tools_changed();
            drop(announcer);
            assert_eq!(client.notices().await, 0);
            tokio::spawn(forward(tool_changes, server));

            assert_eq!(client.notices().await, 1);
        }

        #[tokio::test(start_paused = true)]
        async fn list_changes_are_advertised_only_while_a_guard_can_announce() {
            let switch = || Some(Arc::new(Switch::default()));
            let kept = || Some(Arc::default());
            let cases = [
                ("no extension", App::new("dbmcp", "0.0.0"), false),
                (
                    "neither",
                    App::new("dbmcp", "0.0.0").extension(Access::default()),
                    false,
                ),
                (
                    "a guard that drops the announcer",
                    App::new("dbmcp", "0.0.0").extension(Access {
                        guard: switch(),
                        kept: None,
                    }),
                    false,
                ),
                (
                    "an announcer without a guard",
                    App::new("dbmcp", "0.0.0").extension(Access {
                        guard: None,
                        kept: kept(),
                    }),
                    false,
                ),
                (
                    "both",
                    App::new("dbmcp", "0.0.0").extension(Access {
                        guard: switch(),
                        kept: kept(),
                    }),
                    true,
                ),
            ];
            for (case, app, advertised) in cases {
                let serving = start(app).await;
                let client = Client::connect(serving.reloader.server().clone()).await;
                assert_eq!(client.advertised, advertised, "{case}");
            }
        }
    }

    mod entries {
        use std::sync::{Arc, OnceLock};

        use dbmcp_config::{Entries, LoadOptions};
        use tokio::sync::watch;

        use super::announcements::start_with;
        use crate::follower::tests::name;
        use crate::reload::tests::reloading;
        use crate::{App, Extension, ExtensionInit, Hub};

        #[derive(Debug, Default)]
        struct Keeper(Arc<OnceLock<watch::Receiver<Arc<Entries>>>>);

        impl Extension for Keeper {
            type Config = ();

            async fn init(&mut self, init: ExtensionInit<()>, _: &mut Hub) -> Result<(), String> {
                self.0.set(init.entries).expect("init runs once");
                Ok(())
            }
        }

        #[tokio::test]
        async fn an_extension_sees_the_entries_of_each_applied_hotreload() {
            let dir = tempfile::tempdir().expect("temp dir");
            let file = dir.path().join("dbmcp.yaml");
            let yaml = "transport: http\nhttp:\n  port: 0\ndatabase:\n  backend: sqlite\n  name: ':memory:'\n";
            std::fs::write(&file, yaml).expect("write config");
            let env = dir.path().join(".env");
            std::fs::write(&env, "NAME=old\n").expect("write env file");
            let mut options = LoadOptions::default();
            options.config_files = vec![file];
            options.env_files = vec![env.clone()];
            let kept = Arc::default();
            let app = App::new("dbmcp", "0.0.0").extension(Keeper(Arc::clone(&kept)));
            let mut serving = start_with(app, options).await;
            let mut entries = kept.get().expect("init ran").clone();
            assert_eq!(name(&entries.borrow_and_update()).as_deref(), Some("old"));

            std::fs::write(&env, "NAME=new\n").expect("edit env file");
            reloading(&mut serving.reloader);
            serving.reloader.advance(None).await;

            assert!(entries.has_changed().expect("the app holds the sender"));
            assert_eq!(name(&entries.borrow_and_update()).as_deref(), Some("new"));
        }
    }
}
