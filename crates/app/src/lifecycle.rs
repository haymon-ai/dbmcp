//! [`run`]: the lifecycle loop, from the first load until the process ends.
//!
//! One loop owns the process. Its [`State`] is [`Starting`], [`Live`] or
//! [`End`]ed, and only the loop publishes the [`Status`]. A live process is
//! in one [`Step`]: up (running, reloading or retrying, the
//! [`reload::State`]), then draining, then closing. Each wait returns its own
//! type: [`Waited`] while running or retrying, [`Raced`] while a reload runs,
//! so a step sees only the inputs it asks for and no match needs an arm for an
//! input that cannot come.
//!
//! The loop runs each step inside `catch_unwind`. A step changes its state
//! only once it is done. A failed or panicked start step ends the process
//! [`Failed`], answered once. A panicked live step leaves the step it began
//! in, and what serves still drains and closes in order. A reload runs inside
//! its step, raced against the stop signal and the transport's end, so neither
//! waits for it; either drops it.
#![warn(clippy::wildcard_enum_match_arm)]

use std::convert::Infallible;
use std::io::Write as _;
use std::panic::{AssertUnwindSafe, resume_unwind};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use dbmcp_config::LoadOptions;
use dbmcp_mcp::Server;
use dbmcp_policy::Process;
use dbmcp_telemetry::{ExitReason, Telemetry};
use dbmcp_types::{Config, Transport, privacy};
use futures_util::FutureExt as _;
use futures_util::future::OptionFuture;
use rmcp::model::Implementation;
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, Interval};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::{debug, error, info, warn};

use crate::answer::{Answer, Stage};
use crate::app::Initialise;
use crate::catalog::Readiness;
use crate::contributions::Contributions;
use crate::error::{Cause, ErrorKind, SourceError};
use crate::follower::{Followed, Follower};
use crate::metrics::Metrics;
use crate::observers::Observers;
use crate::phase::{self, Conditions, Phase, Status};
use crate::reload::{self, Input, Origin, Refused, Reloaded, Reloader, Start, blocking};
use crate::sources::Sources;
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
async fn serve(app: &mut App, start: Start, contributions: Contributions) -> Result<(), ErrorKind> {
    drive(app, State::Starting(Starting::Building(Box::new(start), contributions))).await
}

/// Builds the sources and the transport; `Ok` once the transport listens.
///
/// Pools open on the first tool call, so the server starts with the database down.
async fn build(app: &App, mut start: Start, contributions: Contributions) -> Result<Serving, Box<Failed>> {
    let config = start.live.borrow().clone();
    let telemetry = dbmcp_telemetry::start(&config);
    // Bypass the subscriber so no log level hides the notice.
    if let Some(notice) = telemetry.notice() {
        let _ = writeln!(std::io::stderr().lock(), "{notice}");
    }

    let feed = start.feed.take();
    let model = start.model.take();
    let cataloged = feed.is_some();
    let configured = Arc::clone(&config);
    let load = move || {
        let spare = privacy::Config {
            model,
            ..privacy::Config::default()
        };
        let sources = || configured.sources.iter().filter_map(|source| source.privacy.as_ref());
        Process::new(sources().chain([&spare])).or_else(|error| {
            if cataloged {
                return Err(error);
            }
            let process = Process::new(sources())?;
            warn!("a broken source may need a restart once fixed: {error}");
            Ok(process)
        })
    };
    let process = match blocking(load).await {
        Ok(process) => Arc::new(process),
        Err(error) => return Err(Failed::built(SourceError::Privacy(error).into(), config, telemetry)),
    };
    let metrics = Metrics::new([]);
    let mut info = Implementation::new(app.name, app.version);
    info.description = app.description.map(Into::into);
    info.website_url = app.homepage.map(Into::into);
    let watching = config.hotreload && (!start.watched.is_empty() || start.stored.exists());
    let server = Server::new(info, Observers::new(metrics.clone(), &contributions), Vec::new());
    let mut server = contributions.guards(server);
    let tool_changes = start.tool_changes.clone();
    let announcing = contributions.guarded() && tool_changes.has_changed().is_ok();
    if watching || announcing || feed.is_some() {
        server = server.enable_tool_list_changed();
    }
    let (running, mounted) = (Arc::clone(&process), server.clone());
    let built = match feed {
        None => {
            let broken = std::mem::take(&mut start.broken);
            let sources = Sources::configured(&config.sources, broken, running, mounted, metrics).await;
            sources.map(|sources| (Origin::Config(sources), None))
        }
        Some(feed) => {
            let follower = Follower::start(feed, running, mounted, metrics).await;
            follower.map(|follower| (Origin::Catalog(follower.view()), Some(follower)))
        }
    };
    let (origin, follower) = match built {
        Ok(built) => built,
        Err(error) => return Err(Failed::built(error, config, telemetry)),
    };
    let readable = match app.readiness {
        Readiness::AnySource => None,
        Readiness::Catalog => follower.as_ref().map(|follower| follower.view().followed),
    };
    let mut reloader = Reloader::new(start, process, server.clone(), origin);
    reloader.started();

    // Installed before the transport starts, so a signal never takes the
    // OS default once a client can talk to the server.
    let shutdown: Signal = Box::pin(dbmcp_shutdown::signal());
    let drain = CancellationToken::new();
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
    Ok(Serving {
        transport: Some(transport),
        following: follower.map(|follower| Following::spawn(follower, drain.clone())),
        drain,
        shutdown: Some(shutdown),
        telemetry: Some(telemetry),
        ticks: watching.then(reload::ticks),
        contributions,
        reloader,
    })
}

/// Origin `server` over `config`'s transport until `drain` is cancelled or the transport ends.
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
    loop {
        let (phase, conditions) = state.status();
        phase::publish(&app.status, phase, conditions);
        let from = state.name();
        // A panic payload may quote values, so it is dropped unread.
        state = match state {
            State::Starting(starting) => {
                let reached = starting.stage();
                AssertUnwindSafe(starting.advance(app))
                    .catch_unwind()
                    .await
                    .unwrap_or_else(|_| {
                        error!(step = from, "a lifecycle step panicked");
                        Err(ErrorKind::Panicked)
                    })
                    .unwrap_or_else(|error| State::Ended(End::failed(error, reached)))
            }
            State::Live(mut live) => match AssertUnwindSafe(live.step()).catch_unwind().await {
                Ok(None) => State::Live(live),
                // What served drops here: server before tunnels.
                Ok(Some(served)) => State::Ended(End::from(served)),
                Err(_) => {
                    error!(step = live.step.name(), "a lifecycle step panicked");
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

/// Where the process is; private, so its names may change. [`Phase`] is the public view.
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
    Building(Box<Start>, Contributions),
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
    /// The sources serve: running, reloading or retrying.
    Up(reload::State),
    /// The transport drains its connections.
    Draining(Served),
    /// The pools and the extensions close beside the telemetry flush.
    Closing(Served),
}

/// What serves; fields drop in declaration order.
struct Serving {
    /// `None` once it ended.
    transport: Option<JoinHandle<Served>>,
    /// `None` without a catalog.
    following: Option<Following>,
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
    /// Holds the server, then the sources with the tunnels its pools connect through: last.
    reloader: Reloader,
}

struct Following {
    task: JoinHandle<()>,
    followed: watch::Receiver<Followed>,
    closing: TaskTracker,
}

impl Following {
    fn spawn(follower: Follower, stop: CancellationToken) -> Self {
        Self {
            followed: follower.view().followed,
            closing: follower.closing(),
            task: tokio::spawn(follower.follow(stop)),
        }
    }

    async fn close(self, server: &Server) {
        // It ends abnormally only by a panic, which cannot leave a swap half done.
        let _ = self.task.await;
        self.closing.close();
        tokio::join!(server.shutdown(), self.closing.wait());
    }
}

/// What a wait of running or retrying returns; `T` is its own timer's.
///
/// `Stop` ends serving: `Ok` for the stop signal, else how the transport ended.
#[derive(Debug)]
enum Waited<T> {
    Stop(Served),
    /// Only the status shows it.
    Followed,
    Input(Input<T>),
}

/// What a reload's wait returns.
#[derive(Debug)]
enum Raced {
    Stop(Served),
    Reloaded(Result<Reloaded, Refused>),
}

impl State {
    fn name(&self) -> &'static str {
        match self {
            Self::Starting(starting) => starting.name(),
            Self::Live(live) => live.step.name(),
            Self::Ended(End::Stopped) => "stopped",
            Self::Ended(End::Failed(_)) => "failed",
        }
    }

    /// The phase, and the conditions beside it.
    fn status(&self) -> (Phase, Conditions) {
        match self {
            Self::Starting(_) => (Phase::Starting, Conditions::default()),
            Self::Live(live) => (
                live.step.phase(),
                conditions(&live.step, live.serving.reloader.degraded()),
            ),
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
            Self::Building(start, _) => Stage::Building(start.live.borrow().clone()),
        }
    }

    async fn advance(self, app: &mut App) -> Result<State, ErrorKind> {
        Ok(match self {
            Self::Loading(options) => State::Starting(Self::Initialising(Box::new(app.load(*options).await?))),
            Self::Initialising(init) => {
                let (start, contributions) = app.initialise(*init).await?;
                State::Starting(Self::Building(Box::new(start), contributions))
            }
            Self::Building(start, contributions) => match build(app, *start, contributions).await {
                Ok(serving) => State::Live(Box::new(Live::up(serving))),
                Err(failed) => State::Ended(End::Failed(failed)),
            },
        })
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

/// The conditions beside the phase.
fn conditions(step: &Step, degraded: bool) -> Conditions {
    let (reload_pending, retry_at) = match step {
        Step::Up(reload::State::Running { .. }) | Step::Draining(_) | Step::Closing(_) => (false, None),
        Step::Up(reload::State::Reloading { .. }) => (true, None),
        Step::Up(reload::State::Retrying { retry, .. }) => (true, Some(retry.at)),
    };
    Conditions {
        reload_pending,
        degraded,
        retry_at,
    }
}

impl Live {
    /// Origin with no reload pending.
    fn up(serving: Serving) -> Self {
        Self {
            serving,
            step: Step::Up(reload::State::Running { pending: None }),
        }
    }

    /// Waits for what the step asks for and takes the transition.
    ///
    /// Returns how serving ended once the pools are closed. The step changes
    /// only at the end: a panic leaves the step it began in.
    async fn step(&mut self) -> Option<Served> {
        let Self { serving, step } = self;
        let next = match step {
            Step::Up(reload::State::Running { pending }) => {
                match serving
                    .wait(pending.is_some(), std::future::pending::<Infallible>())
                    .await
                {
                    Waited::Stop(stop) => serving.stop(stop),
                    Waited::Followed => return None,
                    Waited::Input(input) => Step::Up(serving.reloader.running(pending.as_ref(), input)),
                }
            }
            Step::Up(reload::State::Retrying { retry, pending }) => {
                match serving
                    .wait(pending.is_some(), tokio::time::sleep_until(retry.at))
                    .await
                {
                    Waited::Stop(stop) => serving.stop(stop),
                    Waited::Followed => return None,
                    Waited::Input(input) => Step::Up(serving.reloader.retrying(*retry, pending.as_ref(), input)),
                }
            }
            Step::Up(reload::State::Reloading { backoff }) => match serving.race().await {
                Raced::Stop(stop) => serving.stop(stop),
                Raced::Reloaded(reloaded) => Step::Up(serving.reloader.reloaded(&reloaded, *backoff)),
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
            Step::Up(_) => {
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
    /// The step as logged; private names, never a contract.
    const fn name(&self) -> &'static str {
        match self {
            Self::Up(reload::State::Running { .. }) => "running",
            Self::Up(reload::State::Reloading { .. }) => "reloading",
            Self::Up(reload::State::Retrying { .. }) => "retrying",
            Self::Draining(_) => "draining",
            Self::Closing(_) => "closing",
        }
    }

    const fn phase(&self) -> Phase {
        match self {
            Self::Up(_) => Phase::Serving,
            Self::Draining(_) | Self::Closing(_) => Phase::Stopping,
        }
    }
}

impl Serving {
    /// Waits for a stop, the transport's end, or an input of the reload: a
    /// check, a storage change, or `due`; while a file change is `pending`,
    /// the storage and `due` wait for it.
    async fn wait<T>(&mut self, pending: bool, due: impl Future<Output = T>) -> Waited<T> {
        let Self {
            transport,
            following,
            shutdown,
            ticks,
            reloader,
            ..
        } = self;
        let followed = OptionFuture::from(following.as_mut().map(|following| following.followed.changed()));
        let input = async {
            match ticks {
                Some(ticks) => reloader.wait(ticks, pending, due).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            biased;
            stopped = stopped(shutdown, transport) => Waited::Stop(stopped),
            Some(Ok(())) = followed => Waited::Followed,
            input = input => Waited::Input(input),
        }
    }

    /// Runs a reload, raced against a stop and the transport's end; either
    /// drops the reload, which awaits nothing after its swap.
    ///
    /// No check runs meanwhile: an edit made during the reload is seen at the
    /// next check, and a storage change after it.
    async fn race(&mut self) -> Raced {
        let Self {
            transport,
            shutdown,
            reloader,
            ..
        } = self;
        tokio::select! {
            biased;
            stopped = stopped(shutdown, transport) => Raced::Stop(stopped),
            reloaded = reloader.reload() => Raced::Reloaded(reloaded),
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
        let reloader = &self.reloader;
        let following = self.following.take();
        let close = async {
            let serving = async {
                match following {
                    Some(following) => following.close(&server).await,
                    None => server.shutdown().await,
                }
            };
            // Sources a reload replaced may still be closing.
            let closed = async { tokio::join!(serving, reloader.closed()) };
            if tokio::time::timeout_at(deadline, closed).await.is_ok() {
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
    Box::new(Live::up(Serving {
        transport,
        following: None,
        drain: CancellationToken::new(),
        shutdown: Some(Box::pin(stop.clone().cancelled_owned())),
        telemetry: None,
        ticks: Some(reload::ticks()),
        contributions: Arc::default(),
        reloader,
    }))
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
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use dbmcp_config::Document;
    use dbmcp_mcp::Outcome;
    use dbmcp_sql::ErrorKind;

    use crate::ReloadOutcome;
    use crate::contributions::Contributions;
    use crate::storage::{BoxFuture, Storage};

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
            super::serve(app, http_start(sources, storage), Contributions::default()),
        )
        .await
        .expect("fails before serving")
        .expect_err("the start fails")
    }

    fn http_start(
        sources: Vec<dbmcp_types::Source>,
        storage: Option<Box<dyn crate::storage::Storage>>,
    ) -> crate::reload::Start {
        use dbmcp_config::{LoadOptions, Sections};
        use dbmcp_types::{Config, LogLevel, Transport, http, telemetry};
        use tokio::sync::watch;

        use crate::check::Drafts;
        use crate::reload::{Start, Watched};
        use crate::storage::Stored;

        let config = Config {
            transport: Transport::Http,
            sources,
            http: Some(http::Config {
                host: http::Config::DEFAULT_HOST.into(),
                port: 0,
                allowed_origins: http::Config::default_allowed_origins(),
                allowed_hosts: http::Config::default_allowed_hosts(),
                auth_token: None,
                allow_unauthenticated: true,
            }),
            telemetry: Err(telemetry::Off::Mode),
            hotreload: storage.is_some(),
        };
        Start {
            drafts: Drafts::new(LoadOptions::default(), Vec::new(), Vec::new()),
            live: watch::Sender::new(Arc::new(config)),
            reloads: watch::Sender::new(None),
            tool_changes: watch::Sender::new(()).subscribe(),
            log_level: LogLevel::default(),
            sections: Sections::default(),
            extensions: Vec::new(),
            watched: Watched::new(&[]),
            stored: Stored::new(storage, Vec::new()),
            feed: None,
            broken: Vec::new(),
            model: None,
        }
    }

    #[derive(Debug)]
    struct Panicking;

    impl crate::storage::Storage for Panicking {
        fn load(&self) -> crate::storage::BoxFuture<'_, Result<Vec<dbmcp_config::Document>, String>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn changed(&mut self) -> crate::storage::BoxFuture<'_, bool> {
            Box::pin(async { panic!("the storage broke") })
        }
    }

    #[tokio::test]
    async fn a_panic_in_a_step_drains_closes_and_fails() {
        use crate::error::ErrorKind;

        let mut app = crate::App::new("dbmcp", "0.0.0");
        let start = http_start(vec![sqlite("default", None, None)], Some(Box::new(Panicking)));
        let ended = tokio::time::timeout(
            Duration::from_secs(10),
            super::serve(&mut app, start, Contributions::default()),
        )
        .await
        .expect("serving ends once a step panicked")
        .expect_err("serving fails");

        assert!(matches!(ended, ErrorKind::Panicked), "{ended:?}");
        assert_eq!(app.status.borrow().phase(), crate::Phase::Failed);
    }

    #[tokio::test]
    async fn built_sources_serve() {
        let mut app = crate::App::new("dbmcp", "0.0.0");
        let mut status = app.status.subscribe();
        let start = http_start(vec![sqlite("default", None, None)], None);
        let serving = tokio::spawn(async move { super::serve(&mut app, start, Contributions::default()).await });

        let served = tokio::time::timeout(Duration::from_secs(5), status.wait_for(|now| now.phase().serves())).await;
        serving.abort();

        served.expect("serves in time").expect("the app lives");
    }

    #[tokio::test]
    async fn a_failed_build_never_serves() {
        let mut app = crate::App::new("dbmcp", "0.0.0");

        failed_start(&mut app, vec![sqlite("default", None, Some(no_credentials()))], None).await;

        assert_eq!(app.status.borrow().phase(), crate::Phase::Failed);
    }

    /// Set for a child that runs one of the answered-once tests.
    const ANSWER_CHILD: &str = "DBMCP_APP_ANSWER_CHILD";

    /// Runs `test` again as a child for `case`, with a client's handshake on
    /// stdin, then checks it wrote `line` to stderr once and `answers` replies
    /// to stdout, which it returns.
    fn answered_once(test: &str, case: &str, line: &str, answers: usize) -> String {
        use std::io::Write as _;
        use std::process::{Command, Stdio};

        let mut child = Command::new(std::env::current_exe().expect("test binary path"))
            .args(["--exact", &format!("lifecycle::tests::{test}"), "--nocapture"])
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
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr);
        // A filter that matches no test also exits successfully.
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{case}: child failed: {stdout}{stderr}"
        );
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
        assert_eq!(app.status.borrow().phase(), crate::Phase::Failed);
    }

    #[derive(Debug)]
    struct PanickingLoad;

    impl Storage for PanickingLoad {
        fn load(&self) -> BoxFuture<'_, Result<Vec<Document>, String>> {
            Box::pin(async { panic!("the storage broke") })
        }

        fn changed(&mut self) -> BoxFuture<'_, bool> {
            Box::pin(std::future::pending())
        }
    }

    /// Panics as the build settles its first load.
    #[derive(Debug)]
    struct PanickingSettle;

    impl Storage for PanickingSettle {
        fn load(&self) -> BoxFuture<'_, Result<Vec<Document>, String>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn changed(&mut self) -> BoxFuture<'_, bool> {
            Box::pin(std::future::pending())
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
                "initialising" => app.extension(PanickingGuard),
                _ => app.storage(PanickingSettle),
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
            assert_eq!(app.status.borrow().phase(), crate::Phase::Failed);
            return;
        }
        // A whole line: the log says the same words.
        let line = format!("\n{}\n", ErrorKind::Panicked);
        for (case, answers) in [
            ("loading stdio", 1),
            ("checking stdio", 1),
            ("initialising stdio", 1),
            ("building stdio", 1),
            ("loading http", 0),
            ("checking http", 0),
            ("initialising http", 0),
            ("building http", 0),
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

        block_on(failed_start(
            &mut app,
            vec![sqlite("default", None, Some(no_credentials()))],
            None,
        ));

        assert_eq!(app.status.borrow().phase(), crate::Phase::Failed);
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

    /// `/readyz` before and during an outage of an empty catalog.
    async fn readiness(readiness: crate::Readiness) -> [bool; 2] {
        use crate::follower::tests::Fake;

        let fake = Fake::new(Vec::new());
        let port = crate::reload::tests::free_port();
        let mut options = dbmcp_config::LoadOptions::default();
        let yaml = format!("transport: http\nhttp:\n  port: {port}\n");
        options.documents = vec![Document::new("dbmcp.yaml", yaml)];
        let mut app = crate::App::new("dbmcp", "0.0.0")
            .catalog(fake.clone(), crate::Setup::Start)
            .readiness(readiness);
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
        ready
    }

    #[tokio::test]
    async fn an_app_whose_catalog_is_empty_serves_and_is_ready_once_it_can_be_read() {
        assert_eq!(readiness(crate::Readiness::Catalog).await, [true, false]);
        assert_eq!(readiness(crate::Readiness::AnySource).await, [false, false]);
    }

    #[tokio::test]
    async fn an_unreadable_catalog_fails_the_start_and_leaves_the_storage_unsettled() {
        use crate::follower::tests::{Fake, feed};

        let storage = Recording::default();
        let settled = Arc::clone(&storage.0);
        let mut start = http_start(Vec::new(), Some(Box::new(storage)));
        start.feed = Some(feed(Fake::default(), crate::Setup::Start));
        let mut app = crate::App::new("dbmcp", "0.0.0");

        let ended = super::serve(&mut app, start, Contributions::default()).await;

        assert!(matches!(ended, Err(crate::error::ErrorKind::Catalog(_))), "{ended:?}");
        assert!(settled.lock().expect("settled lock").is_empty());
    }

    #[derive(Debug, Default)]
    struct Recording(Arc<Mutex<Vec<ReloadOutcome>>>);

    impl Storage for Recording {
        fn load(&self) -> BoxFuture<'_, Result<Vec<Document>, String>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn changed(&mut self) -> BoxFuture<'_, bool> {
            Box::pin(std::future::pending())
        }

        fn settled(&self, outcome: &ReloadOutcome) {
            self.0.lock().expect("settled lock").push(outcome.clone());
        }
    }

    #[tokio::test]
    async fn a_start_that_built_its_sources_settles_the_storage_as_applied() {
        let storage = Recording::default();
        let settled = Arc::clone(&storage.0);
        let start = http_start(vec![sqlite("default", None, None)], Some(Box::new(storage)));
        let serving = tokio::spawn(async move {
            super::serve(&mut crate::App::new("dbmcp", "0.0.0"), start, Contributions::default()).await
        });

        for _ in 0..50 {
            if !settled.lock().expect("settled lock").is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        serving.abort();

        let applied = ReloadOutcome::Applied {
            pending_restart: Vec::new(),
            broken: Vec::new(),
        };
        assert_eq!(*settled.lock().expect("settled lock"), [applied]);
    }

    #[tokio::test]
    async fn a_start_whose_sources_fail_leaves_the_storage_unsettled() {
        let storage = Recording::default();
        let settled = Arc::clone(&storage.0);

        start_failure(
            vec![sqlite("default", None, Some(no_credentials()))],
            Some(Box::new(storage)),
        )
        .await;

        assert!(settled.lock().expect("settled lock").is_empty());
    }

    fn sqlite(
        id: &str,
        privacy: Option<dbmcp_types::privacy::Config>,
        ssh: Option<dbmcp_types::ssh::Config>,
    ) -> dbmcp_types::Source {
        use dbmcp_types::{Source, database};

        Source {
            id: id.to_owned(),
            database: database::Config {
                backend: database::Backend::Sqlite,
                name: Some(":memory:".into()),
                ..database::Config::default()
            },
            privacy,
            ssh,
        }
    }

    /// A bastion without credentials: starting its tunnel fails as SSH.
    fn no_credentials() -> dbmcp_types::ssh::Config {
        use dbmcp_types::ssh;

        ssh::Config {
            host: "bastion.invalid".into(),
            port: ssh::Config::DEFAULT_PORT,
            user: "ops".into(),
            password: None,
            key: None,
            key_passphrase: None,
            known_hosts: None,
            strict_host_key_checking: ssh::StrictHostKeyChecking::Yes,
            keepalive_interval: std::time::Duration::from_secs(ssh::Config::DEFAULT_KEEPALIVE_INTERVAL_SECS),
            local_port: None,
        }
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
                sqlite("sales", None, Some(no_credentials())),
                sqlite("crm", Some(bad_model), None),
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
        let two = start_failure(
            vec![
                sqlite("sales", None, Some(no_credentials())),
                sqlite("crm", None, Some(no_credentials())),
            ],
            None,
        )
        .await;
        let one = start_failure(vec![sqlite("default", None, Some(no_credentials()))], None).await;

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
        use dbmcp_types::{Source, database, ssh};
        use rmcp::model::Implementation;
        use tokio::sync::{Notify, OnceCell, oneshot};
        use tokio::task::JoinHandle;
        use tokio::time::Instant;
        use tokio_util::sync::CancellationToken;
        use tower::ServiceExt as _;

        use super::super::{End, Live, Served, State, Step, conditions, drive};
        use super::{http_start, no_credentials, sqlite};
        use crate::answer::Stage;
        use crate::contributions::{Contributions, contribution};
        use crate::error::ErrorKind;
        use crate::metrics::Metrics;
        use crate::phase::Phase;
        use crate::reload::{self, INTERVAL, Origin, Reloader, Retry};
        use crate::sources::Sources;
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
            let metrics = Metrics::new([]);
            let server = Server::new(Implementation::new("test", "0"), observer(metrics.clone()), Vec::new());
            let sources = Sources::configured(
                &config.sources,
                Vec::new(),
                Arc::clone(&process),
                server.clone(),
                metrics,
            );
            let sources = sources.await.expect("sources are set up");
            Reloader::new(start, process, server, Origin::Config(sources))
        }

        /// A live process over one in-memory SQLite source with `transport`, and the token that stops it.
        async fn live(transport: Option<JoinHandle<Served>>) -> (Box<Live>, CancellationToken) {
            let stop = CancellationToken::new();
            let reloader = reloader(vec![sqlite("default", None, None)], None).await;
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
            use crate::Setup;
            use crate::follower::Follower;
            use crate::follower::tests::{Fake, delta, feed, sqlite as listed};

            let fake = Fake::new(vec![listed("1", "one")]);
            let process = Arc::new(Process::new([]).expect("process builds"));
            let server = Server::new(Implementation::new("test", "0"), (), Vec::new());
            let feed = feed(fake.clone(), Setup::Start);
            let follower = Follower::start(feed, Arc::clone(&process), server.clone(), Metrics::new([])).await;
            let follower = follower.expect("the catalog is read");
            let origin = Origin::Catalog(follower.view());
            let reloader = Reloader::new(http_start(Vec::new(), None), process, server, origin);
            let stop = CancellationToken::new();
            let mut live = super::super::live(reloader, None, &stop);
            let following = super::super::Following::spawn(follower, live.serving.drain.clone());
            let (closing, mut state) = (following.closing.clone(), following.followed.clone());
            live.serving.following = Some(following);
            // The broken source tells when the change is in.
            let change = delta(vec![crate::follower::tests::broken("2", "two")], &["1"], 2);
            fake.push(Ok(change));
            state
                .wait_for(|now| !now.broken.is_empty())
                .await
                .expect("the catalog is followed");
            assert!(live.step().await.is_none(), "it only refreshes the status");
            assert!(matches!(live.step, Step::Up(_)) && live.serving.reloader.degraded());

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

        fn reloading() -> Step {
            Step::Up(reload::State::Reloading { backoff: None })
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
            live.step = Step::Up(reload::State::Retrying {
                retry: Retry::after(None),
                pending: None,
            });
            stop.cancel();

            live.step().await;

            assert!(matches!(live.step, Step::Draining(Ok(()))), "{:?}", live.step);
        }

        #[tokio::test(start_paused = true)]
        async fn a_stop_while_reloading_wins_and_keeps_the_running_config() {
            let (mut live, stop) = quiet(None).await;
            let running = live.serving.reloader.watched();
            live.step = reloading();
            stop.cancel();

            live.step().await;

            assert!(matches!(live.step, Step::Draining(Ok(()))), "{:?}", live.step);
            assert_eq!(live.serving.reloader.watched(), running);
        }

        #[tokio::test(start_paused = true)]
        async fn a_transport_ending_while_reloading_drains() {
            let (mut live, _stop) = quiet(Some(tokio::spawn(async { Ok(()) }))).await;
            live.step = reloading();

            live.step().await;

            assert!(matches!(live.step, Step::Draining(Ok(()))), "{:?}", live.step);
        }

        #[tokio::test]
        async fn a_concluded_reload_runs_again() {
            let (mut live, _stop) = quiet(None).await;
            let reloads = live.serving.reloader.reloads();
            live.step = reloading();

            live.step().await;

            assert!(
                matches!(live.step, Step::Up(reload::State::Running { pending: None })),
                "{:?}",
                live.step
            );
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

            async fn close(&self) {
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
                .remount(vec![Slot::Mount(Mount::new("default", Broken))])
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

            async fn close(&self) {
                self.0.lock().expect("events lock").push("close");
            }
        }

        /// Stops with a call running that ends after `release`; returns the events and the time taken.
        async fn stop_during_a_call(release: Duration) -> (Vec<&'static str>, Duration) {
            let events = Events::default();
            let (held, released) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
            let reloader = observed(vec![sqlite("default", None, None)], None, |_| Holding {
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
        async fn the_conditions_follow_the_step() {
            let retry = Retry::after(None);
            let retrying = Step::Up(reload::State::Retrying { retry, pending: None });
            let cases = [
                (Step::Up(reload::State::Running { pending: None }), false, None),
                (reloading(), true, None),
                (retrying, true, Some(retry.at)),
                (Step::Draining(Ok(())), false, None),
                (Step::Closing(Ok(())), false, None),
            ];

            for (step, reload_pending, retry_at) in cases {
                let conditions = conditions(&step, false);
                assert_eq!(conditions.reload_pending, reload_pending, "{step:?}");
                assert_eq!(conditions.retry_at, retry_at, "{step:?}");
                assert!(!conditions.degraded, "{step:?}");
            }
        }

        #[tokio::test(start_paused = true)]
        async fn an_armed_retry_waits_for_its_time() {
            let (mut live, _stop) = live(None).await;
            live.step = Step::Up(reload::State::Retrying {
                retry: Retry::after(None),
                pending: None,
            });
            let retrying = |step: &Step| matches!(step, Step::Up(reload::State::Retrying { .. }));

            tokio::select! {
                () = async { while retrying(&live.step) { live.step().await; } } => {
                    panic!("the retry ran early: {:?}", live.step);
                }
                () = tokio::time::sleep(INTERVAL / 2) => {}
            }
            assert!(retrying(&live.step), "{:?}", live.step);
            tokio::time::timeout(INTERVAL * 2, async {
                while retrying(&live.step) {
                    live.step().await;
                }
            })
            .await
            .expect("the retry runs once due");

            assert!(
                matches!(live.step, Step::Up(reload::State::Reloading { backoff: Some(_) })),
                "{:?}",
                live.step
            );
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
                id: "sales".into(),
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
            changed: bool,
        }

        impl Storage for Hanging {
            fn load(&self) -> BoxFuture<'_, Result<Vec<dbmcp_config::Document>, String>> {
                self.loading.notify_one();
                Box::pin(std::future::pending())
            }

            fn changed(&mut self) -> BoxFuture<'_, bool> {
                let first = !std::mem::replace(&mut self.changed, true);
                Box::pin(async move {
                    if !first {
                        std::future::pending::<()>().await;
                    }
                    true
                })
            }
        }

        #[tokio::test]
        async fn a_shutdown_during_a_reload_drops_it_and_stops() {
            let storage = Hanging::default();
            let loading = Arc::clone(&storage.loading);
            let reloader = reloader(vec![sqlite("default", None, None)], Some(Box::new(storage))).await;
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
            changed: bool,
            applied: Arc<AtomicBool>,
        }

        impl Storage for Settling {
            fn load(&self) -> BoxFuture<'_, Result<Vec<Document>, String>> {
                let replaced = "transport: http\nhttp:\n  port: 0\n  allow_unauthenticated: true\nprivacy:\n  mode: none\n\
                                sources:\n  sales:\n    database:\n      backend: sqlite\n      name: ':memory:'\n  \
                                crm:\n    database:\n      backend: sqlite\n      name: ':memory:'\n";
                Box::pin(async move { Ok(vec![Document::new("settings", replaced)]) })
            }

            fn changed(&mut self) -> BoxFuture<'_, bool> {
                let first = !std::mem::replace(&mut self.changed, true);
                Box::pin(async move {
                    if !first {
                        std::future::pending::<()>().await;
                    }
                    true
                })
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
            let reloader = reloader(vec![sqlite("default", None, None)], Some(Box::new(storage))).await;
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

        async fn start(mut app: App) -> Serving {
            let yaml = "hotreload: false\ntransport: http\nhttp:\n  port: 0\n\
                        database:\n  backend: sqlite\n  name: ':memory:'\n";
            let mut options = LoadOptions::default();
            options.documents = vec![Document::new("dbmcp.yaml", yaml)];
            let init = app.load(options).await.expect("the config loads");
            let (start, contributions) = app.initialise(init).await.expect("the extensions initialise");
            let Ok(serving) = build(&app, start, contributions).await else {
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
}
