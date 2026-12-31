//! [`Reloader`]: loads the config again and applies it; a broken source fails alone.
#![warn(clippy::wildcard_enum_match_arm)]

use std::collections::BTreeSet;
use std::convert::Infallible;
use std::fmt::Debug;
use std::hash::{BuildHasher as _, RandomState};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use dbmcp_config::{Loaded, Sections};
use dbmcp_mcp::Server;
use dbmcp_policy::Process;
use dbmcp_telemetry::ReloadError;
use dbmcp_types::{Config, LogLevel, http, telemetry};
use futures_util::FutureExt as _;
use sha2::{Digest as _, Sha256};
use tokio::sync::watch;
use tokio::time::{Instant, Interval, MissedTickBehavior};
use tracing::{info, warn};

use crate::check::{self, CheckError, Drafts};
use crate::extension::{Plugged, Reconfigure};
use crate::fleet::Fleet;
use crate::outcome::ReloadOutcome;
use crate::phase::Conditions;
use crate::sources::{Remounted, digest};
use crate::storage::Stored;

/// How often the lifecycle loop reads the config and env files.
pub(crate) const INTERVAL: Duration = Duration::from_secs(2);

/// Cap on the retry backoff, before jitter.
const RETRY_MAX: Duration = Duration::from_secs(60);

/// Time limit on one extension's [`Extension::reconfigure`](crate::Extension::reconfigure).
const RECONFIGURE_LIMIT: Duration = Duration::from_secs(10);

/// What the last load read, and how to load again.
pub(crate) struct Start {
    pub(crate) drafts: Drafts,
    pub(crate) live: watch::Sender<Arc<Config>>,
    pub(crate) reloads: watch::Sender<Option<ReloadOutcome>>,
    pub(crate) log_level: LogLevel,
    /// The ones the extensions run on: the start's, until an extension takes its own live.
    pub(crate) sections: Sections,
    /// In plug-in order.
    pub(crate) extensions: Vec<Box<dyn Plugged>>,
    pub(crate) watched: Watched,
    pub(crate) stored: Stored,
}

pub(crate) struct Reloader {
    start: Start,
    process: Arc<Process>,
    server: Server,
    fleet: Fleet,
    /// Sections whose commit panicked, maybe halfway: they count as changed until one succeeds.
    broken: BTreeSet<String>,
    state: State,
}

/// Where the reload is while the sources serve.
#[derive(Debug, PartialEq, Eq)]
enum State {
    /// Waits for a change.
    Running {
        /// What the last check of the watched files read, not yet confirmed by a second.
        pending: Option<Watched>,
    },
    Reloading {
        /// The backoff before jitter that led here; `None` after a fresh change.
        backoff: Option<Duration>,
    },
    /// A transient refusal waits for its next attempt.
    Retrying {
        retry: Retry,
        /// As in [`State::Running`]; while set, the attempt waits.
        pending: Option<Watched>,
    },
}

/// What a wait of [`State::Running`] or [`State::Retrying`] returns; `T` is its own timer's.
#[derive(Debug)]
enum Input<T> {
    /// A check of the watched files: their new contents, or `None` when unchanged.
    Checked(Option<Watched>),
    /// The storage has a new revision.
    Storage,
    /// The fleet's status may have changed.
    Status,
    Due(T),
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Reloaded {
    /// Empty for a catalog.
    sources: Remounted,
    /// Extension sections taken live, in plug-in order.
    reconfigured: Vec<String>,
    /// Extension sections that differ from the ones the extensions run on.
    pending_restart: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum Refused {
    #[error(transparent)]
    Check(#[from] CheckError),
    #[error("{} changed; only a restart applies it", .0.join(", "))]
    Restart(Vec<String>),
    /// The reason is value-free.
    #[error("extension: {0}")]
    Extension(String),
}

impl Refused {
    const fn kind(&self) -> ReloadError {
        match self {
            Self::Check(CheckError::Storage(_)) => ReloadError::Storage,
            Self::Check(_) => ReloadError::Load,
            Self::Restart(_) => ReloadError::Restart,
            Self::Extension(_) => ReloadError::Extension,
        }
    }

    fn pending_restart(&self) -> Option<&[String]> {
        match self {
            Self::Restart(keys) => Some(keys),
            Self::Check(_) | Self::Extension(_) => None,
        }
    }

    fn outcome(&self) -> ReloadOutcome {
        ReloadOutcome::Refused {
            kind: self.kind().as_str(),
            pending_restart: self.pending_restart().unwrap_or_default().to_vec(),
        }
    }

    /// Whether the same inputs may apply later: retried with backoff.
    fn transient(&self) -> bool {
        matches!(self, Self::Check(CheckError::Storage(_)))
    }
}

impl Reloader {
    pub(crate) fn new(start: Start, process: Arc<Process>, server: Server, fleet: Fleet) -> Self {
        Self {
            start,
            process,
            server,
            fleet,
            broken: BTreeSet::new(),
            state: State::Running { pending: None },
        }
    }

    /// The state as logged; private names, never a contract.
    pub(crate) const fn name(&self) -> &'static str {
        match self.state {
            State::Running { .. } => "running",
            State::Reloading { .. } => "reloading",
            State::Retrying { .. } => "retrying",
        }
    }

    /// The conditions beside the serving phase.
    pub(crate) fn conditions(&self) -> Conditions {
        let (reload_pending, retry_at) = match &self.state {
            State::Running { .. } => (false, None),
            State::Reloading { .. } => (true, None),
            State::Retrying { retry, .. } => (true, Some(retry.at)),
        };
        Conditions {
            reload_pending,
            degraded: self.degraded(),
            retry_at,
        }
    }

    /// Waits for what the state asks for, then takes one transition.
    ///
    /// Cancel-safe: the state changes only after the wait, and a drop during a
    /// reload drops the reload, which awaits nothing after its swap.
    pub(crate) async fn advance(&mut self, ticks: Option<&mut Interval>) {
        let next = match self.state {
            State::Running { ref pending } => {
                let held = pending.is_some();
                let input = self.wait(ticks, held, std::future::pending::<Infallible>()).await;
                let pending = self.take_pending();
                self.running(pending, input)
            }
            State::Retrying { retry, ref pending } => {
                let held = pending.is_some();
                let input = self.wait(ticks, held, tokio::time::sleep_until(retry.at)).await;
                let pending = self.take_pending();
                self.retrying(retry, pending, input)
            }
            State::Reloading { backoff } => {
                let reloaded = self.reload().await;
                self.reloaded(&reloaded, backoff)
            }
        };
        self.state = next;
    }

    pub(crate) fn server(&self) -> &Server {
        &self.server
    }

    pub(crate) fn fleet_mut(&mut self) -> &mut Fleet {
        &mut self.fleet
    }

    pub(crate) fn degraded(&self) -> bool {
        self.start.stored.degraded() || !self.broken.is_empty() || self.fleet.degraded()
    }

    /// Tells the storage how the start ended.
    pub(crate) fn started(&mut self) {
        self.start.stored.started(self.fleet.broken());
    }

    #[cfg(test)]
    pub(crate) fn sources(&self) -> &crate::sources::Sources {
        self.fleet.sources()
    }

    /// How the reloads ended, as the extensions see it.
    #[cfg(test)]
    pub(crate) fn reloads(&self) -> watch::Receiver<Option<ReloadOutcome>> {
        self.start.reloads.subscribe()
    }

    /// Waits for the next tick of `ticks`, a storage change, `due` or a change of the fleet's status.
    ///
    /// A changed file is reloaded once two checks in a row read it the same, so a half-written file is not applied.
    /// While a file change is `pending`, the storage and `due` wait for it.
    /// Without `ticks` (no hotreload), only the fleet's status comes.
    /// Dropped during a check, it loses only that check's read.
    async fn wait<T>(&mut self, ticks: Option<&mut Interval>, pending: bool, due: impl Future<Output = T>) -> Input<T> {
        let Some(ticks) = ticks else {
            self.fleet.changed().await;
            return Input::Status;
        };
        tokio::select! {
            _ = ticks.tick() => {
                let watched = self.watched();
                Input::Checked(blocking(move || watched.changed()).await)
            }
            () = self.start.stored.changed(), if !pending => Input::Storage,
            due = due, if !pending => Input::Due(due),
            () = self.fleet.changed() => Input::Status,
        }
    }

    fn running(&mut self, pending: Option<Watched>, input: Input<Infallible>) -> State {
        match input {
            Input::Checked(seen) => self.checked(pending.as_ref(), seen, |pending| State::Running { pending }),
            Input::Storage => State::Reloading { backoff: None },
            Input::Status => State::Running { pending },
            Input::Due(never) => match never {},
        }
    }

    fn retrying(&mut self, retry: Retry, pending: Option<Watched>, input: Input<()>) -> State {
        // A fresh change drops the backoff.
        match input {
            Input::Checked(seen) => self.checked(pending.as_ref(), seen, |pending| State::Retrying { retry, pending }),
            Input::Storage => State::Reloading { backoff: None },
            Input::Status => State::Retrying { retry, pending },
            Input::Due(()) => State::Reloading {
                backoff: Some(retry.delay),
            },
        }
    }

    fn take_pending(&mut self) -> Option<Watched> {
        match &mut self.state {
            State::Running { pending } | State::Retrying { pending, .. } => pending.take(),
            State::Reloading { .. } => None,
        }
    }

    /// Reloads once two checks in a row read the same new contents; else waits with `waiting`.
    fn checked(
        &mut self,
        pending: Option<&Watched>,
        seen: Option<Watched>,
        waiting: impl FnOnce(Option<Watched>) -> State,
    ) -> State {
        let Some(seen) = seen else {
            return waiting(None);
        };
        if pending != Some(&seen) {
            return waiting(Some(seen));
        }
        self.see(seen);
        State::Reloading { backoff: None }
    }

    /// Reports how a reload ended, then retries a transient refusal.
    fn reloaded(&mut self, reloaded: &Result<Reloaded, Refused>, backoff: Option<Duration>) -> State {
        let retry = reloaded
            .as_ref()
            .is_err_and(Refused::transient)
            .then(|| Retry::after(backoff));
        self.conclude(reloaded, retry.as_ref().map(Retry::wait));
        retry.map_or(State::Running { pending: None }, |retry| State::Retrying {
            retry,
            pending: None,
        })
    }

    /// The watched files' contents as last read.
    pub(crate) fn watched(&self) -> Watched {
        self.start.watched.clone()
    }

    /// Takes `seen` as read.
    fn see(&mut self, seen: Watched) {
        self.start.watched = seen;
    }

    /// Reports and logs how a reload ended; `retry_in` is set for a retried refusal.
    fn conclude(&mut self, reloaded: &Result<Reloaded, Refused>, retry_in: Option<Duration>) {
        dbmcp_telemetry::record_reload(reloaded.as_ref().err().map(Refused::kind));
        let broken = self.fleet.broken();
        self.report(
            reloaded
                .as_ref()
                .map_or_else(Refused::outcome, |reloaded| ReloadOutcome::Applied {
                    pending_restart: reloaded.pending_restart.clone(),
                    broken: broken.clone(),
                }),
        );
        match (reloaded, retry_in) {
            (Ok(reloaded), _) => {
                info!(
                    outcome = "applied",
                    added = ?reloaded.sources.added,
                    changed = ?reloaded.sources.changed,
                    removed = ?reloaded.sources.removed,
                    broken = (!broken.is_empty()).then(|| tracing::field::debug(&broken)),
                    reconfigured = (!reloaded.reconfigured.is_empty())
                        .then(|| tracing::field::debug(&reloaded.reconfigured)),
                    "Config reloaded."
                );
                if !reloaded.pending_restart.is_empty() {
                    warn!(
                        pending_restart = ?reloaded.pending_restart,
                        "{} changed; only a restart applies it",
                        reloaded.pending_restart.join(", ")
                    );
                }
            }
            (Err(refused), Some(wait)) => warn!(
                outcome = "refused",
                kind = refused.kind().as_str(),
                retry_in_s = wait.as_secs(),
                "config reload refused, keeping the running sources and retrying in {}s: {refused}",
                wait.as_secs()
            ),
            (Err(refused), None) => warn!(
                outcome = "refused",
                kind = refused.kind().as_str(),
                pending_restart = refused.pending_restart().map(tracing::field::debug),
                "config reload refused, keeping the running sources: {refused}"
            ),
        }
    }

    /// Tells the extensions, and the storage until its last load applies.
    fn report(&mut self, outcome: ReloadOutcome) {
        self.start.stored.settled(&outcome);
        self.start.reloads.send_replace(Some(outcome));
    }

    /// Loads the config again and applies it; a source that cannot serve fails alone.
    ///
    /// On error the watched contents read before the load stay, so an edit
    /// made during it is seen at the next tick.
    async fn reload(&mut self) -> Result<Reloaded, Refused> {
        let documents = self.start.stored.documents().await.map_err(CheckError::Storage)?;
        let checked = self.start.drafts.load(documents, Arc::clone(&self.process)).await;
        for warning in check::warnings(&checked) {
            warn!("{warning}");
        }
        let (loaded, sections) = checked?;
        let changed = self.changed(&sections);
        let mut restart = self.restart_only(&loaded);
        if !restart.is_empty() {
            restart.extend(changed);
            return Err(Refused::Restart(restart));
        }
        let config = Arc::new(loaded.config);
        let prepared = prepare(&self.start.extensions, &sections, &changed, &config).await?;

        // Await nothing after the swap, so a stop cannot leave it half applied.
        let (watched, files) = (self.start.watched.clone(), loaded.files.clone());
        let watched = blocking(move || watched.follow(&files)).await;
        let mut reloaded = Reloaded {
            sources: self.fleet.apply(&config.sources, loaded.broken, loaded.entries),
            ..Reloaded::default()
        };
        self.reconfigure(prepared, &sections, &mut reloaded);

        self.start.watched = watched;
        self.start.live.send_replace(config);
        self.start.log_level = loaded.log_level;
        Ok(reloaded)
    }

    /// The extension sections that differ from the running or are broken, sorted.
    fn changed(&self, sections: &Sections) -> Vec<String> {
        let changed = sections.changed(&self.start.sections);
        let names: BTreeSet<String> = changed.into_iter().chain(self.broken.iter().cloned()).collect();
        names.into_iter().collect()
    }

    /// Runs the `prepared` commits; a panicking one leaves its sections pending a restart.
    fn reconfigure(&mut self, prepared: Vec<Prepared>, sections: &Sections, reloaded: &mut Reloaded) {
        for (extension, names, commit) in prepared {
            if catch_unwind(AssertUnwindSafe(commit)).is_err() {
                warn!("{extension} panicked taking its config live");
                self.broken.extend(names);
                continue;
            }
            for name in &names {
                self.start.sections.replace(name, sections);
                self.broken.remove(name);
            }
            reloaded.reconfigured.extend(names);
        }
        reloaded.pending_restart = self.changed(sections);
        // A commit may change what a guard allows.
        if !reloaded.reconfigured.is_empty() {
            self.server.tool_list_changed();
        }
    }

    fn restart_only(&self, loaded: &Loaded) -> Vec<String> {
        let old = self.start.live.borrow();
        let (old, new) = (&**old, &loaded.config);
        let http_of = |config: &Config| digest(&config.http, config.http.iter().flat_map(http::Config::secrets));
        let telemetry_of = |config: &Config| {
            digest(
                &config.telemetry,
                config.telemetry.iter().flat_map(telemetry::Config::secrets),
            )
        };
        let changes = [
            ("transport", old.transport != new.transport),
            ("http", http_of(old) != http_of(new)),
            ("telemetry", telemetry_of(old) != telemetry_of(new)),
            ("log_level", self.start.log_level != loaded.log_level),
            ("hotreload", old.hotreload != new.hotreload),
            (
                "privacy.model",
                new.sources
                    .iter()
                    .filter_map(|source| source.privacy.as_ref())
                    .any(|privacy| !self.process.loaded(privacy))
                    || self.fleet.remodels(&loaded.entries),
            ),
        ];
        changes
            .into_iter()
            .filter(|(_, changed)| *changed)
            .map(|(key, _)| key.to_owned())
            .collect()
    }
}

/// An extension's type name, its changed sections and what takes them live.
type Prepared = (&'static str, Vec<String>, Box<dyn FnOnce() + Send>);

/// Asks each extension that owns a `changed` section to prepare it, in plug-in
/// order; leaves out those that need a restart.
async fn prepare(
    extensions: &[Box<dyn Plugged>],
    sections: &Sections,
    changed: &[String],
    config: &Arc<Config>,
) -> Result<Vec<Prepared>, Refused> {
    let mut prepared = Vec::new();
    if changed.is_empty() {
        return Ok(prepared);
    }
    for extension in extensions {
        let schema = extension.schema();
        let owned = |name: &&String| schema["properties"].get(name.as_str()).is_some();
        let names: Vec<String> = changed.iter().filter(owned).cloned().collect();
        if names.is_empty() {
            continue;
        }
        let name = extension.name();
        let asked = AssertUnwindSafe(extension.reconfigure(sections, Arc::clone(config))).catch_unwind();
        let answer = match tokio::time::timeout(RECONFIGURE_LIMIT, asked).await {
            Ok(Ok(answer)) => answer,
            // The payload may quote values, so it is dropped unread.
            Ok(Err(_)) => Err(format!("`{name}` panicked preparing its config")),
            Err(_) => Err(format!(
                "`{name}` did not prepare its config within {}s",
                RECONFIGURE_LIMIT.as_secs()
            )),
        };
        if let Reconfigure::Commit(commit) = answer.map_err(Refused::Extension)? {
            prepared.push((name, names, commit));
        }
    }
    Ok(prepared)
}

/// A transient refusal's next attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Retry {
    /// When it runs.
    at: Instant,
    /// Backoff before jitter.
    delay: Duration,
}

impl Retry {
    /// The attempt after one with backoff `previous`.
    fn after(previous: Option<Duration>) -> Self {
        let delay = previous.map_or(INTERVAL, |previous| (previous * 2).min(RETRY_MAX));
        Self {
            at: Instant::now() + jittered(delay),
            delay,
        }
    }

    /// The time left until the attempt.
    fn wait(&self) -> Duration {
        self.at.saturating_duration_since(Instant::now())
    }
}

/// Ticks each [`INTERVAL`], the first at once; a late tick delays the ones after it.
pub(crate) fn ticks() -> Interval {
    let mut ticks = tokio::time::interval(INTERVAL);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    ticks
}

/// `delay` plus up to a quarter more, so instances refused together do not retry together.
fn jittered(delay: Duration) -> Duration {
    let random = RandomState::new().hash_one(());
    let fraction = f64::from(u32::try_from(random >> 32).unwrap_or(u32::MAX)) / f64::from(u32::MAX);
    delay + (delay / 4).mul_f64(fraction)
}

/// SHA-256 of each file a load read; `None` when unreadable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Watched(Vec<(PathBuf, Option<[u8; 32]>)>);

impl Watched {
    pub(crate) fn new(files: &[PathBuf]) -> Self {
        Self(files.iter().map(|path| (path.clone(), contents(path))).collect())
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The files' contents now, if any changed or became unreadable.
    ///
    /// Compares contents, not timestamps: a same-size edit within one
    /// timestamp tick still counts.
    fn changed(&self) -> Option<Self> {
        let now = Self(self.0.iter().map(|(path, _)| (path.clone(), contents(path))).collect());
        (now != *self).then_some(now)
    }

    /// `files`, reusing the contents read before the load, so an edit during it reloads again.
    fn follow(&self, files: &[PathBuf]) -> Self {
        let read = |path: &PathBuf| {
            self.0
                .iter()
                .find(|(seen, _)| seen == path)
                .map_or_else(|| contents(path), |(_, noted)| *noted)
        };
        Self(files.iter().map(|path| (path.clone(), read(path))).collect())
    }
}

/// Runs `work` on the blocking pool, off the async workers; a panic in it resumes here.
pub(crate) async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|error| std::panic::resume_unwind(error.into_panic()))
}

fn contents(path: &Path) -> Option<[u8; 32]> {
    std::fs::read(path).ok().map(|bytes| Sha256::digest(bytes).into())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::{Arc, Mutex};

    use dbmcp_config::{Configuration, Document, Entries, LoadOptions, Sections, load, load_with};
    use dbmcp_mcp::Server;
    use dbmcp_policy::Process;
    use dbmcp_telemetry::ReloadError;
    use dbmcp_testing::log::Capture;
    use dbmcp_testing::net::{free_port, is_free};
    use dbmcp_types::{Config, LogLevel};
    use futures_util::FutureExt as _;
    use rmcp::model::Implementation;
    use schemars::JsonSchema;
    use serde::Deserialize;
    use serde_json::Value;
    use tempfile::TempDir;
    use tokio::sync::watch;
    use tokio::time::Interval;
    use tokio_util::sync::CancellationToken;
    use tracing::instrument::WithSubscriber as _;

    use super::{INTERVAL, Input, RETRY_MAX, Refused, Reloaded, Reloader, Retry, Start, State, Watched};
    use crate::check::{CheckError, Drafts};
    use crate::extension::{Extension, Plugged, Reconfigure, plug};
    use crate::fleet::Fleet;
    use crate::metrics::Metrics;
    use crate::outcome::ReloadOutcome;
    use crate::phase::Conditions;
    use crate::sources::Remounted;
    use crate::sources::tests::{call, http_config, keys, tools};
    use crate::storage::tests::{Polled, digest, stored};
    use crate::storage::{BoxFuture, Storage, Stored};

    pub(crate) const APPLIED: ReloadOutcome = ReloadOutcome::Applied {
        pending_restart: Vec::new(),
        broken: Vec::new(),
    };

    impl Start {
        /// A start serving `config`, with no extension, watched file or storage.
        pub(crate) fn for_test(config: Config) -> Self {
            Self {
                drafts: Drafts::new(LoadOptions::default(), Vec::new(), Vec::new()),
                live: watch::Sender::new(Arc::new(config)),
                reloads: watch::Sender::new(None),
                log_level: LogLevel::default(),
                sections: Sections::default(),
                extensions: Vec::new(),
                watched: Watched::new(&[]),
                stored: Stored::new(None, Vec::new(), None),
            }
        }
    }

    struct Fixture {
        dir: TempDir,
        server: Server,
        reloader: Reloader,
        metrics: Metrics,
    }

    impl Fixture {
        async fn start(yaml: &str) -> Self {
            Self::extended(yaml, Vec::new()).await
        }

        async fn extended(yaml: &str, extensions: Vec<Box<dyn Plugged>>) -> Self {
            let dir = tempfile::tempdir().expect("temp dir");
            std::fs::write(dir.path().join("dbmcp.yaml"), yaml).expect("write config");
            let mut options = LoadOptions::default();
            options.config_files = vec!["dbmcp.yaml".into()];
            options.working_dir = dir.path().to_path_buf();
            let fragments: Vec<_> = extensions.iter().map(|extension| extension.schema()).collect();
            options.isolates = true;
            let (loaded, sections) = load_with(&options, &fragments).expect("config loads");
            let configured = &loaded.config.sources;
            let process = Arc::new(
                Process::new(configured.iter().filter_map(|source| source.privacy.as_ref())).expect("process builds"),
            );
            let metrics = Metrics::default();
            let server = Server::new(Implementation::new("test", "0"), metrics.clone(), Vec::new());
            let fleet = Fleet::start(
                None,
                watch::Sender::new(Arc::new(loaded.entries)),
                configured,
                loaded.broken,
                Arc::clone(&process),
                server.clone(),
                metrics.clone(),
            );
            let fleet = fleet.await.expect("a source is set up");
            let start = Start {
                drafts: Drafts::new(
                    options,
                    fragments,
                    extensions.iter().map(|extension| extension.checker()).collect(),
                ),
                watched: Watched::new(&loaded.files),
                log_level: loaded.log_level,
                sections,
                extensions,
                ..Start::for_test(loaded.config)
            };
            let reloader = Reloader::new(start, process, server.clone(), fleet);
            Self {
                dir,
                server,
                reloader,
                metrics,
            }
        }

        async fn reload(&mut self, yaml: &str) -> Result<Reloaded, Refused> {
            if let Some(seen) = edit(&self.dir, &self.reloader, yaml) {
                self.reloader.see(seen);
            }
            self.reloader.reload().await
        }

        async fn read(&self, tool: &str) -> Value {
            let server = self.server.clone();
            let router = crate::http::router(move || server.clone(), &http_config(0), &CancellationToken::new());
            let params = serde_json::json!({ "name": tool, "arguments": { "query": "SELECT 1" } });
            call(&router, "tools/call", &params.to_string()).await
        }
    }

    #[tokio::test]
    async fn a_reload_leaves_the_sources_of_a_catalog_alone_and_names_the_broken() {
        use crate::catalog::Setup;
        use crate::follower::tests::{Fake, broken, feed, sqlite as listed};

        let dir = tempfile::tempdir().expect("temp dir");
        let file = dir.path().join("dbmcp.yaml");
        std::fs::write(&file, "transport: http\n").expect("write config");
        let mut options = LoadOptions::default();
        options.config_files = vec![file.clone()];
        let env = dir.path().join(".env");
        std::fs::write(&env, "NAME=old\n").expect("write env file");
        options.env_files = vec![env.clone()];
        options.catalog = true;
        let mut start = Fixture::start(&sqlite(&["unused"])).await.reloader.start;
        let loaded = load(&options).expect("config loads");
        start.drafts = Drafts::new(options, Vec::new(), Vec::new());
        start.live = watch::Sender::new(Arc::new(loaded.config));
        let server = Server::new(Implementation::new("test", "0"), (), Vec::new());
        let process = Arc::new(Process::new([]).expect("process builds"));
        let metrics = Metrics::default();
        let fake = Fake::new(vec![listed("1", "one"), broken("2", "two")]);
        let entries = watch::Sender::new(Arc::new(loaded.entries));
        let mut live = entries.subscribe();
        let fleet = Fleet::start(
            Some(feed(fake.clone(), Setup::FirstCall)),
            entries,
            &[],
            Vec::new(),
            Arc::clone(&process),
            server.clone(),
            metrics,
        )
        .await
        .expect("the catalog is read");
        let mut reloader = Reloader::new(start, process, server.clone(), fleet);
        let before = tools(&server).await;
        assert!(before.contains(&"one_read".to_owned()), "{before:?}");

        std::fs::write(&env, "NAME=new\n").expect("edit env file");
        let ended = reloader.reload().await;
        reloader.reloaded(&ended, None);
        reloader.fleet_mut().step().await;

        assert_eq!(tools(&server).await, before);
        assert_eq!(
            fake.names(),
            ["old", "new"],
            "the catalog is read again with the new variables"
        );
        assert_eq!(name(&live.borrow_and_update()).as_deref(), Some("new"));
        let applied = ReloadOutcome::Applied {
            pending_restart: Vec::new(),
            broken: vec!["two".to_owned()],
        };
        assert_eq!(*reloader.reloads().borrow(), Some(applied));

        fake.holds(vec![listed("1", "one"), listed("2", "two")], 1);
        reloader.reload().await.expect("reload applies");
        reloader.fleet_mut().step().await;
        assert_eq!(fake.names(), ["old", "new", "new"], "a broken source is checked again");
        assert!(!reloader.fleet_mut().degraded(), "the source recovered");
        assert!(!live.has_changed().expect("open"), "the entries stayed the same");

        fake.asked();
        std::fs::write(&file, "# edited\ntransport: http\n").expect("edit config");
        reloader.reload().await.expect("reload applies");
        reloader.fleet_mut().step().await;
        assert_eq!(fake.names(), ["old", "new", "new"], "no entry depends on the change");
        assert_eq!(fake.asked(), [1], "only the changes are read");
        assert!(!live.has_changed().expect("open"), "no entry depends on the change");

        std::fs::write(&env, "NAME=newer\n").expect("edit env file");
        reloader.reload().await.expect("reload applies");
        reloader.reload().await.expect("reload applies");
        reloader.fleet_mut().step().await;
        assert_eq!(
            fake.names(),
            ["old", "new", "new", "newer"],
            "a reload without news keeps the read that is due"
        );

        std::fs::write(&file, "transport: http\nprivacy:\n  model: /nonexistent/ner\n").expect("edit config");
        let refused = reloader.reload().await.expect_err("a restart could not load it either");
        assert!(
            matches!(refused, Refused::Check(CheckError::Model { .. })),
            "{refused:?}"
        );

        let other = dir.path().join("other");
        std::fs::create_dir(&other).expect("model dir");
        crate::check::model_files(&other);
        std::fs::write(&file, "transport: http\nprivacy:\n  model: other\n").expect("edit config");
        let refused = reloader.reload().await.expect_err("the model loads only at the start");
        assert_eq!(refused.pending_restart(), Some(&["privacy.model".to_owned()][..]));
        assert_eq!(name(&live.borrow_and_update()).as_deref(), Some("newer"));
    }

    #[tokio::test]
    async fn a_reload_hands_on_the_entries_its_sources_are_served_with() {
        let yaml = "database:\n  backend: sqlite\n  name: ':memory:'\n";
        let dir = tempfile::tempdir().expect("temp dir");
        let file = dir.path().join("dbmcp.yaml");
        std::fs::write(&file, yaml).expect("write config");
        let env = dir.path().join(".env");
        std::fs::write(&env, "NAME=old\n").expect("write env file");
        let mut options = LoadOptions::default();
        options.config_files = vec![file.clone()];
        options.env_files = vec![env.clone()];
        let loaded = load(&options).expect("config loads");
        let configured = &loaded.config.sources;
        let process = Arc::new(
            Process::new(configured.iter().filter_map(|source| source.privacy.as_ref())).expect("process builds"),
        );
        let server = Server::new(Implementation::new("test", "0"), (), Vec::new());
        let entries = watch::Sender::new(Arc::new(loaded.entries.clone()));
        let mut live = entries.subscribe();
        let fleet = Fleet::start(
            None,
            entries,
            configured,
            loaded.broken,
            Arc::clone(&process),
            server.clone(),
            Metrics::default(),
        );
        let fleet = fleet.await.expect("a source is set up");
        let start = Start {
            drafts: Drafts::new(options, Vec::new(), Vec::new()),
            ..Start::for_test(loaded.config)
        };
        let mut reloader = Reloader::new(start, process, server, fleet);

        std::fs::write(&file, format!("# edited\n{yaml}")).expect("edit config");
        reloader.reload().await.expect("reload applies");
        assert!(!live.has_changed().expect("open"), "no entry depends on the change");

        std::fs::write(&env, "NAME=new\n").expect("edit env file");
        reloader.reload().await.expect("reload applies");
        assert!(live.has_changed().expect("open"));
        assert_eq!(name(&live.borrow_and_update()).as_deref(), Some("new"));

        std::fs::write(&env, "NAME=refused\n").expect("edit env file");
        std::fs::write(&file, format!("log_level: debug\n{yaml}")).expect("edit config");
        reloader.reload().await.expect_err("the log level needs a restart");
        assert!(
            !live.has_changed().expect("open"),
            "a refused reload serves nothing new"
        );
        assert_eq!(name(&live.borrow()).as_deref(), Some("new"));
    }

    /// The database name an entry of `${NAME}` gets from `entries`.
    pub(crate) fn name(entries: &Entries) -> Option<String> {
        let entry = serde_json::json!({ "database": { "backend": "sqlite", "name": "${NAME}" } });
        let (source, _) = entries
            .check("env", &entry, &std::collections::BTreeMap::new())
            .expect("the entry is valid");
        source.database.name
    }

    /// Adds `storage`, as after a start that applied its documents.
    fn store(reloader: &mut Reloader, storage: impl Storage) {
        let revision = storage.revision().now_or_never().expect("ready").ok();
        reloader.start.stored = stored(storage, revision);
    }

    /// Sleeps `period` on the paused clock, then real time: SQLite connects on its own thread.
    async fn tick(period: std::time::Duration) {
        tokio::time::sleep(period).await;
        super::blocking(|| std::thread::sleep(std::time::Duration::from_millis(100))).await;
    }

    fn sqlite(ids: &[&str]) -> String {
        let entries = ids
            .iter()
            .map(|id| format!("  {id}:\n    database:\n      backend: sqlite\n      name: ':memory:'\n"))
            .collect::<Vec<_>>()
            .concat();
        format!("sources:\n{entries}")
    }

    #[tokio::test]
    async fn a_reload_reports_how_the_sources_were_remounted() {
        let mut fixture = Fixture::start(&sqlite(&["sales", "crm"])).await;

        let reloaded = fixture
            .reload(&sqlite(&["sales", "crm", "hr"]))
            .await
            .expect("reload applies");

        assert_eq!(
            reloaded,
            Reloaded {
                sources: Remounted {
                    added: keys(&["hr"]),
                    kept: keys(&["sales", "crm"]),
                    ..Remounted::default()
                },
                ..Reloaded::default()
            }
        );
        assert!(tools(&fixture.server).await.contains(&"hr_read".to_owned()));
    }

    #[tokio::test]
    async fn a_broken_file_keeps_the_running_sources_until_fixed() {
        let mut fixture = Fixture::start(&sqlite(&["sales"])).await;

        let refused = fixture
            .reload("sources: [\n")
            .await
            .expect_err("a broken file is refused");
        assert!(matches!(refused, Refused::Check(CheckError::Load(_))), "{refused:?}");
        assert_eq!(tools(&fixture.server).await, ["explain", "objects", "read"]);

        fixture
            .reload(&sqlite(&["sales", "crm"]))
            .await
            .expect("the fixed file applies");
        assert!(tools(&fixture.server).await.contains(&"crm_read".to_owned()));
    }

    #[tokio::test]
    async fn extensions_see_applied_reloads_only() {
        let mut fixture = Fixture::start(&sqlite(&["sales"])).await;
        let mut live = fixture.reloader.start.live.subscribe();
        let model = fixture.dir.path().join("ner");
        std::fs::create_dir(&model).expect("model dir");
        crate::check::model_files(&model);
        let needs_model = format!(
            "privacy:\n  mode: full\n  model: {}\n{}",
            model.display(),
            sqlite(&["sales", "crm", "hr"])
        );

        fixture
            .reload(&sqlite(&["sales", "crm"]))
            .await
            .expect("reload applies");
        assert!(live.has_changed().expect("sender alive"));
        let ids_seen = live
            .borrow_and_update()
            .sources
            .iter()
            .map(|source| source.id.to_string())
            .collect::<Vec<_>>();
        assert_eq!(ids_seen, keys(&["sales", "crm"]));

        fixture
            .reload(&needs_model)
            .await
            .expect_err("the model needs a restart");
        assert!(!live.has_changed().expect("sender alive"), "nothing sent");
    }

    #[tokio::test]
    async fn a_restart_only_change_refuses_the_whole_reload() {
        let http = |token: &str| format!("transport: http\nhttp:\n  auth_token: {token}\n");
        let header = |value: &str| {
            format!(
                "telemetry:\n  mode: otlp\n  endpoint: https://collector.example\n  headers:\n    x-api-key: {value}\n"
            )
        };
        let cases = [
            (String::new(), "transport: http\n".to_owned(), vec!["transport", "http"]),
            (String::new(), "log_level: debug\n".to_owned(), vec!["log_level"]),
            (String::new(), "hotreload: false\n".to_owned(), vec!["hotreload"]),
            (String::new(), "telemetry:\n  mode: log\n".to_owned(), vec!["telemetry"]),
            (http("old-token-0123456789"), http("new-token-0123456789"), vec!["http"]),
            (header("old-key"), header("new-key"), vec!["telemetry"]),
        ];
        for (old, setting, keys) in cases {
            let mut fixture = Fixture::start(&format!("{old}{}", sqlite(&["sales"]))).await;

            let refused = fixture
                .reload(&format!("{setting}{}", sqlite(&["sales", "crm"])))
                .await
                .expect_err(&setting);

            assert!(
                matches!(&refused, Refused::Restart(changed) if *changed == keys),
                "{refused:?}"
            );
            assert_eq!(
                tools(&fixture.server).await,
                ["explain", "objects", "read"],
                "{setting}"
            );
        }
    }

    #[derive(Debug, Deserialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    struct Greeting {
        greeting: Option<u8>,
    }

    impl Configuration for Greeting {
        fn validate(&self, errors: &mut Vec<String>) {
            if self.greeting == Some(0) {
                errors.push("greeting: must not be zero".to_owned());
            }
        }
    }

    #[derive(Debug)]
    struct Greeter;

    impl Extension for Greeter {
        type Config = Greeting;
    }

    #[tokio::test]
    async fn a_changed_extension_section_stays_pending_until_reverted_while_sources_reload() {
        let mut fixture = Fixture::extended(&greeting(1, &["sales"]), vec![plug(Greeter)]).await;

        let edited = fixture
            .reload(&greeting(2, &["sales", "crm"]))
            .await
            .expect("the sources apply");
        assert_eq!(edited.sources.added, keys(&["crm"]));
        assert_eq!(edited.pending_restart, ["greeting"]);
        assert!(tools(&fixture.server).await.contains(&"crm_read".to_owned()));

        let later = fixture
            .reload(&greeting(2, &["sales", "crm", "hr"]))
            .await
            .expect("a later source edit applies");
        assert_eq!(later.sources.added, keys(&["hr"]));
        assert_eq!(later.pending_restart, ["greeting"], "still not live");

        let reverted = fixture
            .reload(&greeting(1, &["sales"]))
            .await
            .expect("the revert applies");
        assert!(reverted.pending_restart.is_empty(), "{reverted:?}");
    }

    /// Takes its section live with the number of sources, unless the value asks for something else.
    #[derive(Debug, Default)]
    struct Speaker(Arc<Mutex<Vec<Taken>>>);

    /// A `greeting` and the number of sources it came with.
    type Taken = (Option<u8>, usize);

    const NEEDS_RESTART: u8 = 100;
    const REFUSED: u8 = 101;
    const PANICS: u8 = 102;
    const HANGS: u8 = 103;
    const COMMIT_PANICS: u8 = 104;

    impl Extension for Speaker {
        type Config = Greeting;

        async fn reconfigure(&self, config: Greeting, global: Arc<Config>) -> Result<Reconfigure, String> {
            match config.greeting {
                Some(NEEDS_RESTART) => return Ok(Reconfigure::Restart),
                Some(REFUSED) => return Err("greeting: refused".to_owned()),
                Some(PANICS) => panic!("s3cret"),
                Some(HANGS) => std::future::pending().await,
                Some(COMMIT_PANICS) => return Ok(Reconfigure::commit(|| panic!("s3cret"))),
                _ => {}
            }
            let taken = Arc::clone(&self.0);
            Ok(Reconfigure::commit(move || {
                taken
                    .lock()
                    .expect("taken lock")
                    .push((config.greeting, global.sources.len()));
            }))
        }
    }

    fn greeting(greeting: u8, ids: &[&str]) -> String {
        format!("greeting: {greeting}\n{}", sqlite(ids))
    }

    #[tokio::test]
    async fn an_extension_takes_its_changed_section_live_once_per_change() {
        let speaker = Speaker::default();
        let taken = Arc::clone(&speaker.0);
        let mut fixture = Fixture::extended(&greeting(1, &["sales"]), vec![plug(speaker)]).await;

        let edited = fixture.reload(&greeting(2, &["sales"])).await.expect("applies");
        assert_eq!(edited.reconfigured, ["greeting"]);
        assert!(edited.pending_restart.is_empty(), "{edited:?}");

        let later = fixture.reload(&greeting(2, &["sales", "crm"])).await.expect("applies");
        assert!(later.reconfigured.is_empty(), "the section did not change: {later:?}");

        fixture
            .reload(&greeting(1, &["sales", "crm", "hr"]))
            .await
            .expect("applies");
        fixture
            .reload(&sqlite(&["sales"]))
            .await
            .expect("a removed section applies");
        assert_eq!(
            *taken.lock().expect("taken lock"),
            [(Some(2), 1), (Some(1), 3), (None, 1)]
        );
    }

    #[tokio::test]
    async fn a_section_the_extension_cannot_take_live_waits_until_it_can() {
        let speaker = Speaker::default();
        let taken = Arc::clone(&speaker.0);
        let mut fixture = Fixture::extended(&greeting(1, &["sales"]), vec![plug(speaker)]).await;

        let waiting = fixture
            .reload(&greeting(NEEDS_RESTART, &["sales", "crm"]))
            .await
            .expect("the sources apply");
        assert_eq!(waiting.pending_restart, ["greeting"]);
        assert_eq!(waiting.sources.added, keys(&["crm"]));

        let live = fixture.reload(&greeting(2, &["sales"])).await.expect("applies");
        assert_eq!(live.reconfigured, ["greeting"]);
        assert!(live.pending_restart.is_empty(), "{live:?}");
        assert_eq!(*taken.lock().expect("taken lock"), [(Some(2), 1)]);
    }

    #[derive(Debug, Deserialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    struct Farewell {
        farewell: Option<u8>,
    }

    impl Configuration for Farewell {}

    #[derive(Debug)]
    struct Refuser;

    impl Extension for Refuser {
        type Config = Farewell;

        async fn reconfigure(&self, config: Farewell, _: Arc<Config>) -> Result<Reconfigure, String> {
            match config.farewell {
                Some(_) => Err("farewell: refused".to_owned()),
                None => Ok(Reconfigure::Restart),
            }
        }
    }

    #[tokio::test]
    async fn no_section_goes_live_when_a_later_extension_refuses() {
        let speaker = Speaker::default();
        let taken = Arc::clone(&speaker.0);
        let mut fixture = Fixture::extended(&greeting(1, &["sales"]), vec![plug(speaker), plug(Refuser)]).await;

        let refused = fixture
            .reload(&format!("farewell: 1\n{}", greeting(2, &["sales", "crm"])))
            .await
            .expect_err("the second extension refuses");
        assert_eq!(refused.to_string(), "extension: farewell: refused");
        assert_eq!(refused.kind(), ReloadError::Extension);
        assert!(!refused.transient(), "the same section is refused again");
        assert_eq!(tools(&fixture.server).await, ["explain", "objects", "read"]);

        assert!(taken.lock().expect("taken lock").is_empty());

        let applied = fixture.reload(&greeting(2, &["sales"])).await.expect("applies");
        assert_eq!(applied.reconfigured, ["greeting"], "still changed after the refusal");
    }

    #[tokio::test(start_paused = true)]
    async fn an_extension_that_refuses_panics_or_hangs_keeps_the_running_config() {
        let name = std::any::type_name::<Speaker>();
        let cases = [
            (REFUSED, "extension: greeting: refused".to_owned()),
            (PANICS, format!("extension: `{name}` panicked preparing its config")),
            (
                HANGS,
                format!("extension: `{name}` did not prepare its config within 10s"),
            ),
        ];
        let mut fixture = Fixture::extended(&sqlite(&["sales"]), vec![plug(Speaker::default())]).await;
        for (value, message) in cases {
            let refused = fixture
                .reload(&greeting(value, &["sales", "crm"]))
                .await
                .expect_err(&message);

            assert_eq!(refused.to_string(), message);
            assert_eq!(
                tools(&fixture.server).await,
                ["explain", "objects", "read"],
                "{message}"
            );
        }
    }

    #[tokio::test]
    async fn a_panicking_commit_leaves_its_section_pending_while_the_rest_applies() {
        let mut fixture = Fixture::extended(&sqlite(&["sales"]), vec![plug(Speaker::default())]).await;

        let reloaded = fixture
            .reload(&greeting(COMMIT_PANICS, &["sales", "crm"]))
            .await
            .expect("the sources serve already");

        assert_eq!(reloaded.pending_restart, ["greeting"]);
        assert!(reloaded.reconfigured.is_empty(), "{reloaded:?}");
        assert!(tools(&fixture.server).await.contains(&"crm_read".to_owned()));

        let reverted = fixture.reload(&sqlite(&["sales"])).await.expect("the revert applies");
        assert_eq!(
            reverted.reconfigured,
            ["greeting"],
            "the commit may have stopped halfway"
        );
        let later = fixture.reload(&sqlite(&["sales", "crm"])).await.expect("applies");
        assert!(later.reconfigured.is_empty(), "{later:?}");
    }

    #[tokio::test]
    async fn an_extension_section_failing_its_checks_refuses_the_reload() {
        let mut fixture = Fixture::extended(&sqlite(&["sales"]), vec![plug(Greeter)]).await;

        let refused = fixture
            .reload(&greeting(0, &["sales", "crm"]))
            .await
            .expect_err("a restart would fail on it");

        assert_eq!(refused.to_string(), "invalid settings: greeting: must not be zero");
        assert_eq!(refused.kind(), ReloadError::Load);
        assert_eq!(tools(&fixture.server).await, ["explain", "objects", "read"]);
    }

    #[tokio::test]
    async fn a_restart_only_refusal_also_names_the_pending_extension_sections() {
        let mut fixture = Fixture::extended(&sqlite(&["sales"]), vec![plug(Greeter)]).await;

        let refused = fixture
            .reload(&format!("log_level: debug\n{}", greeting(2, &["sales"])))
            .await
            .expect_err("log_level needs a restart");

        assert_eq!(refused.pending_restart(), Some(&keys(&["log_level", "greeting"])[..]));
    }

    #[tokio::test]
    async fn a_source_needing_an_ner_model_not_loaded_at_start_keeps_the_running_sources() {
        let mut fixture = Fixture::start(&sqlite(&["sales"])).await;
        let model = fixture.dir.path().join("ner");
        std::fs::create_dir(&model).expect("model dir");
        crate::check::model_files(&model);
        let needs_model = format!(
            "privacy:\n  mode: full\n  model: {}\n{}",
            model.display(),
            sqlite(&["sales", "crm"])
        );

        let refused = fixture
            .reload(&needs_model)
            .await
            .expect_err("the model needs a restart");

        assert_eq!(refused.kind(), ReloadError::Restart);
        assert_eq!(refused.pending_restart(), Some(&keys(&["privacy.model"])[..]));
        assert_eq!(tools(&fixture.server).await, ["explain", "objects", "read"]);
    }

    /// `yaml` with the database of its first source at `path`.
    fn moved(yaml: &str, path: &str) -> String {
        yaml.replacen("':memory:'", &format!("'{path}'"), 1)
    }

    async fn logs(log: &Capture, text: &str) {
        let logged = async {
            while !log.text().contains(text) {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        };
        let logged = tokio::time::timeout(std::time::Duration::from_secs(10), logged).await;
        logged.unwrap_or_else(|_| panic!("{text:?} is not in {}", log.text()));
    }

    #[tokio::test]
    async fn a_source_whose_database_does_not_answer_applies_and_is_logged_once() {
        let log = Capture::default();
        let _logging = log.install();
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("sales.db");
        let mut fixture = Fixture::start(&sqlite(&["sales", "crm"])).await;

        let moved = moved(&sqlite(&["sales", "crm"]), &path.display().to_string());
        let reloaded = fixture.reload(&moved).await.expect("applies");

        assert_eq!(reloaded.sources.changed, keys(&["sales"]));
        assert_eq!(reloaded.sources.kept, keys(&["crm"]));
        logs(&log, "did not answer").await;
        assert_eq!(log.text().matches("did not answer").count(), 1);
        assert!(tools(&fixture.server).await.contains(&"sales_read".to_owned()));
        assert!(!fixture.reloader.degraded(), "only its database is down");

        std::fs::write(&path, "").expect("the database is back");
        let answer = fixture.read("sales_read").await;
        assert_ne!(answer["isError"], true, "a later call tries again: {answer}");
    }

    const BROKEN: &str = "  hr:\n    database:\n      port: abc\n";

    #[tokio::test]
    async fn an_edit_that_breaks_one_entry_stops_only_that_source() {
        let log = Capture::default();
        let _logging = log.install();
        let mut fixture = Fixture::start(&sqlite(&["sales", "hr"])).await;
        let (_, running) = fixture.metrics.source("sales").expect("metered");

        let edited = format!("{}{BROKEN}", sqlite(&["sales", "crm"]));
        let reloaded = fixture.reload(&edited).await;
        fixture.reloader.reloaded(&reloaded, None);

        let reloaded = reloaded.expect("the rest applies");
        assert_eq!(reloaded.sources.added, keys(&["crm"]));
        assert_eq!(reloaded.sources.changed, keys(&["hr"]));
        let (_, kept) = fixture.metrics.source("sales").expect("metered");
        assert!(Arc::ptr_eq(&running, &kept), "it was not touched");
        let listed = tools(&fixture.server).await;
        assert!(listed.contains(&"crm_read".to_owned()), "{listed:?}");
        assert!(!listed.iter().any(|tool| tool.starts_with("hr_")), "{listed:?}");
        let refused = fixture.read("hr_read").await.to_string();
        assert!(
            refused.contains("not serving") && !refused.contains("port"),
            "{refused}"
        );
        assert!(fixture.reloader.degraded());
        let applied = ReloadOutcome::Applied {
            pending_restart: Vec::new(),
            broken: keys(&["hr"]),
        };
        assert_eq!(*fixture.reloader.reloads().borrow(), Some(applied));
        let text = log.text();
        assert!(text.contains("sources.hr.database.port: expected"), "{text}");
        assert!(text.contains(r#"broken=["hr"]"#), "{text}");

        fixture
            .reload(&sqlite(&["sales", "hr"]))
            .await
            .expect("the fix applies");
        assert!(tools(&fixture.server).await.contains(&"hr_read".to_owned()));
        assert!(!fixture.reloader.degraded());
    }

    #[tokio::test]
    async fn a_second_source_renames_the_tools_even_if_its_entry_is_broken() {
        let mut fixture = Fixture::start(&sqlite(&["sales"])).await;

        fixture
            .reload(&format!("{}{BROKEN}", sqlite(&["sales"])))
            .await
            .expect("applies");

        assert_eq!(
            tools(&fixture.server).await,
            ["sales_explain", "sales_objects", "sales_read"]
        );
    }

    #[tokio::test]
    async fn an_edit_that_breaks_every_entry_applies_and_serves_nothing() {
        let mut fixture = Fixture::start(&sqlite(&["hr"])).await;

        fixture
            .reload(&format!("sources:\n{BROKEN}"))
            .await
            .expect("the server keeps running");

        assert_eq!(tools(&fixture.server).await, Vec::<String>::new());
        assert!(fixture.reloader.start.live.borrow().sources.is_empty());
        assert!(!fixture.server.ping().await);
    }

    #[tokio::test]
    async fn an_invalid_value_outside_the_entries_refuses_the_edit() {
        let mut fixture = Fixture::start(&sqlite(&["sales", "crm"])).await;

        for root in ["privacy:\n  key: short\n", "database:\n  port: abc\n"] {
            let refused = fixture.reload(&format!("{root}{}", sqlite(&["sales"]))).await;
            assert!(matches!(refused, Err(Refused::Check(_))), "{root}: {refused:?}");
            assert!(tools(&fixture.server).await.contains(&"crm_read".to_owned()));
        }
    }

    #[tokio::test]
    async fn a_reload_the_loader_refuses_logs_what_the_loader_warned_about() {
        let log = Capture::default();
        let _logging = log.install();
        let mut fixture = Fixture::start(&sqlite(&["sales"])).await;

        let edited = format!(
            "log_level: '${{DBMCP_NEVER_SET_IN_TESTS}}'\ndatabase:\n  port: abc\n{}",
            sqlite(&["sales"])
        );
        let refused = fixture.reload(&edited).await;

        assert!(
            matches!(refused, Err(Refused::Check(CheckError::Load(_)))),
            "{refused:?}"
        );
        logs(&log, "\"DBMCP_NEVER_SET_IN_TESTS\" variable is not set").await;
    }

    #[tokio::test]
    async fn a_policy_edit_applies_while_the_database_is_down() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("sales.db");
        std::fs::write(&path, "").expect("empty database");
        let sales = sqlite(&["sales"]).replacen("':memory:'", &format!("'{}'", path.display()), 1);
        let mut fixture = Fixture::start(&format!("privacy:\n  mode: none\n{sales}")).await;
        std::fs::remove_file(&path).expect("database gone");

        let reloaded = fixture
            .reload(&format!("{sales}      max_pool_size: 2\n"))
            .await
            .expect("the source is rebuilt");

        assert_eq!(reloaded.sources.changed, keys(&["sales"]));
        assert!(
            fixture.reloader.start.live.borrow().sources[0].privacy.is_some(),
            "redaction is on at once"
        );
    }

    #[tokio::test]
    async fn a_rebuilt_source_on_its_running_connection_shares_the_settled_version_check() {
        let mut fixture = Fixture::start(&sqlite(&["sales"])).await;
        assert!(fixture.server.ping().await);
        let (_, running) = fixture.metrics.source("sales").expect("metered");
        assert!(running.settled(), "settled by the ping");

        fixture
            .reload(&format!("{}      max_pool_size: 2\n", sqlite(&["sales"])))
            .await
            .expect("reload applies");

        let (_, check) = fixture.metrics.source("sales").expect("metered");
        assert!(Arc::ptr_eq(&running, &check), "the same database's check is reused");
    }

    #[tokio::test]
    async fn a_rebuilt_source_on_its_running_connection_checks_again_while_unsettled() {
        let mut fixture = Fixture::start(&sqlite(&["sales"])).await;
        let (_, running) = fixture.metrics.source("sales").expect("metered");
        assert!(!running.settled(), "nothing connected yet");

        fixture
            .reload(&format!("{}      max_pool_size: 2\n", sqlite(&["sales"])))
            .await
            .expect("reload applies");

        let (_, check) = fixture.metrics.source("sales").expect("metered");
        assert!(
            !Arc::ptr_eq(&running, &check),
            "a fresh check under the source's current name"
        );
        assert!(fixture.server.ping().await);
        assert!(check.settled(), "settled by its first connection");
    }

    #[test]
    fn only_new_contents_count_as_a_change() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("dbmcp.yaml");
        std::fs::write(&path, "abcd").expect("write");
        let watched = Watched::new(std::slice::from_ref(&path));
        assert!(watched.changed().is_none(), "nothing changed yet");

        std::fs::write(&path, "abcd").expect("rewrite");
        assert!(watched.changed().is_none(), "the same bytes again are no change");

        std::fs::write(&path, "abce").expect("edit");
        assert!(watched.changed().is_some(), "a same-size edit is a change");

        std::fs::remove_file(&path).expect("remove");
        assert!(watched.changed().is_some(), "a removed file is a change");
    }

    #[test]
    fn a_reload_keeps_what_it_read_before_loading() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (old, new) = (dir.path().join("old.yaml"), dir.path().join("new.yaml"));
        std::fs::write(&old, "before").expect("write");
        let seen = Watched::new(std::slice::from_ref(&old));

        std::fs::write(&old, "during").expect("edit during the load");
        std::fs::write(&new, "first read").expect("write");
        let followed = seen.follow(&[old.clone(), new.clone()]);

        assert!(
            followed.changed().is_some(),
            "the edit during the load is still a change"
        );
        std::fs::write(&old, "before").expect("undo");
        assert!(
            followed.changed().is_none(),
            "a file first read by the load is read after it"
        );
    }

    /// `sources:` YAML for a PostgreSQL source `sales` through an SSH tunnel on
    /// `port` as `user`, beside SQLite sources `others`.
    fn tunnelled(port: u16, user: &str, others: &[&str]) -> String {
        let sales = format!(
            "  sales:\n    database:\n      backend: postgres\n      host: db.internal\n      connection_timeout: 1\n    ssh:\n      \
             host: bastion.invalid\n      user: {user}\n      password: secret\n      strict_host_key_checking: no\n      local_port: {port}\n"
        );
        let rest = sqlite(others).replacen("sources:\n", "", 1);
        format!("sources:\n{sales}{rest}")
    }

    fn tunnel_of(fixture: &Fixture, id: &str) -> crate::late::SharedTunnel {
        fixture.reloader.sources().tunnel(id).expect("it has a tunnel")
    }

    #[tokio::test]
    async fn a_rebuilt_source_keeps_its_tunnel_on_a_fixed_port() {
        let port = free_port();
        let yaml = tunnelled(port, "ops", &["crm"]);
        let mut fixture = Fixture::start(&yaml).await;
        let running = tunnel_of(&fixture, "sales");
        assert!(running.initialized());

        let edited = yaml.replacen("connection_timeout: 1", "connection_timeout: 2", 1);
        let reloaded = fixture.reload(&edited).await.expect("reload applies");

        assert_eq!(reloaded.sources.changed, keys(&["sales"]));
        assert!(
            Arc::ptr_eq(&running, &tunnel_of(&fixture, "sales")),
            "the tunnel is reused, not bound again"
        );
    }

    #[tokio::test]
    async fn a_new_tunnel_takes_the_fixed_port_once_the_replaced_one_closed() {
        let log = Capture::default();
        let _logging = log.install();
        let port = free_port();
        let mut fixture = Fixture::start(&tunnelled(port, "ops", &["crm"])).await;

        fixture
            .reload(&tunnelled(port, "admin", &["crm"]))
            .await
            .expect("reload applies");

        logs(&log, "did not answer").await;
        assert!(tunnel_of(&fixture, "sales").initialized(), "it bound the port");
        assert!(!log.text().contains("could not be opened"), "{}", log.text());
    }

    #[tokio::test]
    async fn an_edit_whose_tunnel_cannot_be_set_up_applies_and_a_later_call_tries_again() {
        let log = Capture::default();
        let _logging = log.install();
        let port = free_port();
        let held = std::net::TcpListener::bind(("127.0.0.1", port)).expect("another program holds it");
        let mut fixture = Fixture::start(&sqlite(&["crm"])).await;

        fixture
            .reload(&tunnelled(port, "ops", &["crm"]))
            .await
            .expect("the edit applies");
        logs(&log, "could not be opened").await;
        assert_ne!(fixture.read("crm_read").await["isError"], true);
        assert!(!tunnel_of(&fixture, "sales").initialized());

        drop(held);
        fixture.read("sales_read").await;
        assert!(tunnel_of(&fixture, "sales").initialized());
    }

    #[tokio::test]
    async fn of_two_sources_on_one_fixed_port_the_later_in_the_file_fails() {
        let port = free_port();
        let first = tunnelled(port, "ops", &["crm"]);
        let mut fixture = Fixture::start(&first).await;
        // Before the one that runs on the port.
        let entry = tunnelled(port, "ops", &[]).replacen("sources:\n  sales:", "sources:\n  ahead:", 1);
        let shared = first.replacen("sources:\n", &entry, 1);

        fixture.reload(&shared).await.expect("applies");

        assert_eq!(fixture.reloader.sources().broken_ids(), ["sales"], "as after a restart");
    }

    #[tokio::test]
    async fn a_removed_tunnel_stops_once_its_source_closed() {
        let port = free_port();
        let mut fixture = Fixture::start(&tunnelled(port, "ops", &["crm"])).await;

        fixture.reload(&sqlite(&["crm"])).await.expect("reload applies");
        let closing = fixture.reloader.sources().closing();
        closing.close();
        closing.wait().await;

        // The aborted accept loop lets go of its listener when next polled.
        for _ in 0..100 {
            if is_free(port) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("port {port} still held after the removed source closed");
    }

    #[tokio::test(start_paused = true)]
    async fn the_watch_reloads_an_edit_and_stops_on_request() {
        let Fixture {
            dir, server, reloader, ..
        } = Fixture::start(&sqlite(&["sales"])).await;
        let stop = CancellationToken::new();
        let watch = tokio::spawn(crate::lifecycle::watch(reloader, stop.clone()));

        std::fs::write(dir.path().join("dbmcp.yaml"), sqlite(&["sales", "crm"])).expect("edit config");
        for _ in 0..3 {
            tick(INTERVAL).await;
            if tools(&server).await.contains(&"crm_read".to_owned()) {
                break;
            }
        }
        assert!(
            tools(&server).await.contains(&"crm_read".to_owned()),
            "reloaded within an interval or two"
        );

        stop.cancel();
        // The paused clock jumps over the pools' close on SQLite's own thread.
        tokio::time::timeout(INTERVAL * 3, watch)
            .await
            .expect("the loop stops without another check")
            .expect("the loop ends cleanly");
    }

    #[tokio::test(start_paused = true)]
    async fn a_storage_change_reloads_with_its_documents() {
        let Fixture {
            dir: _dir,
            server,
            mut reloader,
            ..
        } = Fixture::start(&sqlite(&["sales"])).await;
        let documents = watch::Sender::new(Vec::new());
        store(&mut reloader, documents.subscribe());
        let stop = CancellationToken::new();
        tokio::spawn(crate::lifecycle::watch(reloader, stop.clone()));

        documents.send_replace(vec![Document::new("settings", sqlite(&["sales", "crm"]))]);
        for _ in 0..3 {
            tick(INTERVAL).await;
            if tools(&server).await.contains(&"crm_read".to_owned()) {
                break;
            }
        }
        assert!(tools(&server).await.contains(&"crm_read".to_owned()));
        stop.cancel();
    }

    /// Storage whose load fails while `None` is stored.
    #[derive(Debug)]
    struct Flaky(watch::Receiver<Option<Vec<Document>>>);

    impl Storage for Flaky {
        fn load(&self) -> BoxFuture<'_, Result<Vec<Document>, String>> {
            let stored = self.0.borrow().clone();
            Box::pin(async move { stored.ok_or_else(|| "store unreachable".to_owned()) })
        }

        fn revision(&self) -> BoxFuture<'_, Result<i64, String>> {
            let revision = digest(self.0.borrow().as_deref());
            Box::pin(async move { Ok(revision) })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_storage_load_keeps_the_running_sources_until_it_loads() {
        let Fixture {
            dir: _dir,
            server,
            mut reloader,
            ..
        } = Fixture::start(&sqlite(&["sales"])).await;
        let stored = watch::Sender::new(Some(Vec::new()));
        store(&mut reloader, Flaky(stored.subscribe()));
        let stop = CancellationToken::new();
        tokio::spawn(crate::lifecycle::watch(reloader, stop.clone()));
        let settings = |ids: &[&str]| Some(vec![Document::new("settings", sqlite(ids))]);
        let reloaded = async |tool: &str| {
            for _ in 0..3 {
                tick(INTERVAL).await;
                if tools(&server).await.contains(&tool.to_owned()) {
                    break;
                }
            }
            tools(&server).await
        };

        stored.send_replace(settings(&["sales", "crm"]));
        assert!(reloaded("crm_read").await.contains(&"crm_read".to_owned()));

        stored.send_replace(None);
        tick(INTERVAL * 2).await;
        assert!(tools(&server).await.contains(&"crm_read".to_owned()), "kept");

        stored.send_replace(settings(&["sales", "crm", "hr"]));
        assert!(reloaded("hr_read").await.contains(&"hr_read".to_owned()));
        stop.cancel();
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_storage_load_is_retried_without_a_new_change() {
        let Fixture {
            dir: _dir,
            server,
            mut reloader,
            ..
        } = Fixture::start(&sqlite(&["sales"])).await;
        let stored = watch::Sender::new(Some(Vec::new()));
        store(&mut reloader, Flaky(stored.subscribe()));
        let stop = CancellationToken::new();
        tokio::spawn(crate::lifecycle::watch(reloader, stop.clone()));

        stored.send_replace(None);
        tick(INTERVAL).await;
        stored.send_if_modified(|stored| {
            *stored = Some(vec![Document::new("settings", sqlite(&["sales", "crm"]))]);
            false
        });
        for _ in 0..5 {
            tick(INTERVAL).await;
            if tools(&server).await.contains(&"crm_read".to_owned()) {
                break;
            }
        }

        assert!(tools(&server).await.contains(&"crm_read".to_owned()), "retried");
        stop.cancel();
    }

    #[tokio::test(start_paused = true)]
    async fn a_storage_that_ends_while_a_retry_waits_is_loaded_again() {
        let Fixture {
            dir: _dir,
            server,
            mut reloader,
            ..
        } = Fixture::start(&sqlite(&["sales"])).await;
        let stored = watch::Sender::new(Some(Vec::new()));
        store(&mut reloader, Flaky(stored.subscribe()));
        let mut reloads = reloader.reloads();
        let stop = CancellationToken::new();
        tokio::spawn(crate::lifecycle::watch(reloader, stop.clone()));

        stored.send_replace(None);
        reloads.changed().await.expect("the failed load is reported");
        stored.send_if_modified(|stored| {
            *stored = Some(vec![Document::new("settings", sqlite(&["sales", "crm"]))]);
            false
        });
        drop(stored);
        ticks_until(5, || *reloads.borrow() == Some(APPLIED)).await;

        assert_eq!(*reloads.borrow(), Some(APPLIED));
        assert!(tools(&server).await.contains(&"crm_read".to_owned()));
        stop.cancel();
    }

    /// Writes `yaml` to the config file and returns what a check reads.
    fn edit(dir: &TempDir, reloader: &Reloader, yaml: &str) -> Option<Watched> {
        std::fs::write(dir.path().join("dbmcp.yaml"), yaml).expect("write config");
        reloader.watched().changed()
    }

    #[tokio::test]
    async fn a_first_check_of_new_contents_waits_for_a_second() {
        let Fixture { dir, mut reloader, .. } = Fixture::start(&sqlite(&["sales"])).await;
        let seen = edit(&dir, &reloader, &sqlite(&["sales", "crm"])).expect("new contents");

        let state = reloader.running(None, Input::Checked(Some(seen.clone())));

        assert_eq!(state, State::Running { pending: Some(seen) });
    }

    #[tokio::test]
    async fn a_second_check_reading_the_same_contents_reloads_them() {
        let Fixture { dir, mut reloader, .. } = Fixture::start(&sqlite(&["sales"])).await;
        let seen = edit(&dir, &reloader, &sqlite(&["sales", "crm"])).expect("new contents");

        let state = reloader.running(Some(seen.clone()), Input::Checked(Some(seen.clone())));

        assert_eq!(state, State::Reloading { backoff: None });
        assert_eq!(reloader.watched(), seen, "taken as read");
    }

    #[tokio::test]
    async fn a_second_check_reading_other_contents_waits_again() {
        let Fixture { dir, mut reloader, .. } = Fixture::start(&sqlite(&["sales"])).await;
        let first = edit(&dir, &reloader, &sqlite(&["sales", "crm"])).expect("new contents");
        let second = edit(&dir, &reloader, &sqlite(&["sales", "crm", "hr"])).expect("new contents");

        let state = reloader.running(Some(first), Input::Checked(Some(second.clone())));

        assert_eq!(state, State::Running { pending: Some(second) });
    }

    #[tokio::test]
    async fn contents_written_back_drop_the_pending_change() {
        let Fixture { dir, mut reloader, .. } = Fixture::start(&sqlite(&["sales"])).await;
        let seen = edit(&dir, &reloader, &sqlite(&["sales", "crm"])).expect("new contents");

        let state = reloader.running(Some(seen), Input::Checked(None));

        assert_eq!(state, State::Running { pending: None });
    }

    #[tokio::test]
    async fn a_storage_change_reloads() {
        let Fixture {
            dir: _dir,
            mut reloader,
            ..
        } = Fixture::start(&sqlite(&["sales"])).await;

        let state = reloader.running(None, Input::Storage);

        assert_eq!(state, State::Reloading { backoff: None });
    }

    #[tokio::test(start_paused = true)]
    async fn a_due_retry_reloads_with_its_backoff() {
        let Fixture {
            dir: _dir,
            mut reloader,
            ..
        } = Fixture::start(&sqlite(&["sales"])).await;
        let retry = Retry::after(None);

        let state = reloader.retrying(retry, None, Input::Due(()));

        assert_eq!(
            state,
            State::Reloading {
                backoff: Some(retry.delay)
            }
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_fresh_change_while_retrying_drops_the_backoff() {
        let Fixture { dir, mut reloader, .. } = Fixture::start(&sqlite(&["sales"])).await;
        let seen = edit(&dir, &reloader, &sqlite(&["sales", "crm"])).expect("new contents");
        let retry = Retry::after(None);

        let edited = reloader.retrying(retry, Some(seen.clone()), Input::Checked(Some(seen)));
        let stored = reloader.retrying(retry, None, Input::Storage);

        assert_eq!(edited, State::Reloading { backoff: None });
        assert_eq!(stored, State::Reloading { backoff: None });
    }

    #[tokio::test(start_paused = true)]
    async fn an_unconfirmed_change_while_retrying_keeps_the_retry() {
        let Fixture { dir, mut reloader, .. } = Fixture::start(&sqlite(&["sales"])).await;
        let seen = edit(&dir, &reloader, &sqlite(&["sales", "crm"])).expect("new contents");
        let retry = Retry::after(None);

        let state = reloader.retrying(retry, None, Input::Checked(Some(seen.clone())));

        assert_eq!(
            state,
            State::Retrying {
                retry,
                pending: Some(seen)
            }
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_transient_refusal_retries_with_a_doubled_backoff() {
        let Fixture {
            dir: _dir,
            mut reloader,
            ..
        } = Fixture::start(&sqlite(&["sales"])).await;
        let refused = Err(Refused::Check(CheckError::Storage("store unreachable".to_owned())));

        let State::Retrying { retry, pending: None } = reloader.reloaded(&refused, None) else {
            panic!("a transient refusal is retried");
        };
        let State::Retrying { retry: next, .. } = reloader.reloaded(&refused, Some(retry.delay)) else {
            panic!("a transient refusal is retried again");
        };

        assert_eq!((retry.delay, next.delay), (INTERVAL, INTERVAL * 2));
    }

    #[tokio::test(start_paused = true)]
    async fn a_lasting_refusal_or_an_applied_reload_waits_for_the_next_change() {
        let Fixture {
            dir: _dir,
            mut reloader,
            ..
        } = Fixture::start(&sqlite(&["sales"])).await;
        let backoff = Some(INTERVAL);

        let refused = reloader.reloaded(&Err(Refused::Restart(keys(&["log_level"]))), backoff);
        let applied = reloader.reloaded(&Ok(Reloaded::default()), backoff);

        assert_eq!(refused, State::Running { pending: None });
        assert_eq!(applied, State::Running { pending: None });
    }

    /// An interval whose first tick, which completes at once, is taken.
    async fn ticked() -> Interval {
        let mut ticks = super::ticks();
        ticks.tick().await;
        ticks
    }

    pub(crate) fn reloading(reloader: &mut Reloader) {
        reloader.state = State::Reloading { backoff: None };
    }

    pub(crate) fn retrying(reloader: &mut Reloader) -> tokio::time::Instant {
        let retry = Retry::after(None);
        reloader.state = State::Retrying { retry, pending: None };
        retry.at
    }

    #[tokio::test(start_paused = true)]
    async fn an_edit_advances_through_two_checks_and_a_reload_back_to_running() {
        let mut fixture = Fixture::start(&sqlite(&["sales"])).await;
        let mut ticks = ticked().await;
        std::fs::write(fixture.dir.path().join("dbmcp.yaml"), sqlite(&["sales", "crm"])).expect("edit config");

        let mut names = Vec::new();
        for _ in 0..3 {
            fixture.reloader.advance(Some(&mut ticks)).await;
            names.push(fixture.reloader.name());
        }

        assert_eq!(names, ["running", "reloading", "running"]);
        assert!(tools(&fixture.server).await.contains(&"crm_read".to_owned()));
    }

    #[tokio::test(start_paused = true)]
    async fn advance_waits_for_a_retry_until_it_is_due() {
        let Fixture {
            dir: _dir,
            mut reloader,
            ..
        } = Fixture::start(&sqlite(&["sales"])).await;
        let at = retrying(&mut reloader);
        let mut ticks = ticked().await;
        while reloader.name() == "retrying" {
            reloader.advance(Some(&mut ticks)).await;
        }

        assert!(tokio::time::Instant::now() >= at, "not before its time");
        assert!(
            matches!(
                reloader.state,
                State::Reloading {
                    backoff: Some(INTERVAL)
                }
            ),
            "{:?}",
            reloader.state
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_conditions_follow_the_state() {
        let Fixture {
            dir: _dir,
            mut reloader,
            ..
        } = Fixture::start(&sqlite(&["sales"])).await;
        let running = reloader.conditions();
        reloading(&mut reloader);
        let reloading = reloader.conditions();
        let at = retrying(&mut reloader);
        let retrying = reloader.conditions();

        let pending = |conditions: Conditions| (conditions.reload_pending, conditions.retry_at);
        assert_eq!(pending(running), (false, None));
        assert_eq!(pending(reloading), (true, None));
        assert_eq!(pending(retrying), (true, Some(at)));
        assert!(!retrying.degraded);

        reloader.broken.insert("greeting".to_owned());
        assert!(reloader.conditions().degraded);
    }

    #[tokio::test(start_paused = true)]
    async fn a_pending_change_holds_back_a_due_retry() {
        let Fixture {
            dir: _dir,
            mut reloader,
            ..
        } = Fixture::start(&sqlite(&["sales"])).await;
        let mut ticks = ticked().await;

        tokio::select! {
            input = reloader.wait(Some(&mut ticks), true, std::future::ready(())) => {
                panic!("the retry waits for the pending change, got {input:?}");
            }
            () = tokio::time::sleep(INTERVAL / 2) => {}
        }
        let input = reloader.wait(Some(&mut ticks), false, std::future::ready(())).await;

        assert!(matches!(input, Input::Due(())), "{input:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_pending_change_holds_back_a_storage_change() {
        let Fixture {
            dir: _dir,
            mut reloader,
            ..
        } = Fixture::start(&sqlite(&["sales"])).await;
        let storage = Polled::at(1);
        store(&mut reloader, storage.clone());
        storage.set(Ok(2));
        storage.wake.notify_one();
        let mut ticks = ticked().await;

        tokio::select! {
            input = reloader.wait(Some(&mut ticks), true, std::future::pending::<()>()) => {
                panic!("the storage waits for the pending change, got {input:?}");
            }
            () = tokio::time::sleep(INTERVAL / 2) => {}
        }
        let input = reloader
            .wait(Some(&mut ticks), false, std::future::pending::<()>())
            .await;

        assert!(matches!(input, Input::Storage), "{input:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn file_checks_do_not_hold_back_the_storage_poll() {
        let Fixture {
            dir: _dir,
            mut reloader,
            ..
        } = Fixture::start(&sqlite(&["sales"])).await;
        let storage = Polled::at(0);
        store(&mut reloader, storage.clone());
        let before = storage.reads();
        let mut ticks = ticked().await;

        for _ in 0..3 {
            let input = reloader
                .wait(Some(&mut ticks), false, std::future::pending::<()>())
                .await;
            assert!(matches!(input, Input::Checked(None)), "{input:?}");
        }

        assert!(storage.reads() > before, "the revision is polled between file checks");
    }

    #[tokio::test]
    async fn a_broken_section_degrades() {
        let mut fixture = Fixture::start(&sqlite(&["sales"])).await;
        assert!(!fixture.reloader.degraded());

        fixture.reloader.broken.insert("greeting".to_owned());

        assert!(fixture.reloader.degraded());
    }

    #[tokio::test(start_paused = true)]
    async fn only_a_failed_load_degrades_and_only_a_good_one_ends_it() {
        let sender = watch::Sender::new(Some(Vec::new()));
        let revision = Some(digest(Some(&[])));
        let mut stored = Stored::new(Some(Box::new(Flaky(sender.subscribe()))), Vec::new(), revision);

        sender.send_replace(None);
        stored.changed().await;
        assert!(!stored.degraded(), "a change is due, not failed");
        assert!(stored.documents().await.is_err());
        assert!(stored.degraded());

        sender.send_replace(Some(vec![Document::new("settings", "")]));
        stored.changed().await;
        assert!(stored.degraded(), "until the load succeeds");
        assert_eq!(stored.documents().await.map(|documents| documents.len()), Ok(1));
        assert!(!stored.degraded());
    }

    #[tokio::test(start_paused = true)]
    async fn a_reload_after_a_failed_storage_load_loads_it_again() {
        let Fixture {
            dir: _dir,
            server,
            mut reloader,
            ..
        } = Fixture::start(&sqlite(&["sales"])).await;
        let stored = watch::Sender::new(Some(Vec::new()));
        store(&mut reloader, Flaky(stored.subscribe()));
        stored.send_replace(None);
        reloader.start.stored.changed().await;
        let refused = reloader.reload().await;
        assert!(matches!(refused, Err(Refused::Check(CheckError::Storage(_)))));
        assert!(reloader.degraded());

        stored.send_replace(Some(vec![Document::new("settings", sqlite(&["sales", "crm"]))]));
        reloader.reload().await.expect("the storage loads");

        assert!(!reloader.degraded());
        assert!(tools(&server).await.contains(&"crm_read".to_owned()));
    }

    #[derive(Debug)]
    struct Recording {
        documents: watch::Receiver<Vec<Document>>,
        settled: Arc<Mutex<Vec<ReloadOutcome>>>,
    }

    impl Recording {
        fn plug(reloader: &mut Reloader) -> (watch::Sender<Vec<Document>>, Arc<Mutex<Vec<ReloadOutcome>>>) {
            let documents = watch::Sender::new(Vec::new());
            let settled = Arc::default();
            store(
                reloader,
                Self {
                    documents: documents.subscribe(),
                    settled: Arc::clone(&settled),
                },
            );
            settled.lock().expect("settled lock").clear();
            (documents, settled)
        }
    }

    impl Storage for Recording {
        fn load(&self) -> BoxFuture<'_, Result<Vec<Document>, String>> {
            self.documents.load()
        }

        fn revision(&self) -> BoxFuture<'_, Result<i64, String>> {
            self.documents.revision()
        }

        fn settled(&self, outcome: &ReloadOutcome) {
            self.settled.lock().expect("settled lock").push(outcome.clone());
        }
    }

    async fn ticks_until(ticks: usize, done: impl Fn() -> bool) {
        for _ in 0..ticks {
            tick(INTERVAL).await;
            if done() {
                break;
            }
        }
    }

    async fn settle(settled: &Mutex<Vec<ReloadOutcome>>) -> Vec<ReloadOutcome> {
        ticks_until(3, || !settled.lock().expect("settled lock").is_empty()).await;
        settled.lock().expect("settled lock").clone()
    }

    #[tokio::test(start_paused = true)]
    async fn an_applied_storage_reload_is_reported_to_the_storage_and_the_extensions() {
        let Fixture {
            dir: _dir,
            mut reloader,
            ..
        } = Fixture::start(&sqlite(&["sales"])).await;
        let (documents, settled) = Recording::plug(&mut reloader);
        let reloads = reloader.start.reloads.subscribe();
        let stop = CancellationToken::new();
        tokio::spawn(crate::lifecycle::watch(reloader, stop.clone()));

        documents.send_replace(vec![Document::new("settings", sqlite(&["sales", "crm"]))]);

        assert_eq!(settle(&settled).await, [APPLIED]);
        assert_eq!(*reloads.borrow(), Some(APPLIED));
        stop.cancel();
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_storage_reload_reports_its_kind_and_the_settings_pending_a_restart() {
        let Fixture {
            dir: _dir,
            mut reloader,
            ..
        } = Fixture::start(&sqlite(&["sales"])).await;
        let (documents, settled) = Recording::plug(&mut reloader);
        let reloads = reloader.start.reloads.subscribe();
        let stop = CancellationToken::new();
        tokio::spawn(crate::lifecycle::watch(reloader, stop.clone()));

        let restart = format!("log_level: debug\n{}", sqlite(&["sales"]));
        documents.send_replace(vec![Document::new("settings", restart)]);

        let refused = ReloadOutcome::Refused {
            kind: "restart",
            pending_restart: vec!["log_level".to_owned()],
        };
        assert_eq!(settle(&settled).await, std::slice::from_ref(&refused));
        assert_eq!(*reloads.borrow(), Some(refused));
        stop.cancel();
    }

    #[tokio::test(start_paused = true)]
    async fn a_file_edit_reload_is_reported_to_the_extensions_only() {
        let Fixture { dir, mut reloader, .. } = Fixture::start(&sqlite(&["sales"])).await;
        let (_documents, settled) = Recording::plug(&mut reloader);
        let reloads = reloader.start.reloads.subscribe();
        let stop = CancellationToken::new();
        tokio::spawn(crate::lifecycle::watch(reloader, stop.clone()));

        std::fs::write(dir.path().join("dbmcp.yaml"), sqlite(&["sales", "crm"])).expect("edit config");
        ticks_until(3, || reloads.borrow().is_some()).await;

        assert_eq!(*reloads.borrow(), Some(APPLIED));
        assert!(
            settled.lock().expect("settled lock").is_empty(),
            "the storage's documents were not loaded again"
        );
        stop.cancel();
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_storage_load_applied_by_a_later_file_edit_is_reported_to_the_storage() {
        for ends in [false, true] {
            let Fixture { dir, mut reloader, .. } = Fixture::start(&sqlite(&["sales"])).await;
            let (documents, settled) = Recording::plug(&mut reloader);
            let stop = CancellationToken::new();
            tokio::spawn(crate::lifecycle::watch(reloader, stop.clone()));

            std::fs::write(dir.path().join("dbmcp.yaml"), "sources: [").expect("break config");
            documents.send_replace(vec![Document::new("settings", sqlite(&["sales", "crm"]))]);
            let refused = settle(&settled).await;
            assert!(
                matches!(refused.first(), Some(ReloadOutcome::Refused { kind: "load", .. })),
                "refused while the config file is broken, got {refused:?}"
            );

            let documents = (!ends).then_some(documents);
            std::fs::write(dir.path().join("dbmcp.yaml"), sqlite(&["sales"])).expect("fix config");
            ticks_until(5, || settled.lock().expect("settled lock").last() == Some(&APPLIED)).await;

            assert_eq!(
                settled.lock().expect("settled lock").last(),
                Some(&APPLIED),
                "the storage's documents went live with the file edit; storage ended: {ends}"
            );
            drop(documents);
            stop.cancel();
        }
    }

    fn watch_logged(reloader: Reloader) -> (Capture, CancellationToken) {
        let (log, stop) = (Capture::default(), CancellationToken::new());
        let watching = crate::lifecycle::watch(reloader, stop.clone());
        tokio::spawn(watching.with_subscriber(log.subscriber()));
        (log, stop)
    }

    #[tokio::test(start_paused = true)]
    async fn a_restart_only_refusal_logs_the_settings_pending_a_restart() {
        let Fixture { dir, reloader, .. } = Fixture::start(&sqlite(&["sales"])).await;
        let (log, stop) = watch_logged(reloader);

        let edited = format!("transport: http\nlog_level: debug\n{}", sqlite(&["sales"]));
        std::fs::write(dir.path().join("dbmcp.yaml"), edited).expect("edit config");
        tokio::time::sleep(INTERVAL * 3).await;

        let text = log.text();
        assert!(text.contains(r#"outcome="refused" kind="restart""#), "{text}");
        assert!(
            text.contains(r#"pending_restart=["transport", "http", "log_level"]"#),
            "{text}"
        );
        stop.cancel();
    }

    #[tokio::test(start_paused = true)]
    async fn a_reload_logs_each_step_change() {
        let Fixture { dir, reloader, .. } = Fixture::start(&sqlite(&["sales"])).await;
        let reloads = reloader.start.reloads.subscribe();
        let (log, stop) = watch_logged(reloader);

        std::fs::write(dir.path().join("dbmcp.yaml"), sqlite(&["sales", "crm"])).expect("edit config");
        ticks_until(3, || reloads.borrow().is_some()).await;
        tick(INTERVAL).await;

        assert_eq!(*reloads.borrow(), Some(APPLIED));
        let text = log.text();
        let steps: Vec<_> = text.lines().filter(|line| line.contains("lifecycle step")).collect();
        assert_eq!(
            steps,
            [
                r#"DEBUG dbmcp_app::lifecycle: lifecycle step from="running" to="reloading""#,
                r#"DEBUG dbmcp_app::lifecycle: lifecycle step from="reloading" to="running""#,
            ],
            "{text}"
        );
        stop.cancel();
    }

    #[tokio::test(start_paused = true)]
    async fn an_applied_reload_reports_and_logs_the_sections_pending_a_restart() {
        let Fixture { dir, reloader, .. } = Fixture::extended(&sqlite(&["sales"]), vec![plug(Greeter)]).await;
        let reloads = reloader.start.reloads.subscribe();
        let (log, stop) = watch_logged(reloader);

        let edited = greeting(2, &["sales"]);
        std::fs::write(dir.path().join("dbmcp.yaml"), edited).expect("edit config");
        ticks_until(3, || reloads.borrow().is_some()).await;

        let pending = ReloadOutcome::Applied {
            pending_restart: keys(&["greeting"]),
            broken: Vec::new(),
        };
        assert_eq!(*reloads.borrow(), Some(pending));
        let text = log.text();
        assert!(text.contains(r#"outcome="applied""#), "{text}");
        assert!(
            text.contains(r#"greeting changed; only a restart applies it pending_restart=["greeting"]"#),
            "{text}"
        );
        stop.cancel();
    }

    #[tokio::test(start_paused = true)]
    async fn a_transient_refusal_logs_when_it_retries() {
        let Fixture {
            dir: _dir,
            mut reloader,
            ..
        } = Fixture::start(&sqlite(&["sales"])).await;
        let stored = watch::Sender::new(Some(Vec::new()));
        store(&mut reloader, Flaky(stored.subscribe()));
        let (log, stop) = watch_logged(reloader);

        stored.send_replace(None);
        tokio::time::sleep(INTERVAL + INTERVAL / 2).await;

        let text = log.text();
        assert!(text.contains(r#"outcome="refused""#), "{text}");
        assert!(text.contains(r#"kind="storage""#), "{text}");
        assert!(text.contains("retry_in_s=2"), "{text}");
        assert!(!text.contains("pending_restart"), "{text}");
        stop.cancel();
    }

    #[tokio::test(start_paused = true)]
    async fn an_applied_reload_logs_its_outcome() {
        let Fixture { dir, reloader, .. } = Fixture::start(&sqlite(&["sales"])).await;
        let (log, stop) = watch_logged(reloader);

        std::fs::write(dir.path().join("dbmcp.yaml"), sqlite(&["sales", "crm"])).expect("edit config");
        for _ in 0..3 {
            tick(INTERVAL).await;
            if log.text().contains(r#"outcome="applied""#) {
                break;
            }
        }

        let text = log.text();
        assert!(text.contains(r#"outcome="applied""#), "{text}");
        assert!(!text.contains("kind="), "{text}");
        stop.cancel();
    }

    /// The waits of `attempts` retries in a row.
    fn backoff(attempts: usize) -> Vec<std::time::Duration> {
        let mut retry = None;
        (0..attempts)
            .map(|_| {
                let next = Retry::after(retry);
                retry = Some(next.delay);
                next.wait()
            })
            .collect()
    }

    #[tokio::test(start_paused = true)]
    async fn each_retry_doubles_the_backoff_up_to_a_minute_plus_jitter() {
        let floors = [1, 2, 4, 8, 16].map(|n| INTERVAL * n).into_iter().chain([RETRY_MAX; 2]);

        for (wait, floor) in backoff(7).into_iter().zip(floors) {
            assert!(
                wait >= floor && wait <= floor + floor / 4,
                "{wait:?} outside {floor:?} plus a quarter"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_retry_waits_less_as_its_time_comes() {
        let retry = Retry::after(None);
        let before = retry.wait();

        tokio::time::advance(std::time::Duration::from_secs(1)).await;

        assert_eq!(retry.wait() + std::time::Duration::from_secs(1), before);
        tokio::time::advance(std::time::Duration::from_secs(5)).await;
        assert_eq!(
            retry.wait(),
            std::time::Duration::ZERO,
            "a passed attempt waits no more"
        );
    }
}
