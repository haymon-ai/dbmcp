//! [`Reloader`]: reloads the config and swaps in the sources that changed.
#![warn(clippy::wildcard_enum_match_arm)]

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::fmt::Debug;
use std::hash::{BuildHasher as _, RandomState};
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use dbmcp_config::{Loaded, Sections};
use dbmcp_mcp::{RemountError, Server, Slot};
use dbmcp_policy::Process;
use dbmcp_ssh::{SshError, TunnelHandle};
use dbmcp_types::{Config, LogLevel, Source, database, http, ssh, telemetry};
use futures_util::FutureExt as _;
use secrecy::{ExposeSecret as _, SecretString};
use sha2::{Digest as _, Sha256};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::{Instant, Interval, MissedTickBehavior};
use tracing::{info, warn};

use crate::check::{CheckError, Drafts};
use crate::error::{SourceError, named};
use crate::extension::{Plugged, Reconfigure};
use crate::follower::{Feed, View};
use crate::metrics::Metrics;
use crate::outcome::ReloadOutcome;
use crate::sources::{self, Built, ping_limit};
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
    /// Closed once no extension holds an [`Announcer`](crate::Announcer).
    pub(crate) tool_changes: watch::Receiver<()>,
    pub(crate) log_level: LogLevel,
    /// The ones the extensions run on: the start's, until an extension takes its own live.
    pub(crate) sections: Sections,
    /// In plug-in order.
    pub(crate) extensions: Vec<Box<dyn Plugged>>,
    pub(crate) watched: Watched,
    pub(crate) stored: Stored,
    pub(crate) feed: Option<Feed>,
}

pub(crate) struct Reloader {
    start: Start,
    process: Arc<Process>,
    server: Server,
    metrics: Metrics,
    /// Held until their pools close; a rebuilt source may share one.
    tunnels: BTreeMap<String, Arc<TunnelHandle>>,
    /// Replaced sources closing, then dropping their tunnels.
    closing: JoinSet<()>,
    /// Sections whose commit panicked, maybe halfway: they count as changed until one succeeds.
    broken: BTreeSet<String>,
    /// A reload leaves its sources alone.
    catalog: Option<View>,
}

/// Where the reload is while the sources serve.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum State {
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
pub(crate) enum Input<T> {
    /// A check of the watched files: their new contents, or `None` when unchanged.
    Checked(Option<Watched>),
    /// The storage may have changed.
    Storage,
    Due(T),
}

/// Source ids per outcome, in config order.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Reloaded {
    added: Vec<String>,
    changed: Vec<String>,
    kept: Vec<String>,
    removed: Vec<String>,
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
    #[error("{}ssh.local_port {port} is held by a running SSH tunnel; only a restart frees it", named(id.as_deref()))]
    Port { id: Option<Box<str>>, port: u16 },
    /// The reason is value-free.
    #[error("extension: {0}")]
    Extension(String),
    #[error(transparent)]
    Source(#[from] SourceError),
    #[error(transparent)]
    Remount(RemountError),
    #[error("{}the database did not answer within {}s", named(id.as_deref()), .after.as_secs())]
    Unreachable { id: Option<Box<str>>, after: Duration },
}

impl Refused {
    fn kind(&self) -> &'static str {
        match self {
            Self::Check(CheckError::Storage(_)) => "storage",
            Self::Check(_) => "load",
            Self::Restart(_) => "restart",
            Self::Extension(_) => "extension",
            Self::Source(SourceError::Ssh { .. }) => "ssh",
            Self::Port { .. } => "port",
            Self::Source(SourceError::Privacy(_)) => "privacy",
            Self::Remount(_) => "remount",
            Self::Unreachable { .. } => "unreachable",
        }
    }

    fn pending_restart(&self) -> Option<&[String]> {
        match self {
            Self::Restart(keys) => Some(keys),
            Self::Check(_)
            | Self::Port { .. }
            | Self::Extension(_)
            | Self::Source(_)
            | Self::Remount(_)
            | Self::Unreachable { .. } => None,
        }
    }

    fn outcome(&self) -> ReloadOutcome {
        ReloadOutcome::Refused {
            kind: self.kind(),
            pending_restart: self.pending_restart().unwrap_or_default().to_vec(),
        }
    }

    /// Whether the same inputs may apply later: retried with backoff.
    fn transient(&self) -> bool {
        match self {
            Self::Check(CheckError::Storage(_)) => true,
            // Held by a replaced source's tunnel until it closes, or by another program.
            Self::Source(SourceError::Ssh { error, .. }) => {
                matches!(&**error, SshError::Bind { source, .. } if source.kind() == io::ErrorKind::AddrInUse)
            }
            Self::Check(_)
            | Self::Restart(_)
            | Self::Extension(_)
            | Self::Port { .. }
            | Self::Unreachable { .. }
            | Self::Source(SourceError::Privacy(_))
            | Self::Remount(_) => false,
        }
    }
}

impl Reloader {
    pub(crate) fn new(
        start: Start,
        process: Arc<Process>,
        server: Server,
        metrics: Metrics,
        tunnels: BTreeMap<String, Arc<TunnelHandle>>,
    ) -> Self {
        Self {
            start,
            process,
            server,
            metrics,
            tunnels,
            closing: JoinSet::new(),
            broken: BTreeSet::new(),
            catalog: None,
        }
    }

    pub(crate) fn beside(mut self, catalog: Option<View>) -> Self {
        self.catalog = catalog;
        self
    }

    /// Unbounded: the caller times it out.
    pub(crate) async fn closed(&mut self) {
        while self.closing.join_next().await.is_some() {}
    }

    pub(crate) fn server(&self) -> &Server {
        &self.server
    }

    pub(crate) fn degraded(&self) -> bool {
        self.start.stored.degraded()
            || !self.broken.is_empty()
            || self
                .catalog
                .as_ref()
                .is_some_and(|catalog| catalog.followed.borrow().degraded())
    }

    /// How the reloads ended, as the extensions see it.
    #[cfg(test)]
    pub(crate) fn reloads(&self) -> watch::Receiver<Option<ReloadOutcome>> {
        self.start.reloads.subscribe()
    }

    /// Waits for the next tick of `ticks`, a storage change or `due`.
    ///
    /// A changed file is reloaded once two checks in a row read it the same, so a half-written file is not applied.
    /// While a file change is `pending`, the storage and `due` wait for it.
    /// Dropped during a check, it loses only that check's read.
    pub(crate) async fn wait<T>(
        &mut self,
        ticks: &mut Interval,
        pending: bool,
        due: impl Future<Output = T>,
    ) -> Input<T> {
        tokio::select! {
            _ = ticks.tick() => {
                let watched = self.watched();
                Input::Checked(blocking(move || watched.changed()).await)
            }
            () = self.start.stored.changed(), if !pending => Input::Storage,
            due = due, if !pending => Input::Due(due),
        }
    }

    pub(crate) fn running(&mut self, pending: Option<&Watched>, input: Input<Infallible>) -> State {
        match input {
            Input::Checked(seen) => self.checked(pending, seen, |pending| State::Running { pending }),
            Input::Storage => State::Reloading { backoff: None },
            Input::Due(never) => match never {},
        }
    }

    pub(crate) fn retrying(&mut self, retry: Retry, pending: Option<&Watched>, input: Input<()>) -> State {
        // A fresh change drops the backoff.
        match input {
            Input::Checked(seen) => self.checked(pending, seen, |pending| State::Retrying { retry, pending }),
            Input::Storage => State::Reloading { backoff: None },
            Input::Due(()) => State::Reloading {
                backoff: Some(retry.delay),
            },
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
    pub(crate) fn reloaded(&mut self, reloaded: &Result<Reloaded, Refused>, backoff: Option<Duration>) -> State {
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
        Metrics::reload(reloaded.as_ref().err().map(Refused::kind));
        self.report(
            reloaded
                .as_ref()
                .map_or_else(Refused::outcome, |reloaded| ReloadOutcome::Applied {
                    pending_restart: reloaded.pending_restart.clone(),
                    broken: self.catalog.as_ref().map_or_default(View::broken),
                }),
        );
        match (reloaded, retry_in) {
            (Ok(reloaded), _) => {
                info!(
                    outcome = "applied",
                    added = ?reloaded.added,
                    changed = ?reloaded.changed,
                    removed = ?reloaded.removed,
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
                kind = refused.kind(),
                retry_in_s = wait.as_secs(),
                "config reload refused, keeping the running sources and retrying in {}s: {refused}",
                wait.as_secs()
            ),
            (Err(refused), None) => warn!(
                outcome = "refused",
                kind = refused.kind(),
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

    /// Loads the config again and swaps in the changed sources, all or nothing.
    ///
    /// On error the watched contents read before the load stay, so an edit
    /// made during it is seen at the next tick.
    pub(crate) async fn reload(&mut self) -> Result<Reloaded, Refused> {
        let documents = self.start.stored.documents().await.map_err(CheckError::Storage)?;
        let checked = self.start.drafts.check(documents).await;
        let warnings = match &checked {
            Ok((loaded, _)) => loaded.warnings.as_slice(),
            Err(CheckError::Sections { warnings, .. }) => warnings,
            Err(_) => &[],
        };
        for warning in warnings {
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
        // Before the sources, so a refusal opens no connection.
        let prepared = prepare(&self.start.extensions, &sections, &changed, &config).await?;

        let old = self.start.live.borrow().clone();
        let old = &old.sources;
        let new = &config.sources;
        // Errors and log lines name a source only beside others.
        let named = new.len() > 1;
        let regrouped = named != (old.len() > 1);
        let kept = |running: &Source, source: &Source| {
            !regrouped && running.id == source.id && fingerprint(running) == fingerprint(source)
        };
        // Tunnels of replaced or removed sources.
        let mut reusable: Vec<([u8; 32], Arc<TunnelHandle>)> = old
            .iter()
            .filter(|running| !new.iter().any(|source| kept(running, source)))
            .filter_map(|running| Some((tunnel(running)?, Arc::clone(self.tunnels.get(&running.id)?))))
            .collect();
        let mut steps = Vec::with_capacity(new.len());
        for source in new {
            if old.iter().any(|running| kept(running, source)) {
                steps.push((source, Step::Keep));
                continue;
            }
            let reused = tunnel(source)
                .and_then(|settings| reusable.iter().position(|(running, _)| *running == settings))
                .map(|at| reusable.swap_remove(at).1);
            if reused.is_none()
                && let Some(port) = source.ssh.as_ref().and_then(|ssh| ssh.local_port)
                && self.tunnels.values().any(|running| running.local_addr().port() == port)
            {
                let id = named.then(|| source.id.as_str().into());
                return Err(Refused::Port { id, port });
            }
            steps.push((source, Step::Build(reused)));
        }

        let mut reloaded = Reloaded::default();
        let mut plan = Vec::with_capacity(new.len());
        for (source, step) in steps {
            let Step::Build(reused) = step else {
                plan.push(Planned::Keep(source.id.clone()));
                reloaded.kept.push(source.id.clone());
                continue;
            };
            let running = old.iter().find(|running| running.id == source.id);
            let ping = running.is_none_or(|running| connection(running) != connection(source));
            let settled = self
                .metrics
                .source(&source.id)
                .map(|(_, check)| check)
                .filter(|check| !ping && check.settled());
            let built = sources::source(&self.process, source, named, reused, settled).await?;
            plan.push(Planned::Build(source, built, ping));
            if running.is_some() {
                reloaded.changed.push(source.id.clone());
            } else {
                reloaded.added.push(source.id.clone());
            }
        }
        reloaded.removed = old
            .iter()
            .filter(|running| new.iter().all(|source| source.id != running.id))
            .map(|running| running.id.clone())
            .collect();
        warm(&plan, named, &mut self.closing).await?;

        // Await nothing after the swap, so a stop cannot leave it half applied.
        let (watched, files) = (self.start.watched.clone(), loaded.files.clone());
        let watched = blocking(move || watched.follow(&files)).await;
        match &self.catalog {
            None => self.swap(plan, &reloaded)?,
            Some(catalog) => {
                catalog.entries.send_replace(Arc::new(loaded.entries));
            }
        }
        self.reconfigure(prepared, &sections, &mut reloaded);

        self.start.watched = watched;
        self.start.live.send_replace(config);
        self.start.log_level = loaded.log_level;
        Ok(reloaded)
    }

    /// Swaps in `plan`; replaced and removed sources close in the background.
    fn swap(&mut self, plan: Vec<Planned<'_>>, reloaded: &Reloaded) -> Result<(), Refused> {
        let mut slots = Vec::with_capacity(plan.len());
        let mut built = Vec::new();
        for planned in plan {
            match planned {
                Planned::Keep(id) => slots.push(Slot::Keep(id)),
                Planned::Build(_, source, _) => {
                    // Meter added sources before they serve; undo that if the remount fails.
                    if reloaded.added.contains(&source.id) {
                        self.metrics
                            .insert(source.id.clone(), source.backend, Arc::clone(&source.check));
                    }
                    slots.push(Slot::Mount(source.mount));
                    built.push((source.id, source.backend, source.tunnel, source.check));
                }
            }
        }
        let removed = self.server.remount(slots).map_err(|error| {
            for id in &reloaded.added {
                self.metrics.remove(id);
            }
            Refused::Remount(error)
        })?;
        let mut tunnels = Vec::new();
        for id in reloaded.changed.iter().chain(&reloaded.removed) {
            tunnels.extend(self.tunnels.remove(id));
        }
        for id in &reloaded.removed {
            self.metrics.remove(id);
        }
        for (id, backend, tunnel, check) in built {
            self.tunnels.extend(tunnel.map(|tunnel| (id.clone(), tunnel)));
            self.metrics.insert(id, backend, check);
        }
        while self.closing.try_join_next().is_some() {}
        self.closing.spawn(async move {
            removed.close().await;
            drop(tunnels);
        });
        Ok(())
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
                    || self
                        .catalog
                        .as_ref()
                        .is_some_and(|catalog| catalog.entries.borrow().model() != loaded.entries.model()),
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

/// Refuses the reload unless every added source, and every rebuilt one whose
/// [`connection`] changed, answers a ping within its connection timeout; on
/// refusal the built sources close on `closing` once their pings end.
/// Same-connection rebuilds are not pinged, so an outage does not hold back a policy edit.
async fn warm(plan: &[Planned<'_>], named: bool, closing: &mut JoinSet<()>) -> Result<(), Refused> {
    // Own tasks, so a timeout detaches a ping instead of cutting its connect.
    let mut pings: Vec<_> = plan
        .iter()
        .filter_map(|planned| match planned {
            Planned::Build(source, built, ping) => {
                Some((*source, built, ping.then(|| tokio::spawn(built.mount.ping()))))
            }
            Planned::Keep(_) => None,
        })
        .collect();
    let start = Instant::now();
    let mut silent = None;
    for (source, _, pinging) in &mut pings {
        let Some(ping) = pinging else { continue };
        let answered = tokio::time::timeout_at(start + ping_limit(source), ping).await;
        if answered.is_ok() {
            // Finished: awaiting its handle again would panic.
            *pinging = None;
        }
        if !matches!(answered, Ok(Ok(true))) {
            silent.get_or_insert(*source);
        }
    }
    let Some(first) = silent else {
        return Ok(());
    };
    for (_, built, ping) in pings {
        let (close, tunnel) = (built.mount.shutdown(), built.tunnel.clone());
        closing.spawn(async move {
            if let Some(ping) = ping {
                ping.await.ok();
            }
            close.await;
            drop(tunnel);
        });
    }
    Err(Refused::Unreachable {
        id: named.then(|| first.id.as_str().into()),
        after: ping_limit(first),
    })
}

/// A transient refusal's next attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Retry {
    /// When it runs.
    pub(crate) at: Instant,
    /// Backoff before jitter.
    delay: Duration,
}

impl Retry {
    /// The attempt after one with backoff `previous`.
    pub(crate) fn after(previous: Option<Duration>) -> Self {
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

/// A [`Step`] after its build, in config order.
enum Planned<'a> {
    Keep(String),
    /// Built; `true`: pinged before serving (added, or its [`connection`] changed).
    Build(&'a Source, Built, bool),
}

/// What a reload does with one source: keep it, or build it, through a reused tunnel if any.
enum Step {
    Keep,
    Build(Option<Arc<TunnelHandle>>),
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

fn fingerprint(configured: &Source) -> [u8; 32] {
    digest(configured, configured.secrets())
}

/// SHA-256 over what `configured`'s connect depends on: its SSH tunnel and every
/// database setting but pool, timeout, mode and result limits.
fn connection(configured: &Source) -> [u8; 32] {
    let database::Config {
        backend,
        host,
        port,
        tunnel: _,
        user,
        password,
        name,
        charset,
        ssl,
        ssl_ca,
        ssl_cert,
        ssl_key,
        ssl_verify_cert,
        ssl_verify_identity,
        readonly: _,
        max_pool_size: _,
        connection_timeout: _,
        query_timeout: _,
        max_query_timeout: _,
        page_size: _,
        max_cell_chars: _,
        max_response_chars: _,
    } = &configured.database;
    let ssh = &configured.ssh;
    let secrets = std::iter::once(password.as_ref()).chain(ssh.iter().flat_map(ssh::Config::secrets));
    digest(
        &(
            ssh,
            backend,
            host,
            port,
            user,
            name,
            charset,
            (ssl, ssl_verify_cert, ssl_verify_identity),
            ssl_ca,
            ssl_cert,
            ssl_key,
        ),
        secrets,
    )
}

/// SHA-256 over what `configured`'s SSH tunnel starts from; `None` without SSH.
pub(crate) fn tunnel(configured: &Source) -> Option<[u8; 32]> {
    let ssh = configured.ssh.as_ref()?;
    let database = &configured.database;
    Some(digest(&(ssh, &database.host, database.port), ssh.secrets()))
}

/// SHA-256 over `value`'s `Debug`, which hides secrets, plus the `secrets`.
pub(crate) fn digest<'a>(value: &impl Debug, secrets: impl IntoIterator<Item = Option<&'a SecretString>>) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(format!("{value:?}"));
    for secret in secrets {
        // Length-prefixed, so no two secret lists hash the same bytes.
        let bytes = secret.map_or(&[][..], |secret| secret.expose_secret().as_bytes());
        hasher.update([u8::from(secret.is_some())]);
        hasher.update(bytes.len().to_le_bytes());
        hasher.update(bytes);
    }
    hasher.finalize().into()
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use axum::body::{Body, to_bytes};
    use axum::http::{Method, Request, header};
    use dbmcp_config::{Configuration, Document, LoadOptions, load, load_with};
    use dbmcp_mcp::Server;
    use dbmcp_policy::Process;
    use dbmcp_types::{Config, Source, database, http, privacy, ssh};
    use rmcp::model::Implementation;
    use schemars::JsonSchema;
    use serde::Deserialize;
    use serde_json::Value;
    use tempfile::TempDir;
    use tokio::sync::watch;
    use tokio::time::Interval;
    use tokio_util::sync::CancellationToken;
    use tower::ServiceExt as _;
    use tracing::instrument::WithSubscriber as _;

    use super::{
        INTERVAL, Input, RETRY_MAX, Refused, Reloaded, Reloader, Retry, SourceError, Start, State, Watched, connection,
        fingerprint,
    };
    use crate::check::{CheckError, Drafts};
    use crate::extension::{Extension, Plugged, Reconfigure, plug};
    use crate::outcome::ReloadOutcome;
    use crate::sources;
    use crate::storage::{BoxFuture, Storage, Stored};

    const APPLIED: ReloadOutcome = ReloadOutcome::Applied {
        pending_restart: Vec::new(),
        broken: Vec::new(),
    };

    struct Fixture {
        dir: TempDir,
        server: Server,
        reloader: Reloader,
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
            let (loaded, sections) = load_with(&options, &fragments).expect("config loads");
            let configured = &loaded.config.sources;
            let process = Arc::new(
                Process::new(configured.iter().filter_map(|source| source.privacy.as_ref())).expect("process builds"),
            );
            let (mounts, tunnels, metrics) =
                sources::split(sources::build(&process, configured).await.expect("sources build"));
            let server = Server::new(Implementation::new("test", "0"), metrics.clone(), mounts);
            let start = Start {
                drafts: Drafts::new(
                    options,
                    fragments,
                    extensions.iter().map(|extension| extension.checker()).collect(),
                ),
                watched: Watched::new(&loaded.files),
                live: watch::Sender::new(Arc::new(loaded.config)),
                reloads: watch::Sender::new(None),
                tool_changes: watch::Sender::new(()).subscribe(),
                log_level: loaded.log_level,
                sections,
                extensions,
                stored: Stored::new(None, Vec::new()),
                feed: None,
            };
            let reloader = Reloader::new(start, process, server.clone(), metrics, tunnels);
            Self { dir, server, reloader }
        }

        async fn reload(&mut self, yaml: &str) -> Result<Reloaded, Refused> {
            if let Some(seen) = edit(&self.dir, &self.reloader, yaml) {
                self.reloader.see(seen);
            }
            self.reloader.reload().await
        }

        async fn tools(&self) -> Vec<String> {
            tools(&self.server).await
        }
    }

    #[tokio::test]
    async fn a_reload_leaves_the_sources_of_a_catalog_alone_and_names_the_broken() {
        use crate::Setup;
        use crate::follower::Follower;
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
        let metrics = crate::metrics::Metrics::new([]);
        let fake = Fake::new(vec![listed("1", "one"), broken("2", "two")]);
        let mut feed = feed(fake.clone(), Setup::FirstCall);
        feed.entries = loaded.entries;
        let mut follower = Follower::start(feed, Arc::clone(&process), server.clone(), metrics.clone())
            .await
            .expect("the catalog is read");
        let mut reloader = Reloader::new(
            start,
            process,
            server.clone(),
            metrics,
            std::collections::BTreeMap::new(),
        )
        .beside(Some(follower.view()));
        let before = tools(&server).await;
        assert!(before.contains(&"one_read".to_owned()), "{before:?}");

        std::fs::write(&env, "NAME=new\n").expect("edit env file");
        let ended = reloader.reload().await;
        reloader.reloaded(&ended, None);
        follower.step().await;

        assert_eq!(tools(&server).await, before);
        assert_eq!(
            fake.names(),
            ["old", "new"],
            "the catalog is read again with the new variables"
        );
        let applied = ReloadOutcome::Applied {
            pending_restart: Vec::new(),
            broken: vec!["two".to_owned()],
        };
        assert_eq!(*reloader.reloads().borrow(), Some(applied));

        std::fs::write(&file, "transport: http\nprivacy:\n  model: other.onnx\n").expect("edit config");
        let refused = reloader.reload().await.expect_err("the model loads only at the start");
        assert_eq!(refused.pending_restart(), Some(&["privacy.model".to_owned()][..]));
    }

    /// Adds `storage`, as after a start that applied its documents.
    fn store(reloader: &mut Reloader, storage: impl Storage) {
        reloader.start.stored = Stored::new(Some(Box::new(storage)), Vec::new());
        reloader.start.stored.settled(&APPLIED);
    }

    /// Sleeps `period` on the paused clock, then real time: SQLite connects on its own thread.
    async fn tick(period: std::time::Duration) {
        tokio::time::sleep(period).await;
        super::blocking(|| std::thread::sleep(std::time::Duration::from_millis(100))).await;
    }

    async fn tools(server: &Server) -> Vec<String> {
        let server = server.clone();
        let config = http::Config {
            host: http::Config::DEFAULT_HOST.into(),
            port: http::Config::DEFAULT_PORT,
            allowed_origins: http::Config::default_allowed_origins(),
            allowed_hosts: http::Config::default_allowed_hosts(),
            auth_token: None,
            allow_unauthenticated: true,
        };
        let router = crate::http::router(move || server.clone(), &config, &CancellationToken::new());
        let request = Request::builder()
            .method(Method::POST)
            .uri("/mcp/")
            .header(header::HOST, "localhost")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream")
            .body(Body::from(
                r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}"#,
            ))
            .expect("build request");
        let response = router.oneshot(request).await.expect("oneshot");
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.expect("body bytes");
        let reply: Value = serde_json::from_slice(&bytes).expect("JSON-RPC reply");
        let mut names: Vec<String> = reply["result"]["tools"]
            .as_array()
            .expect("tools")
            .iter()
            .map(|tool| tool["name"].as_str().expect("tool name").to_owned())
            .collect();
        names.sort_unstable();
        names
    }

    fn sqlite(ids: &[&str]) -> String {
        let entries = ids
            .iter()
            .map(|id| format!("  {id}:\n    database:\n      backend: sqlite\n      name: ':memory:'\n"))
            .collect::<Vec<_>>()
            .concat();
        format!("sources:\n{entries}")
    }

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|&id| id.to_owned()).collect()
    }

    fn configured(database: database::Config, privacy: Option<privacy::Config>, ssh: Option<ssh::Config>) -> Source {
        Source {
            id: Source::DEFAULT_ID.to_owned(),
            database,
            privacy,
            ssh,
        }
    }

    fn sqlite_memory() -> database::Config {
        database::Config {
            backend: database::Backend::Sqlite,
            name: Some(":memory:".into()),
            ..database::Config::default()
        }
    }

    /// A source carrying every secret, each set to `value`.
    fn secrets(value: &str) -> [Source; 4] {
        let secret = || Some(value.to_owned().into());
        let bastion = || ssh::Config {
            host: "bastion".into(),
            port: ssh::Config::DEFAULT_PORT,
            user: "ops".into(),
            password: None,
            key: None,
            key_passphrase: None,
            known_hosts: None,
            strict_host_key_checking: ssh::StrictHostKeyChecking::Yes,
            keepalive_interval: std::time::Duration::from_secs(ssh::Config::DEFAULT_KEEPALIVE_INTERVAL_SECS),
            local_port: None,
        };
        let mut database = sqlite_memory();
        database.password = secret();
        let password = configured(database, None, None);
        let ssh_password = configured(
            sqlite_memory(),
            None,
            Some(ssh::Config {
                password: secret(),
                ..bastion()
            }),
        );
        let passphrase = configured(
            sqlite_memory(),
            None,
            Some(ssh::Config {
                key_passphrase: secret(),
                ..bastion()
            }),
        );
        let key = configured(
            sqlite_memory(),
            Some(privacy::Config {
                key: secret(),
                ..privacy::Config::default()
            }),
            None,
        );
        [password, ssh_password, passphrase, key]
    }

    #[test]
    fn a_changed_secret_changes_the_fingerprint() {
        for (old, new) in secrets("old-secret").iter().zip(&secrets("new-secret")) {
            assert_eq!(format!("{old:?}"), format!("{new:?}"), "secrets never show in Debug");
            assert_ne!(fingerprint(old), fingerprint(new), "{old:?}");
        }
    }

    #[test]
    fn credentials_count_as_how_a_source_connects_and_pool_settings_do_not() {
        let running = configured(sqlite_memory(), None, None);
        let edited = |edit: fn(&mut database::Config)| {
            let mut database = sqlite_memory();
            edit(&mut database);
            connection(&configured(database, None, None))
        };

        assert_ne!(connection(&running), edited(|db| db.user = "other".into()));
        assert_ne!(
            connection(&running),
            edited(|db| db.password = Some("new".to_owned().into()))
        );
        assert_ne!(connection(&running), edited(|db| db.ssl = true));
        assert_ne!(connection(&running), edited(|db| db.ssl_verify_identity = false));
        assert_eq!(connection(&running), edited(|db| db.max_pool_size = 2));
        assert_eq!(connection(&running), edited(|db| db.connection_timeout = Some(1)));
    }

    #[test]
    fn a_config_loaded_twice_has_the_same_fingerprints() {
        let dir = tempfile::tempdir().expect("temp dir");
        let rules = (0..16)
            .map(|n| format!("    r{n}:\n      columns: [main.main.t.c{n}]\n      entity: EMAIL_ADDRESS\n"))
            .collect::<Vec<_>>()
            .concat();
        std::fs::write(
            dir.path().join("dbmcp.yaml"),
            format!("database:\n  backend: sqlite\n  name: ':memory:'\nprivacy:\n  rules:\n{rules}"),
        )
        .expect("write config");
        let config = || {
            let mut options = LoadOptions::default();
            options.config_files = vec!["dbmcp.yaml".into()];
            options.working_dir = dir.path().to_path_buf();
            load(&options).expect("config loads").config
        };
        let (first, second) = (config(), config());

        assert_eq!(fingerprint(&first.sources[0]), fingerprint(&second.sources[0]));
    }

    #[tokio::test]
    async fn an_added_source_is_mounted_beside_the_kept_ones() {
        let mut fixture = Fixture::start(&sqlite(&["sales", "crm"])).await;

        let reloaded = fixture
            .reload(&sqlite(&["sales", "crm", "hr"]))
            .await
            .expect("reload applies");

        assert_eq!(
            reloaded,
            Reloaded {
                added: ids(&["hr"]),
                kept: ids(&["sales", "crm"]),
                ..Reloaded::default()
            }
        );
        assert!(fixture.tools().await.contains(&"hr_read".to_owned()));
    }

    #[tokio::test]
    async fn a_removed_source_is_unmounted_and_unmetered() {
        let mut fixture = Fixture::start(&sqlite(&["sales", "crm", "hr"])).await;

        let reloaded = fixture
            .reload(&sqlite(&["sales", "crm"]))
            .await
            .expect("reload applies");

        assert_eq!(reloaded.removed, ids(&["hr"]));
        assert!(!fixture.tools().await.contains(&"hr_read".to_owned()));
        assert!(fixture.reloader.metrics.source("hr").is_none());
        assert!(fixture.reloader.metrics.source("sales").is_some());
    }

    #[tokio::test]
    async fn only_the_changed_source_is_rebuilt() {
        let mut fixture = Fixture::start(&sqlite(&["sales", "crm"])).await;
        let edited = sqlite(&["sales", "crm"]).replacen("':memory:'\n", "':memory:'\n      readonly: false\n", 1);

        let reloaded = fixture.reload(&edited).await.expect("reload applies");

        assert_eq!(
            reloaded,
            Reloaded {
                changed: ids(&["sales"]),
                kept: ids(&["crm"]),
                ..Reloaded::default()
            }
        );
        assert!(fixture.tools().await.contains(&"sales_write".to_owned()));
    }

    #[tokio::test]
    async fn a_second_source_renames_the_first_ones_tools() {
        let mut fixture = Fixture::start(&sqlite(&["sales"])).await;
        assert!(fixture.tools().await.contains(&"read".to_owned()));

        let reloaded = fixture
            .reload(&sqlite(&["sales", "crm"]))
            .await
            .expect("reload applies");

        assert_eq!(
            reloaded.changed,
            ids(&["sales"]),
            "rebuilt to name its id beside others"
        );
        let tools = fixture.tools().await;
        assert!(
            tools.contains(&"sales_read".to_owned()) && tools.contains(&"crm_read".to_owned()),
            "{tools:?}"
        );
    }

    #[tokio::test]
    async fn a_broken_file_keeps_the_running_sources_until_fixed() {
        let mut fixture = Fixture::start(&sqlite(&["sales"])).await;

        let refused = fixture
            .reload("sources: [\n")
            .await
            .expect_err("a broken file is refused");
        assert!(matches!(refused, Refused::Check(CheckError::Load(_))), "{refused:?}");
        assert_eq!(fixture.tools().await, ["explain", "objects", "read"]);

        fixture
            .reload(&sqlite(&["sales", "crm"]))
            .await
            .expect("the fixed file applies");
        assert!(fixture.tools().await.contains(&"crm_read".to_owned()));
    }

    #[tokio::test]
    async fn extensions_see_applied_reloads_only() {
        let mut fixture = Fixture::start(&sqlite(&["sales"])).await;
        let mut live = fixture.reloader.start.live.subscribe();
        let model = fixture.dir.path().join("ner");
        std::fs::create_dir(&model).expect("model dir");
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
            .map(|source| source.id.clone())
            .collect::<Vec<_>>();
        assert_eq!(ids_seen, ids(&["sales", "crm"]));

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
            assert_eq!(fixture.tools().await, ["explain", "objects", "read"], "{setting}");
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
        assert_eq!(edited.added, ids(&["crm"]));
        assert_eq!(edited.pending_restart, ["greeting"]);
        assert!(fixture.tools().await.contains(&"crm_read".to_owned()));

        let later = fixture
            .reload(&greeting(2, &["sales", "crm", "hr"]))
            .await
            .expect("a later source edit applies");
        assert_eq!(later.added, ids(&["hr"]));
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
        assert_eq!(waiting.added, ids(&["crm"]));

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
    async fn no_section_goes_live_when_a_later_extension_or_a_source_refuses() {
        let speaker = Speaker::default();
        let taken = Arc::clone(&speaker.0);
        let mut fixture = Fixture::extended(&greeting(1, &["sales"]), vec![plug(speaker), plug(Refuser)]).await;

        let refused = fixture
            .reload(&format!("farewell: 1\n{}", greeting(2, &["sales", "crm"])))
            .await
            .expect_err("the second extension refuses");
        assert_eq!(refused.to_string(), "extension: farewell: refused");
        assert_eq!(refused.kind(), "extension");
        assert!(!refused.transient(), "the same section is refused again");
        assert_eq!(fixture.tools().await, ["explain", "objects", "read"]);

        let unreachable = greeting(2, &["crm", "sales"]).replacen("':memory:'", "'/nonexistent-dbmcp-dir/crm.db'", 1);
        let refused = fixture.reload(&unreachable).await.expect_err("the source refuses");
        assert_eq!(refused.kind(), "unreachable");
        assert!(taken.lock().expect("taken lock").is_empty());

        let applied = fixture.reload(&greeting(2, &["sales"])).await.expect("applies");
        assert_eq!(applied.reconfigured, ["greeting"], "still changed after the refusals");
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
            assert_eq!(fixture.tools().await, ["explain", "objects", "read"], "{message}");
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
        assert!(fixture.tools().await.contains(&"crm_read".to_owned()));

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
        assert_eq!(refused.kind(), "load");
        assert_eq!(fixture.tools().await, ["explain", "objects", "read"]);
    }

    #[tokio::test]
    async fn a_restart_only_refusal_also_names_the_pending_extension_sections() {
        let mut fixture = Fixture::extended(&sqlite(&["sales"]), vec![plug(Greeter)]).await;

        let refused = fixture
            .reload(&format!("log_level: debug\n{}", greeting(2, &["sales"])))
            .await
            .expect_err("log_level needs a restart");

        assert_eq!(refused.pending_restart(), Some(&ids(&["log_level", "greeting"])[..]));
    }

    #[tokio::test]
    async fn a_source_needing_an_ner_model_not_loaded_at_start_keeps_the_running_sources() {
        let mut fixture = Fixture::start(&sqlite(&["sales"])).await;
        let model = fixture.dir.path().join("ner");
        std::fs::create_dir(&model).expect("model dir");
        let needs_model = format!(
            "privacy:\n  mode: full\n  model: {}\n{}",
            model.display(),
            sqlite(&["sales", "crm"])
        );

        let refused = fixture
            .reload(&needs_model)
            .await
            .expect_err("the model needs a restart");

        assert_eq!(refused.kind(), "restart");
        assert_eq!(refused.pending_restart(), Some(&ids(&["privacy.model"])[..]));
        assert_eq!(fixture.tools().await, ["explain", "objects", "read"]);
    }

    #[tokio::test]
    async fn a_rebuilt_source_that_moved_where_nothing_answers_keeps_the_running_one() {
        let mut fixture = Fixture::start(&sqlite(&["sales", "crm"])).await;
        let moved = sqlite(&["sales", "crm"]).replacen("':memory:'", "'/nonexistent-dbmcp-dir/sales.db'", 1);

        let refused = fixture.reload(&moved).await.expect_err("the new file does not open");

        assert!(
            matches!(&refused, Refused::Unreachable { id: Some(id), .. } if &**id == "sales"),
            "{refused:?}"
        );
        assert_eq!(refused.kind(), "unreachable");
        assert!(!refused.transient(), "a moved source waits for the next edit");
        assert!(fixture.server.ping().await, "the running sources still serve");
        assert!(fixture.reloader.metrics.source("sales").is_some());
    }

    #[tokio::test]
    async fn an_added_source_where_nothing_answers_is_not_mounted() {
        let mut fixture = Fixture::start(&sqlite(&["sales"])).await;
        let added = format!(
            "{}  crm:\n    database:\n      backend: sqlite\n      name: '/nonexistent-dbmcp-dir/crm.db'\n",
            sqlite(&["sales"])
        );

        let refused = fixture.reload(&added).await.expect_err("the added file does not open");

        assert!(
            matches!(&refused, Refused::Unreachable { id: Some(id), .. } if &**id == "crm"),
            "{refused:?}"
        );
        assert_eq!(fixture.tools().await, ["explain", "objects", "read"]);
        assert!(fixture.reloader.metrics.source("crm").is_none());
        while let Some(closed) = fixture.reloader.closing.join_next().await {
            assert!(closed.is_ok(), "a built source closes cleanly: {closed:?}");
        }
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
            .expect("same connection: not pinged");

        assert_eq!(reloaded.changed, ids(&["sales"]));
        assert!(
            fixture.reloader.start.live.borrow().sources[0].privacy.is_some(),
            "redaction is on at once"
        );
    }

    #[tokio::test]
    async fn a_rebuilt_source_on_its_running_connection_shares_the_settled_version_check() {
        let mut fixture = Fixture::start(&sqlite(&["sales"])).await;
        assert!(fixture.server.ping().await);
        let (_, running) = fixture.reloader.metrics.source("sales").expect("metered");
        assert!(running.settled(), "settled by the ping");

        fixture
            .reload(&format!("{}      max_pool_size: 2\n", sqlite(&["sales"])))
            .await
            .expect("reload applies");

        let (_, check) = fixture.reloader.metrics.source("sales").expect("metered");
        assert!(Arc::ptr_eq(&running, &check), "the same database's check is reused");
    }

    #[tokio::test]
    async fn a_rebuilt_source_on_its_running_connection_checks_again_while_unsettled() {
        let mut fixture = Fixture::start(&sqlite(&["sales"])).await;
        let (_, running) = fixture.reloader.metrics.source("sales").expect("metered");
        assert!(!running.settled(), "nothing connected yet");

        fixture
            .reload(&format!("{}      max_pool_size: 2\n", sqlite(&["sales"])))
            .await
            .expect("reload applies");

        let (_, check) = fixture.reloader.metrics.source("sales").expect("metered");
        assert!(
            !Arc::ptr_eq(&running, &check),
            "a fresh check under the source's current name"
        );
        assert!(fixture.server.ping().await);
        assert!(check.settled(), "settled by its first connection");
    }

    #[tokio::test]
    async fn a_rebuilt_source_settles_its_version_check_before_it_serves() {
        let mut fixture = Fixture::start(&sqlite(&["sales"])).await;

        fixture
            .reload(&sqlite(&["sales", "crm"]))
            .await
            .expect("reload applies");

        let (_, check) = fixture.reloader.metrics.source("crm").expect("metered");
        assert!(check.settled(), "warmed by the reload");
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

    pub(crate) fn free_port() -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .expect("free port")
            .port()
    }

    #[tokio::test]
    async fn a_rebuilt_source_keeps_its_tunnel_on_a_fixed_port() {
        let port = free_port();
        let mut fixture = Fixture::start(&tunnelled(port, "ops", &[])).await;

        let running = Arc::clone(&fixture.reloader.tunnels["sales"]);

        // Past the port check, and not pinged: it connects as before, though no bastion answers.
        let reloaded = fixture
            .reload(&tunnelled(port, "ops", &["crm"]))
            .await
            .expect("reload applies");

        assert_eq!(reloaded.changed, ids(&["sales"]));
        assert!(
            Arc::ptr_eq(&running, &fixture.reloader.tunnels["sales"]),
            "the tunnel is reused, not bound again"
        );
    }

    #[tokio::test]
    async fn a_new_tunnel_on_a_port_still_held_is_refused() {
        let port = free_port();
        let mut fixture = Fixture::start(&tunnelled(port, "ops", &[])).await;

        let refused = fixture
            .reload(&tunnelled(port, "admin", &[]))
            .await
            .expect_err("the port is still held");

        assert!(
            matches!(refused, Refused::Port { port: held, .. } if held == port),
            "{refused:?}"
        );
        assert_eq!(fixture.tools().await, ["explain", "objects", "read"]);
    }

    #[tokio::test]
    async fn a_new_tunnel_on_the_port_of_a_closing_one_waits_for_it_to_close() {
        let port = free_port();
        let mut fixture = Fixture::start(&tunnelled(port, "ops", &["crm"])).await;
        // Stands in for a call still running on the removed source.
        let _draining = Arc::clone(&fixture.reloader.tunnels["sales"]);
        fixture.reload(&sqlite(&["crm"])).await.expect("reload applies");

        let refused = fixture
            .reload(&tunnelled(port, "ops", &["crm"]))
            .await
            .expect_err("the removed tunnel has not closed yet");

        assert!(
            matches!(refused, Refused::Source(SourceError::Ssh { .. })),
            "{refused:?}"
        );
        assert!(refused.transient(), "retried once the tunnel closed");
    }

    #[tokio::test]
    async fn a_removed_tunnel_stops_once_its_source_closed() {
        let port = free_port();
        let mut fixture = Fixture::start(&tunnelled(port, "ops", &["crm"])).await;

        fixture.reload(&sqlite(&["crm"])).await.expect("reload applies");
        assert!(fixture.reloader.tunnels.is_empty());
        fixture.reloader.closed().await;

        // The aborted accept loop lets go of its listener when next polled.
        for _ in 0..100 {
            if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("port {port} still held after the removed source closed");
    }

    #[tokio::test(start_paused = true)]
    async fn the_watch_reloads_an_edit_and_stops_on_request() {
        let Fixture { dir, server, reloader } = Fixture::start(&sqlite(&["sales"])).await;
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

        fn changed(&mut self) -> BoxFuture<'_, bool> {
            Box::pin(async move { self.0.changed().await.is_ok() })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_storage_load_keeps_the_running_sources_until_it_loads() {
        let Fixture {
            dir: _dir,
            server,
            mut reloader,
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

    /// Storage that never changes, counting its `changed` calls.
    #[derive(Debug, Default)]
    struct Pending(Arc<AtomicUsize>);

    impl Storage for Pending {
        fn load(&self) -> BoxFuture<'_, Result<Vec<Document>, String>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn changed(&mut self) -> BoxFuture<'_, bool> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Box::pin(std::future::pending())
        }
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

        let state = reloader.running(Some(&seen), Input::Checked(Some(seen.clone())));

        assert_eq!(state, State::Reloading { backoff: None });
        assert_eq!(reloader.watched(), seen, "taken as read");
    }

    #[tokio::test]
    async fn a_second_check_reading_other_contents_waits_again() {
        let Fixture { dir, mut reloader, .. } = Fixture::start(&sqlite(&["sales"])).await;
        let first = edit(&dir, &reloader, &sqlite(&["sales", "crm"])).expect("new contents");
        let second = edit(&dir, &reloader, &sqlite(&["sales", "crm", "hr"])).expect("new contents");

        let state = reloader.running(Some(&first), Input::Checked(Some(second.clone())));

        assert_eq!(state, State::Running { pending: Some(second) });
    }

    #[tokio::test]
    async fn contents_written_back_drop_the_pending_change() {
        let Fixture { dir, mut reloader, .. } = Fixture::start(&sqlite(&["sales"])).await;
        let seen = edit(&dir, &reloader, &sqlite(&["sales", "crm"])).expect("new contents");

        let state = reloader.running(Some(&seen), Input::Checked(None));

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

        let edited = reloader.retrying(retry, Some(&seen), Input::Checked(Some(seen.clone())));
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

        let refused = reloader.reloaded(&Err(Refused::Restart(ids(&["log_level"]))), backoff);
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

    #[tokio::test(start_paused = true)]
    async fn a_pending_change_holds_back_a_due_retry() {
        let Fixture {
            dir: _dir,
            mut reloader,
            ..
        } = Fixture::start(&sqlite(&["sales"])).await;
        let mut ticks = ticked().await;

        tokio::select! {
            input = reloader.wait(&mut ticks, true, std::future::ready(())) => {
                panic!("the retry waits for the pending change, got {input:?}");
            }
            () = tokio::time::sleep(INTERVAL / 2) => {}
        }
        let input = reloader.wait(&mut ticks, false, std::future::ready(())).await;

        assert!(matches!(input, Input::Due(())), "{input:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_pending_change_holds_back_a_storage_change() {
        let Fixture {
            dir: _dir,
            mut reloader,
            ..
        } = Fixture::start(&sqlite(&["sales"])).await;
        let documents = watch::Sender::new(Vec::new());
        store(&mut reloader, documents.subscribe());
        documents.send_replace(vec![Document::new("settings", "log_level: info\n")]);
        let mut ticks = ticked().await;

        tokio::select! {
            input = reloader.wait(&mut ticks, true, std::future::pending::<()>()) => {
                panic!("the storage waits for the pending change, got {input:?}");
            }
            () = tokio::time::sleep(INTERVAL / 2) => {}
        }
        let input = reloader.wait(&mut ticks, false, std::future::pending::<()>()).await;

        assert!(matches!(input, Input::Storage), "{input:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn each_wait_asks_the_storage_again() {
        let Fixture {
            dir: _dir,
            mut reloader,
            ..
        } = Fixture::start(&sqlite(&["sales"])).await;
        let storage = Pending::default();
        let calls = Arc::clone(&storage.0);
        store(&mut reloader, storage);
        let mut ticks = ticked().await;

        for _ in 0..2 {
            let input = reloader.wait(&mut ticks, false, std::future::pending::<()>()).await;
            assert!(matches!(input, Input::Checked(None)), "{input:?}");
        }

        assert_eq!(calls.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn a_broken_section_degrades() {
        let mut fixture = Fixture::start(&sqlite(&["sales"])).await;
        assert!(!fixture.reloader.degraded());

        fixture.reloader.broken.insert("greeting".to_owned());

        assert!(fixture.reloader.degraded());
    }

    #[tokio::test]
    async fn only_a_failed_load_degrades_and_only_a_good_one_ends_it() {
        let sender = watch::Sender::new(Some(Vec::new()));
        let mut stored = Stored::new(Some(Box::new(Flaky(sender.subscribe()))), Vec::new());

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

    #[tokio::test]
    async fn a_reload_after_a_failed_storage_load_loads_it_again() {
        let Fixture {
            dir: _dir,
            server,
            mut reloader,
        } = Fixture::start(&sqlite(&["sales"])).await;
        let stored = watch::Sender::new(None);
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

        fn changed(&mut self) -> BoxFuture<'_, bool> {
            Storage::changed(&mut self.documents)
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

    #[derive(Clone, Default)]
    pub(crate) struct Log(Arc<Mutex<Vec<u8>>>);

    impl io::Write for Log {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().expect("log lock").extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Log {
        fn watch(reloader: Reloader) -> (Self, CancellationToken) {
            let (log, stop) = (Self::default(), CancellationToken::new());
            let watching = crate::lifecycle::watch(reloader, stop.clone());
            tokio::spawn(watching.with_subscriber(log.subscriber()));
            (log, stop)
        }

        pub(crate) fn install(&self) -> tracing::subscriber::DefaultGuard {
            tracing::subscriber::set_default(self.subscriber())
        }

        fn subscriber(&self) -> impl tracing::Subscriber + Send + Sync + use<> {
            let writer = self.clone();
            tracing_subscriber::fmt()
                .with_writer(move || writer.clone())
                .with_ansi(false)
                .without_time()
                .with_max_level(tracing::Level::DEBUG)
                .finish()
        }

        pub(crate) fn text(&self) -> String {
            String::from_utf8_lossy(&self.0.lock().expect("log lock")).into_owned()
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_restart_only_refusal_logs_the_settings_pending_a_restart() {
        let Fixture { dir, reloader, .. } = Fixture::start(&sqlite(&["sales"])).await;
        let (log, stop) = Log::watch(reloader);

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
        let (log, stop) = Log::watch(reloader);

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
        let (log, stop) = Log::watch(reloader);

        let edited = greeting(2, &["sales"]);
        std::fs::write(dir.path().join("dbmcp.yaml"), edited).expect("edit config");
        ticks_until(3, || reloads.borrow().is_some()).await;

        let pending = ReloadOutcome::Applied {
            pending_restart: ids(&["greeting"]),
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
        let (log, stop) = Log::watch(reloader);

        stored.send_replace(None);
        tokio::time::sleep(INTERVAL / 2).await;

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
        let (log, stop) = Log::watch(reloader);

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

    #[test]
    fn every_refusal_kind_is_a_published_reload_error_type() {
        let refusals = [
            Refused::Check(CheckError::Storage("unreachable".into())),
            Refused::Check(CheckError::Sections {
                problems: Vec::new(),
                warnings: Vec::new(),
            }),
            Refused::Restart(vec!["transport".into()]),
            Refused::Extension("refused".into()),
            Refused::Source(SourceError::Ssh {
                id: None,
                error: Box::new(dbmcp_ssh::SshError::MissingCredentials),
            }),
            Refused::Port { id: None, port: 1 },
            Refused::Source(SourceError::Privacy(dbmcp_policy::RedactorInitError::Ner(
                "model".into(),
            ))),
            Refused::Remount(dbmcp_mcp::RemountError::NotMounted("crm".into())),
            Refused::Unreachable {
                id: None,
                after: std::time::Duration::from_secs(1),
            },
        ];
        let mut kinds: Vec<_> = refusals.iter().map(Refused::kind).collect();
        kinds.sort_unstable();
        let mut published = dbmcp_telemetry::RELOAD_ERRORS;
        published.sort_unstable();

        assert_eq!(kinds, published, "a new refusal kind is a telemetry schema change");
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
