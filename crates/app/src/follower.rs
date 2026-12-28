//! [`Follower`]: keeps the server's sources in step with a [`Catalog`].

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::Hash;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::time::Duration;

use dbmcp_config::Entries;
use dbmcp_mcp::{Facts, Mount, Server, Slot, valid_id};
use dbmcp_policy::Process;
use dbmcp_sql::support::Check;
use dbmcp_types::Source;
use futures_util::{FutureExt as _, StreamExt as _, stream};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::{info, warn};

use crate::catalog::{Applied, Catalog, Changes, Listed, Setup, Snapshot};
use crate::error::{ErrorKind, named};
use crate::late::{self, Opener, SharedTunnel};
use crate::metrics::Metrics;
use crate::reload::{digest, tunnel};

/// How often the catalog is asked for changes nothing announced.
const INTERVAL: Duration = Duration::from_secs(1);

/// How many sources are set up at once at the start; each compiles its privacy patterns.
const SET_UPS: usize = 16;

pub(crate) struct Feed {
    pub(crate) catalog: Arc<dyn Catalog>,
    pub(crate) setup: Setup,
    pub(crate) entries: Entries,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Followed {
    pub(crate) unreadable: bool,
    /// Ids of the broken sources, sorted.
    pub(crate) broken: Vec<String>,
}

pub(crate) struct View {
    pub(crate) followed: watch::Receiver<Followed>,
    pub(crate) entries: watch::Sender<Arc<Entries>>,
}

impl View {
    pub(crate) fn broken(&self) -> Vec<String> {
        self.followed.borrow().broken.clone()
    }
}

impl Followed {
    pub(crate) fn degraded(&self) -> bool {
        self.unreadable || !self.broken.is_empty()
    }
}

pub(crate) struct Follower {
    catalog: Arc<dyn Catalog>,
    setup: Setup,
    /// Replaced by each applied reload, which asks for the snapshot again.
    entries: watch::Receiver<Arc<Entries>>,
    reloaded: watch::Sender<Arc<Entries>>,
    process: Arc<Process>,
    server: Server,
    metrics: Metrics,
    /// In catalog order, with fingerprints.
    listed: Vec<(Listed, [u8; 32])>,
    /// By key.
    mounted: HashMap<String, Mounted>,
    applied: Applied,
    followed: watch::Sender<Followed>,
    closing: TaskTracker,
    /// Cancelled once every source replaced so far has closed.
    closed: CancellationToken,
}

#[derive(Clone)]
struct Mounted {
    id: String,
    fingerprint: [u8; 32],
    broken: bool,
    /// `ssh.local_port`.
    port: Option<u16>,
    /// With the digest of its settings.
    tunnel: Option<([u8; 32], SharedTunnel)>,
}

struct Fresh {
    id: String,
    /// It binds a fixed port, which a replaced source may still hold.
    binds: bool,
    opener: Arc<dyn Opener>,
}

enum Fate<'a> {
    Serves(&'a Source),
    /// Its tools are not listed; a call is refused.
    Broken(String),
    /// Its id cannot be mounted.
    Left(String),
}

impl Follower {
    /// `server` must hold no sources yet.
    pub(crate) async fn start(
        feed: Feed,
        process: Arc<Process>,
        server: Server,
        metrics: Metrics,
    ) -> Result<Self, ErrorKind> {
        let closed = CancellationToken::new();
        closed.cancel();
        let (reloaded, entries) = watch::channel(Arc::new(feed.entries));
        let mut follower = Self {
            catalog: feed.catalog,
            setup: feed.setup,
            entries,
            reloaded,
            process,
            server,
            metrics,
            listed: Vec::new(),
            mounted: HashMap::new(),
            applied: Applied::default(),
            followed: watch::Sender::default(),
            closing: TaskTracker::new(),
            closed,
        };
        let fresh = follower.read(None).await.map_err(ErrorKind::Catalog)?;
        if follower.setup == Setup::Start && !follower.listed.is_empty() {
            let broken = follower.listed.iter().filter_map(|(listed, _)| {
                let reason = follower.applied.broken.get(&listed.key)?;
                Some(format!("{}{reason}", named(Some(&listed.id))))
            });
            let mut reasons: Vec<String> = broken.collect();
            let mut any = false;
            let mut ended = stream::iter(fresh.unwrap_or_default())
                .map(|Fresh { id, opener, .. }| async move { (id, opener.set_up().await) })
                .buffered(SET_UPS);
            while let Some((id, set_up)) = ended.next().await {
                match set_up {
                    Ok(()) => any = true,
                    Err(reason) => reasons.push(format!("{}{reason}", named(Some(&id)))),
                }
            }
            if !any {
                return Err(ErrorKind::Unserved(reasons));
            }
        }
        follower.settle();
        Ok(follower)
    }

    pub(crate) fn view(&self) -> View {
        View {
            followed: self.followed.subscribe(),
            entries: self.reloaded.clone(),
        }
    }

    pub(crate) fn closing(&self) -> TaskTracker {
        self.closing.clone()
    }

    /// Applies each change until `stop`, which never leaves one half applied.
    pub(crate) async fn follow(mut self, stop: CancellationToken) {
        let following = async {
            // A wake that brought nothing is not trusted again before the next interval.
            let mut wakes = true;
            loop {
                let woken = async {
                    let woken = AssertUnwindSafe(async { self.catalog.woken().await });
                    if !wakes || woken.catch_unwind().await.is_err() {
                        std::future::pending::<()>().await;
                    }
                };
                wakes = tokio::time::timeout(INTERVAL, woken).await.is_err();
                wakes |= self.step().await;
            }
        };
        stop.run_until_cancelled(following).await;
    }

    /// Returns whether anything changed.
    pub(crate) async fn step(&mut self) -> bool {
        let renewed = self.entries.has_changed().unwrap_or(false);
        let read = self.read((!renewed).then_some(self.applied.upto)).await;
        if renewed && read.is_err() {
            self.entries.mark_changed();
        }
        let was = self.followed.borrow().unreadable;
        match &read {
            Ok(_) if was => info!("the catalog can be read again"),
            Err(reason) if !was => warn!("the catalog cannot be read, keeping the running sources: {reason}"),
            _ => {}
        }
        if was != read.is_err() {
            self.followed.send_modify(|followed| followed.unreadable = !was);
        }
        let Ok(Some(fresh)) = read else {
            return false;
        };
        if self.setup == Setup::Start {
            for Fresh { binds, opener, .. } in fresh {
                let closed = self.closed.clone();
                tokio::spawn(async move {
                    if binds {
                        closed.cancelled().await;
                    }
                    opener.probe().await;
                });
            }
        }
        self.settle();
        true
    }

    /// `None` if nothing changed. Awaits only the catalog, so a dropped read applied nothing.
    async fn read(&mut self, since: Option<i64>) -> Result<Option<Vec<Fresh>>, String> {
        let entries = &self.entries.borrow_and_update().clone();
        let catalog = &self.catalog;
        let reading = async {
            let changes = match since {
                Some(since) => catalog.changes(since, entries).await?,
                None => Changes::Resync,
            };
            Ok(match changes {
                Changes::Unchanged => None,
                Changes::Delta { changed, gone, upto } => Some((changed, Some(gone), upto)),
                Changes::Resync => {
                    let Snapshot { sources, upto } = catalog.snapshot(entries).await?;
                    Some((sources, None, upto))
                }
            })
        };
        // A panic payload may quote values, so it is dropped unread.
        let read = AssertUnwindSafe(reading).catch_unwind().await;
        let Some((changed, gone, upto)) = read.unwrap_or_else(|_| Err("it panicked".to_owned()))? else {
            return Ok(None);
        };
        match gone {
            Some(gone) => {
                let gone: HashSet<String> = gone.into_iter().collect();
                self.listed.retain(|(listed, _)| !gone.contains(&listed.key));
            }
            None => self.listed.clear(),
        }
        let listed = self.listed.iter().enumerate();
        let mut places: HashMap<String, usize> =
            listed.map(|(place, (listed, _))| (listed.key.clone(), place)).collect();
        for listed in changed {
            let listed = self.taken(listed);
            if let Some(place) = places.get(&listed.0.key) {
                self.listed[*place] = listed;
            } else {
                places.insert(listed.0.key.clone(), self.listed.len());
                self.listed.push(listed);
            }
        }
        self.applied.upto = upto;
        Ok(Some(self.apply()))
    }

    /// Broken if it needs a model this process did not load.
    fn taken(&self, mut listed: Listed) -> (Listed, [u8; 32]) {
        if let Ok(source) = &mut listed.source {
            source.id.clone_from(&listed.id);
            if source
                .privacy
                .as_ref()
                .is_some_and(|privacy| !self.process.loaded(privacy))
            {
                listed.source = Err("privacy.model: not the one loaded at the start".to_owned());
            }
        }
        let secrets = listed.source.iter().flat_map(Source::secrets);
        let fingerprint = digest(&listed, secrets);
        (listed, fingerprint)
    }

    fn apply(&mut self) -> Vec<Fresh> {
        let mut slots = Vec::with_capacity(self.listed.len());
        let mut mounted = HashMap::with_capacity(self.listed.len());
        let (mut fresh, mut metered) = (Vec::new(), Vec::new());
        let (mut broken, mut new) = (BTreeMap::new(), Vec::new());
        let mut kept = 0;
        for ((listed, fingerprint), fate) in self.listed.iter().zip(self.fates()) {
            let Listed { key, id, labels, .. } = listed;
            let serving = match fate {
                Fate::Serves(source) => Some(source),
                Fate::Broken(reason) => {
                    broken.insert(key.clone(), reason);
                    None
                }
                Fate::Left(reason) => {
                    broken.insert(key.clone(), reason);
                    continue;
                }
            };
            let old = self.mounted.get(key);
            if let Some(old) = old
                && old.fingerprint == *fingerprint
                && old.broken == serving.is_none()
            {
                kept += 1;
                slots.push(Slot::Keep(id.clone()));
                mounted.insert(key.clone(), old.clone());
                continue;
            }
            let settings = serving.and_then(tunnel);
            // The same tunnel goes on, so a running call on the old source cannot hold its port against the new one.
            let running = old
                .and_then(|old| old.tunnel.clone())
                .filter(|(running, _)| Some(*running) == settings);
            let binds = running.is_none() && serving.and_then(port).is_some();
            let next = Mounted {
                id: id.clone(),
                fingerprint: *fingerprint,
                broken: serving.is_none(),
                port: serving.and_then(port),
                tunnel: running.or_else(|| Some((settings?, SharedTunnel::default()))),
            };
            new.push(key.clone());
            let mount = match serving {
                None => Mount::broken(id),
                Some(source) => {
                    let check = Arc::new(Check::new(Some(id.as_str().into())));
                    let tunnel = next.tunnel.as_ref().map_or_default(|(_, tunnel)| Arc::clone(tunnel));
                    let process = Arc::clone(&self.process);
                    let (mount, opener) = late::mount(source.clone(), process, Arc::clone(&check), tunnel);
                    metered.push((id.clone(), source.database.backend, check));
                    fresh.push(Fresh {
                        id: id.clone(),
                        binds,
                        opener,
                    });
                    mount
                }
            };
            slots.push(Slot::Mount(mount.with_facts(Facts {
                key: key.clone(),
                backend: serving.map(|source| source.database.backend.as_str()),
                labels: labels.clone(),
            })));
            mounted.insert(key.clone(), next);
        }
        match self.server.remount(slots) {
            Ok(removed) => {
                let serving: HashSet<&str> = mounted.values().filter(|now| !now.broken).map(|now| &*now.id).collect();
                for old in self.mounted.values().filter(|old| !serving.contains(&*old.id)) {
                    self.metrics.remove(&old.id);
                }
                for (id, backend, check) in metered {
                    self.metrics.insert(id, backend, check);
                }
                if kept < std::mem::replace(&mut self.mounted, mounted).len() {
                    let closed = CancellationToken::new();
                    let earlier = std::mem::replace(&mut self.closed, closed.clone());
                    self.closing.spawn(async move {
                        let _closed = closed.drop_guard();
                        removed.close().await;
                        earlier.cancelled().await;
                    });
                }
            }
            Err(error) => {
                fresh.clear();
                broken.extend(new.into_iter().map(|key| (key, error.to_string())));
            }
        }
        self.report(broken);
        fresh
    }

    fn fates(&self) -> Vec<Fate<'_>> {
        let held = |at: usize| self.mounted.get(&self.listed[at].0.key);
        let id = |at: usize| Some(&*self.listed[at].0.id).filter(|id| valid_id(id));
        let all = 0..self.listed.len();
        let ids = claim(all.clone(), id, |at, id| held(at).is_some_and(|old| old.id == id));
        let port = |at: usize| self.listed[at].0.source.as_ref().ok().and_then(port);
        let ports = claim(
            all.clone().filter(|at| id(*at).is_some_and(|id| ids[id] == *at)),
            port,
            |at, port| held(at).is_some_and(|old| old.port == Some(port)),
        );
        all.map(|at| {
            let Some(id) = id(at) else {
                return Fate::Left("id: must be 1 to 32 letters, digits or dashes".to_owned());
            };
            if ids[id] != at {
                return Fate::Left("id: also used by another source".to_owned());
            }
            let source = match &self.listed[at].0.source {
                Ok(source) => source,
                Err(reason) => return Fate::Broken(reason.clone()),
            };
            match port(at).map(|port| ports[&port]) {
                Some(holder) if holder != at => Fate::Broken(format!(
                    "ssh.local_port: also used by source `{}`",
                    self.listed[holder].0.id
                )),
                _ => Fate::Serves(source),
            }
        })
        .collect()
    }

    /// Logs each new reason once.
    fn report(&mut self, broken: BTreeMap<String, String>) {
        let before = std::mem::replace(&mut self.applied.broken, broken);
        let mut ids = Vec::new();
        for (listed, _) in &self.listed {
            let Some(reason) = self.applied.broken.get(&listed.key) else {
                continue;
            };
            if before.get(&listed.key) != Some(reason) {
                warn!(source = %listed.id, "a source does not serve: {reason}");
            }
            ids.push(listed.id.clone());
        }
        ids.sort_unstable();
        info!(sources = self.listed.len(), broken = ids.len(), "Catalog applied.");
        self.followed.send_if_modified(|followed| {
            let changed = followed.broken != ids;
            followed.broken = ids;
            changed
        });
    }

    fn settle(&self) {
        if catch_unwind(AssertUnwindSafe(|| self.catalog.settled(&self.applied))).is_err() {
            warn!("the catalog panicked in settled");
        }
    }
}

fn port(source: &Source) -> Option<u16> {
    source.ssh.as_ref()?.local_port
}

/// The source that `has` it already wins, else the first.
fn claim<T: Copy + Eq + Hash>(
    sources: impl Iterator<Item = usize>,
    wants: impl Fn(usize) -> Option<T>,
    has: impl Fn(usize, T) -> bool,
) -> HashMap<T, usize> {
    let mut claims = HashMap::new();
    for (at, wanted) in sources.filter_map(|at| Some((at, wants(at)?))) {
        if has(at, wanted) {
            claims.insert(wanted, at);
        } else {
            claims.entry(wanted).or_insert(at);
        }
    }
    claims
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::VecDeque;
    use std::path::PathBuf;
    use std::sync::Mutex;

    use dbmcp_config::{LoadOptions, load};
    use dbmcp_mcp::{Call, CallGuard, Check as Checked, Refusal, Verdict};
    use dbmcp_types::privacy;
    use rmcp::model::Implementation;
    use serde_json::Value;
    use tokio::sync::Notify;

    use super::*;
    use crate::late::tests::{fixture_key, free};
    use crate::reload::tests::{Log, free_port};
    use crate::sources::tests::{call, configured, http_config, sqlite_memory};
    use crate::storage::BoxFuture;

    #[derive(Clone, Default)]
    pub(crate) struct Fake(Arc<Shared>);

    #[derive(Default)]
    struct Shared {
        all: Mutex<Option<Snapshot>>,
        next: Mutex<VecDeque<Result<Changes, String>>>,
        wake: Notify,
        asked: Mutex<Vec<i64>>,
        settled: Mutex<Vec<Applied>>,
        /// What `${NAME}` was at each snapshot that could resolve it.
        names: Mutex<Vec<String>>,
    }

    impl Fake {
        pub(crate) fn new(sources: Vec<Listed>) -> Self {
            let fake = Self::default();
            fake.holds(sources, 1);
            fake
        }

        fn holds(&self, sources: Vec<Listed>, upto: i64) {
            *self.0.all.lock().expect("all lock") = Some(Snapshot { sources, upto });
        }

        pub(crate) fn push(&self, next: Result<Changes, String>) {
            self.0.next.lock().expect("next lock").push_back(next);
            self.0.wake.notify_one();
        }

        pub(crate) fn settled(&self) -> Vec<Applied> {
            std::mem::take(&mut *self.0.settled.lock().expect("settled lock"))
        }

        pub(crate) fn names(&self) -> Vec<String> {
            self.0.names.lock().expect("names lock").clone()
        }

        pub(crate) fn asked(&self) -> Vec<i64> {
            std::mem::take(&mut *self.0.asked.lock().expect("asked lock"))
        }
    }

    impl Catalog for Fake {
        fn snapshot<'a>(&'a self, entries: &'a Entries) -> BoxFuture<'a, Result<Snapshot, String>> {
            let entry = serde_json::json!({ "database": { "backend": "sqlite", "name": "${NAME}" } });
            if let Ok((source, _)) = entries.check("env", &entry, &BTreeMap::new()) {
                let name = source.database.name.expect("set");
                self.0.names.lock().expect("names lock").push(name);
            }
            let all = self.0.all.lock().expect("all lock").clone();
            Box::pin(async { all.ok_or_else(|| "store unreachable".to_owned()) })
        }

        fn changes<'a>(&'a self, since: i64, _: &'a Entries) -> BoxFuture<'a, Result<Changes, String>> {
            self.0.asked.lock().expect("asked lock").push(since);
            let next = self.0.next.lock().expect("next lock").pop_front();
            Box::pin(async {
                match next {
                    Some(Err(reason)) if reason == "panic" => panic!("the catalog broke"),
                    next => next.unwrap_or(Ok(Changes::Unchanged)),
                }
            })
        }

        fn woken(&self) -> BoxFuture<'_, ()> {
            Box::pin(self.0.wake.notified())
        }

        fn settled(&self, applied: &Applied) {
            self.0.settled.lock().expect("settled lock").push(applied.clone());
        }
    }

    pub(crate) fn feed(catalog: Fake, setup: Setup) -> Feed {
        Feed {
            catalog: Arc::new(catalog),
            setup,
            entries: load(&LoadOptions::default()).expect("defaults load").entries,
        }
    }

    /// Writable and in memory, so a table it holds tells whether it was replaced.
    pub(crate) fn sqlite(key: &str, id: &str) -> Listed {
        let mut source = configured(sqlite_memory(), None, None);
        source.database.readonly = false;
        listed(key, id, source)
    }

    fn listed(key: &str, id: &str, source: Source) -> Listed {
        Listed {
            key: key.to_owned(),
            id: id.to_owned(),
            labels: BTreeMap::new(),
            source: Ok(source),
        }
    }

    pub(crate) fn broken(key: &str, id: &str) -> Listed {
        Listed {
            source: Err("database.port: must be a number".to_owned()),
            ..sqlite(key, id)
        }
    }

    fn tunnelled(key: &str, id: &str, file: PathBuf, port: u16) -> Listed {
        listed(key, id, late::tests::tunnelled(file, port))
    }

    pub(crate) fn delta(changed: Vec<Listed>, gone: &[&str], upto: i64) -> Changes {
        Changes::Delta {
            changed,
            gone: gone.iter().map(|key| (*key).to_owned()).collect(),
            upto,
        }
    }

    struct Fixture {
        fake: Fake,
        follower: Follower,
        server: Server,
        router: axum::Router,
    }

    impl Fixture {
        async fn new(sources: Vec<Listed>) -> Self {
            Self::with(sources, Setup::FirstCall, |server| server)
                .await
                .expect("starts")
        }

        async fn with(
            sources: Vec<Listed>,
            setup: Setup,
            guard: impl FnOnce(Server) -> Server,
        ) -> Result<Self, ErrorKind> {
            let fake = Fake::new(sources);
            let metrics = Metrics::new([]);
            let server = guard(Server::new(
                Implementation::new("test", "0"),
                metrics.clone(),
                Vec::new(),
            ));
            let process = Arc::new(Process::new([]).expect("process builds"));
            let follower = Follower::start(feed(fake.clone(), setup), process, server.clone(), metrics).await?;
            let mounted = server.clone();
            let router = crate::http::router(move || mounted.clone(), &http_config(), &CancellationToken::new());
            Ok(Self {
                fake,
                follower,
                server,
                router,
            })
        }

        async fn change(&mut self, change: Changes) -> BTreeMap<String, String> {
            self.fake.settled();
            self.fake.push(Ok(change));
            self.follower.step().await;
            let mut settled = self.fake.settled();
            assert_eq!(settled.len(), 1, "settled once: {settled:?}");
            settled.remove(0).broken
        }

        async fn tools(&self) -> Vec<String> {
            let listed = call(&self.router, "tools/list", "{}").await;
            let tools = listed["tools"].as_array().expect("tools").iter();
            tools
                .map(|tool| tool["name"].as_str().expect("name").to_owned())
                .collect()
        }

        async fn ids(&self) -> Vec<String> {
            let mut ids: Vec<String> = self
                .tools()
                .await
                .iter()
                .filter_map(|name| Some(name.split_once('_')?.0.to_owned()))
                .collect();
            ids.dedup();
            ids
        }

        async fn run(&self, tool: &str, query: &str) -> Value {
            let params = serde_json::json!({ "name": tool, "arguments": { "query": query } });
            call(&self.router, "tools/call", &params.to_string()).await
        }

        /// Leaves a table in the source, which only the same open source still has.
        async fn mark(&self, prefix: &str) {
            let marked = self
                .run(&format!("{prefix}write"), "CREATE TABLE mark (id INTEGER)")
                .await;
            assert_ne!(marked["isError"], true, "{marked}");
        }

        async fn marked(&self, prefix: &str) -> bool {
            self.run(&format!("{prefix}read"), "SELECT id FROM mark").await["isError"] != true
        }
    }

    const ONE: [&str; 1] = ["one"];

    #[tokio::test]
    async fn sources_are_listed_in_catalog_order_and_one_alone_is_bare() {
        let two = Fixture::new(vec![sqlite("7", "zebra"), sqlite("3", "ant")]).await;
        let one = Fixture::new(vec![sqlite("7", "zebra")]).await;
        let none = Fixture::new(Vec::new()).await;

        assert_eq!(two.ids().await, ["zebra", "ant"]);
        assert!(one.tools().await.contains(&"read".to_owned()));
        assert_eq!(none.tools().await, Vec::<String>::new());
        assert_eq!(
            two.fake.settled(),
            [Applied {
                upto: 1,
                broken: BTreeMap::new()
            }]
        );
    }

    #[tokio::test]
    async fn a_delta_adds_edits_and_removes_without_touching_the_others() {
        let mut fixture = Fixture::new(vec![sqlite("1", "one"), sqlite("2", "two")]).await;
        fixture.mark("one_").await;
        fixture.mark("two_").await;
        let mut edited = sqlite("2", "two");
        edited.source.as_mut().expect("checked").database.page_size = 7;

        let broken = fixture.change(delta(vec![edited, sqlite("3", "three")], &[], 2)).await;

        assert!(broken.is_empty(), "{broken:?}");
        assert_eq!(fixture.ids().await, ["one", "two", "three"]);
        assert!(fixture.marked("one_").await, "it kept its connections");
        assert!(!fixture.marked("two_").await, "it was replaced");

        fixture.change(delta(Vec::new(), &["2", "unknown"], 3)).await;
        assert_eq!(fixture.ids().await, ["one", "three"]);

        fixture.change(delta(Vec::new(), &["3"], 4)).await;
        assert!(fixture.marked("").await, "alone it is bare, and still the same");
        fixture.follower.step().await;
        assert_eq!(fixture.fake.asked(), [1, 2, 3, 4], "each read names the last one");
    }

    #[tokio::test]
    async fn a_resync_replaces_only_what_differs() {
        let mut fixture = Fixture::new(vec![sqlite("1", "one"), sqlite("2", "two")]).await;
        fixture.mark("one_").await;
        fixture.fake.holds(vec![sqlite("4", "four"), sqlite("1", "one")], 9);

        fixture.change(Changes::Resync).await;

        assert_eq!(fixture.ids().await, ["four", "one"], "in the snapshot's order");
        assert!(fixture.marked("one_").await);
        fixture.fake.asked();
        fixture.follower.step().await;
        assert_eq!(fixture.fake.asked(), [9]);
    }

    #[tokio::test]
    async fn a_password_alone_replaces_its_source() {
        let mut fixture = Fixture::new(vec![sqlite("1", "one")]).await;
        fixture.mark("").await;
        let mut edited = sqlite("1", "one");
        edited.source.as_mut().expect("checked").database.password = Some("secret".into());

        fixture.change(delta(vec![edited], &[], 2)).await;

        assert!(!fixture.marked("").await);
    }

    #[tokio::test]
    async fn a_broken_source_fails_alone_and_recovers() {
        let mut fixture = Fixture::new(vec![sqlite("1", "one"), broken("2", "two")]).await;
        fixture.mark("one_").await;
        let mut followed = fixture.follower.view().followed;

        assert_eq!(fixture.ids().await, ONE);
        let refused = fixture.run("two_read", "SELECT 1").await.to_string();
        assert!(
            refused.contains("not serving") && !refused.contains("port"),
            "{refused}"
        );
        assert_eq!(fixture.fake.settled()[0].broken["2"], "database.port: must be a number");
        assert_eq!(followed.borrow_and_update().broken, ["two"]);

        let broken = fixture.change(delta(vec![sqlite("2", "two")], &[], 2)).await;

        assert!(broken.is_empty());
        assert_eq!(fixture.ids().await, ["one", "two"]);
        assert!(fixture.marked("one_").await);
        assert_eq!(*followed.borrow_and_update(), Followed::default());
    }

    #[tokio::test]
    async fn a_source_whose_id_is_invalid_or_taken_waits_for_a_free_one() {
        let mut fixture = Fixture::new(vec![
            sqlite("1", "one"),
            sqlite("2", "one"),
            sqlite("3", "no_good"),
            sqlite("4", "four"),
        ])
        .await;
        let first = fixture.fake.settled().remove(0).broken;
        assert_eq!(first.keys().collect::<Vec<_>>(), ["2", "3"]);
        assert_eq!(fixture.ids().await, ["one", "four"]);
        fixture.mark("four_").await;

        // It sorts first, but the running source keeps its id.
        let taken = fixture.change(delta(vec![sqlite("1", "four")], &[], 2)).await;
        assert_eq!(taken.keys().collect::<Vec<_>>(), ["1", "3"]);
        assert!(fixture.marked("four_").await);
        assert_eq!(fixture.ids().await, ["one", "four"], "source 2 got the freed id");

        let freed = fixture.change(delta(Vec::new(), &["4"], 3)).await;
        assert_eq!(freed.keys().collect::<Vec<_>>(), ["3"]);
        assert_eq!(fixture.ids().await, ["four", "one"]);
    }

    #[tokio::test]
    async fn two_sources_swap_their_ids_in_one_change() {
        let mut fixture = Fixture::new(vec![sqlite("1", "one"), sqlite("2", "two")]).await;

        let broken = fixture
            .change(delta(vec![sqlite("1", "two"), sqlite("2", "one")], &[], 2))
            .await;

        assert!(broken.is_empty(), "{broken:?}");
        assert_eq!(fixture.ids().await, ["two", "one"]);
    }

    #[tokio::test]
    async fn a_second_source_on_one_fixed_port_waits_until_it_is_free() {
        let port = free_port();
        let mut fixture = Fixture::new(vec![tunnelled("1", "one", fixture_key(), port), sqlite("2", "two")]).await;
        let shared = fixture
            .change(delta(vec![tunnelled("2", "two", fixture_key(), port)], &[], 2))
            .await;
        assert_eq!(shared["2"], "ssh.local_port: also used by source `one`");

        let freed = fixture.change(delta(Vec::new(), &["1"], 3)).await;

        assert!(freed.is_empty(), "{freed:?}");
        assert!(free(port), "nothing opened it");
        let answer = fixture.run("read", "SELECT 1 AS one").await;
        assert_eq!(answer["structuredContent"]["rows"][0]["one"], 1, "{answer}");
    }

    #[tokio::test]
    async fn a_relabelled_source_answers_through_its_tunnel_while_an_old_call_runs() {
        let port = free_port();
        let mut fixture = Fixture::new(vec![tunnelled("1", "one", fixture_key(), port)]).await;
        fixture.run("read", "SELECT 1").await;
        let slow =
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 30000000) SELECT max(i) FROM n";
        let router = fixture.router.clone();
        let running = tokio::spawn(async move {
            let params = serde_json::json!({ "name": "read", "arguments": { "query": slow } });
            call(&router, "tools/call", &params.to_string()).await
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        let mut relabelled = tunnelled("1", "one", fixture_key(), port);
        relabelled.labels.insert("team".to_owned(), "hr".to_owned());

        fixture.change(delta(vec![relabelled], &[], 2)).await;
        let answer = fixture.run("read", "SELECT 1 AS one").await;

        assert!(!running.is_finished(), "the old source still holds the port");
        assert_eq!(answer["structuredContent"]["rows"][0]["one"], 1, "{answer}");
        running.abort();
    }

    #[tokio::test]
    async fn a_model_the_process_did_not_load_breaks_only_its_source() {
        let model = privacy::Config {
            model: Some("other.onnx".into()),
            ..privacy::Config::default()
        };
        let source = configured(sqlite_memory(), Some(model), None);
        let fixture = Fixture::new(vec![sqlite("1", "one"), listed("2", "two", source)]).await;

        assert!(fixture.fake.settled()[0].broken["2"].starts_with("privacy.model"));
        assert_eq!(fixture.ids().await, ONE);
    }

    struct ByKey;

    impl CallGuard for ByKey {
        fn check<'a>(&'a self, call: &'a Call<'a>) -> Checked<'a> {
            let granted = call.facts.is_some_and(|facts| {
                facts.key == "1" && facts.backend == Some("sqlite") && !facts.labels.contains_key("off")
            });
            Box::pin(std::future::ready(if granted {
                Verdict::allow()
            } else {
                Verdict::deny(Refusal::new("not granted"))
            }))
        }
    }

    #[tokio::test]
    async fn a_guard_by_key_and_label_follows_a_rename_and_a_relabelling() {
        let sources = vec![sqlite("1", "one"), sqlite("2", "two")];
        let mut fixture = Fixture::with(sources, Setup::FirstCall, |server| server.guard("key", ByKey))
            .await
            .expect("starts");
        assert_eq!(fixture.ids().await, ONE);

        fixture.change(delta(vec![sqlite("1", "renamed")], &[], 2)).await;
        assert_eq!(fixture.ids().await, ["renamed"]);

        let mut off = sqlite("1", "renamed");
        off.labels.insert("off".to_owned(), String::new());
        fixture.change(delta(vec![off], &[], 3)).await;
        assert_eq!(fixture.ids().await, Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_change_the_server_refuses_is_settled_as_broken() {
        let mut fixture = Fixture::new(vec![sqlite("1", "one"), sqlite("2", "two")]).await;
        // Behind the follower's back, so the source it keeps is gone.
        fixture.server.remount(Vec::new()).expect("remounts").close().await;

        let broken = fixture.change(delta(vec![sqlite("3", "three")], &[], 2)).await;

        assert_eq!(broken.keys().collect::<Vec<_>>(), ["3"], "{broken:?}");
        fixture.follower.step().await;
        assert_eq!(fixture.fake.asked(), [1, 2], "the change counts as read");
    }

    #[tokio::test]
    async fn an_unreadable_catalog_fails_the_start() {
        let fake = Fake::default();
        let process = Arc::new(Process::new([]).expect("process builds"));
        let server = Server::new(Implementation::new("test", "0"), (), Vec::new());

        let started = Follower::start(feed(fake.clone(), Setup::Start), process, server, Metrics::new([])).await;

        let error = started.err().expect("the start fails");
        assert!(
            matches!(&error, ErrorKind::Catalog(reason) if reason == "store unreachable"),
            "{error}"
        );
        assert!(fake.settled().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn an_outage_keeps_the_last_sources_and_is_logged_once() {
        let log = Log::default();
        let _logging = log.install();
        let Fixture {
            fake, follower, router, ..
        } = Fixture::new(vec![sqlite("1", "one"), sqlite("2", "two")]).await;
        let mut followed = follower.view().followed;
        fake.push(Err("store unreachable".to_owned()));
        fake.push(Err("panic".to_owned()));
        fake.push(Err("store unreachable".to_owned()));
        fake.push(Ok(delta(Vec::new(), &["2"], 2)));
        fake.settled();
        let stop = CancellationToken::new();

        let following = async {
            followed.wait_for(|now| now.unreadable).await.expect("follower lives");
            let listed = call(&router, "tools/list", "{}").await;
            assert_eq!(
                listed["tools"].as_array().map(Vec::len),
                Some(8),
                "both serve: {listed}"
            );
            followed.wait_for(|now| !now.unreadable).await.expect("follower lives");
            tokio::time::sleep(INTERVAL * 2).await;
            stop.cancel();
        };
        tokio::join!(follower.follow(stop.clone()), following);

        assert_eq!(
            fake.settled(),
            [Applied {
                upto: 2,
                broken: BTreeMap::new()
            }]
        );
        assert_eq!(log.text().matches("cannot be read").count(), 1, "{}", log.text());
        assert_eq!(log.text().matches("can be read again").count(), 1, "{}", log.text());
    }

    #[tokio::test(start_paused = true)]
    async fn a_wake_applies_at_once_and_one_without_news_does_not_spin() {
        let Fixture { fake, follower, .. } = Fixture::new(Vec::new()).await;
        let mut followed = follower.view().followed;
        let stop = CancellationToken::new();

        let waking = async {
            tokio::time::sleep(INTERVAL / 2).await;
            let start = tokio::time::Instant::now();
            fake.push(Ok(delta(vec![broken("1", "one")], &[], 2)));
            followed
                .wait_for(|now| !now.broken.is_empty())
                .await
                .expect("follower lives");
            assert_eq!(start.elapsed(), Duration::ZERO);

            tokio::time::sleep(INTERVAL).await;
            fake.asked();
            for _ in 0..20 {
                fake.0.wake.notify_one();
                tokio::task::yield_now().await;
            }
            assert!(fake.asked().len() <= 2);
            stop.cancel();
        };
        tokio::join!(follower.follow(stop.clone()), waking);
    }

    #[tokio::test]
    async fn set_up_at_the_start_a_bad_key_fails_alone_and_its_call_tries_again() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (missing, ports) = (dir.path().join("key"), [free_port(), free_port()]);
        let sources = || {
            vec![
                tunnelled("1", "one", fixture_key(), ports[0]),
                tunnelled("2", "two", missing.clone(), ports[1]),
            ]
        };

        let late = Fixture::new(sources()).await;
        assert!(free(ports[0]), "nothing opens before its first call");
        late.server.shutdown().await;

        let early = Fixture::with(sources(), Setup::Start, |server| server)
            .await
            .expect("one serves");
        assert!(!free(ports[0]), "its tunnel listens");
        assert!(early.fake.settled()[0].broken.is_empty(), "a tunnel is not a setting");

        std::fs::copy(fixture_key(), &missing).expect("copy the key");
        let answer = early.run("two_read", "SELECT 1 AS one").await;
        assert_eq!(answer["structuredContent"]["rows"][0]["one"], 1, "{answer}");
    }

    #[tokio::test]
    async fn the_start_fails_with_every_reason_if_no_source_can_be_set_up() {
        let sources = || {
            vec![
                broken("1", "one"),
                tunnelled("2", "two", "/missing/key".into(), free_port()),
            ]
        };

        let error = Fixture::with(sources(), Setup::Start, |server| server)
            .await
            .err()
            .expect("the start fails");
        let late = Fixture::with(sources(), Setup::FirstCall, |server| server).await;
        let empty = Fixture::with(Vec::new(), Setup::Start, |server| server).await;

        let text = error.to_string();
        assert!(
            text.contains("one") && text.contains("database.port") && text.contains("/missing/key"),
            "{text}"
        );
        assert!(late.is_ok() && empty.is_ok());
    }

    #[tokio::test]
    async fn a_changed_source_is_set_up_in_the_background_and_a_silent_one_is_logged() {
        let log = Log::default();
        let _logging = log.install();
        let port = free_port();
        let start = vec![tunnelled("1", "one", fixture_key(), port)];
        let mut fixture = Fixture::with(start, Setup::Start, |server| server)
            .await
            .expect("starts");
        // The same fixed port, which the replaced tunnel still holds.
        let mut edited = tunnelled("1", "one", fixture_key(), port);
        edited.source.as_mut().expect("checked").database.port = 7;
        let mut silent = sqlite("2", "two");
        silent.source.as_mut().expect("checked").database.name = Some("/missing/dir/x.db".to_owned());

        fixture.change(delta(vec![edited, silent], &[], 2)).await;

        tokio::time::timeout(Duration::from_secs(10), async {
            while !log.text().contains("did not answer") || free(port) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("probed: {}", log.text()));
        let text = log.text();
        assert!(!text.contains("could not be opened"), "the port was free again: {text}");
        assert_eq!(text.matches("did not answer").count(), 1, "{text}");
        assert!(text.contains("two"), "{text}");
    }

    #[tokio::test]
    async fn replaced_sources_close_on_the_tracker() {
        let mut fixture = Fixture::new(vec![sqlite("1", "one")]).await;
        fixture.mark("").await;
        let closing = fixture.follower.closing();
        assert!(closing.is_empty());

        fixture.change(delta(Vec::new(), &["1"], 2)).await;

        assert_eq!(closing.len(), 1);
        closing.close();
        tokio::time::timeout(Duration::from_secs(5), closing.wait())
            .await
            .expect("closes");
    }
}
