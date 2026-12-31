//! [`Follower`]: keeps the server's sources in step with a [`Catalog`].

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::time::Duration;

use dbmcp_config::Entries;
use dbmcp_mcp::Server;
use dbmcp_policy::Process;
use dbmcp_types::Source;
use futures_util::FutureExt as _;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::{info, warn};

use crate::catalog::{Applied, Catalog, Changes, Listed, Setup, Snapshot};
use crate::error::ErrorKind;
use crate::metrics::Metrics;
use crate::sources::Sources;

/// How often the catalog is asked for changes nothing announced.
const INTERVAL: Duration = Duration::from_secs(1);

pub(crate) struct Feed {
    pub(crate) catalog: Arc<dyn Catalog>,
    pub(crate) setup: Setup,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Followed {
    pub(crate) unreadable: bool,
    /// Ids of the broken sources, sorted.
    pub(crate) broken: Vec<String>,
}

impl Followed {
    pub(crate) fn degraded(&self) -> bool {
        self.unreadable || !self.broken.is_empty()
    }
}

pub(crate) struct Follower {
    catalog: Arc<dyn Catalog>,
    entries: watch::Receiver<Arc<Entries>>,
    reloaded: watch::Sender<Arc<Entries>>,
    sources: Sources,
    /// The change last read.
    upto: i64,
    /// Whether to read the snapshot next; stays set until that succeeds.
    due: bool,
    followed: watch::Sender<Followed>,
}

impl Follower {
    /// `server` must hold no sources yet.
    pub(crate) async fn start(
        feed: Feed,
        entries: Arc<Entries>,
        process: Arc<Process>,
        server: Server,
        metrics: Metrics,
    ) -> Result<Self, ErrorKind> {
        let (reloaded, entries) = watch::channel(entries);
        let mut follower = Self {
            catalog: feed.catalog,
            entries,
            reloaded,
            sources: Sources::new(feed.setup, process, server, metrics),
            upto: 0,
            due: true,
            followed: watch::Sender::default(),
        };
        let read = follower.read().await.map_err(ErrorKind::Catalog)?;
        let started = follower
            .sources
            .first(read.map_or_default(|(changed, _)| changed))
            .await;
        follower.applied();
        started.map_err(|reasons| ErrorKind::Unserved { catalog: true, reasons })?;
        follower.settle();
        Ok(follower)
    }

    pub(crate) fn valid(&self) -> impl Iterator<Item = &Source> {
        self.sources.valid()
    }

    pub(crate) fn followed(&self) -> watch::Receiver<Followed> {
        self.followed.subscribe()
    }

    /// Replacing what it holds has the next read take the new entries.
    pub(crate) fn entries(&self) -> watch::Sender<Arc<Entries>> {
        self.reloaded.clone()
    }

    pub(crate) fn closing(&self) -> TaskTracker {
        self.sources.closing()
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
        let read = self.read().await;
        let was = self.followed.borrow().unreadable;
        match &read {
            Ok(_) if was => info!("the catalog can be read again"),
            Err(reason) if !was => warn!("the catalog cannot be read, keeping the running sources: {reason}"),
            _ => {}
        }
        if was != read.is_err() {
            self.followed.send_modify(|followed| followed.unreadable = !was);
        }
        let Ok(Some((changed, gone))) = read else {
            return false;
        };
        self.sources.apply(changed, gone);
        self.applied();
        self.settle();
        true
    }

    /// What to [apply](Sources::apply); `None` if nothing changed. A dropped read loses nothing.
    async fn read(&mut self) -> Result<Option<(Vec<Listed>, Option<Vec<String>>)>, String> {
        let entries = {
            // One borrow for both, or entries sent in between would count as seen.
            let current = self.entries.borrow_and_update();
            self.due |= current.has_changed();
            Arc::clone(&current)
        };
        let reading = async {
            let changes = if self.due {
                Changes::Resync
            } else {
                self.catalog.changes(self.upto, &entries).await?
            };
            Ok(match changes {
                Changes::Unchanged => None,
                Changes::Delta { changed, gone, upto } => Some((changed, Some(gone), upto)),
                Changes::Resync => {
                    self.due = true;
                    let Snapshot { sources, upto } = self.catalog.snapshot(&entries).await?;
                    self.due = false;
                    Some((sources, None, upto))
                }
            })
        };
        // A panic payload may quote values, so it is dropped unread.
        let read = AssertUnwindSafe(reading).catch_unwind().await;
        let Some((changed, gone, upto)) = read.unwrap_or_else(|_| Err("it panicked".to_owned()))? else {
            return Ok(None);
        };
        self.upto = upto;
        Ok(Some((changed, gone)))
    }

    /// Logs and publishes what the sources hold now.
    fn applied(&self) {
        let ids = self.sources.broken_ids();
        info!(sources = self.sources.count(), broken = ids.len(), "Catalog applied.");
        self.followed.send_if_modified(|followed| {
            let changed = followed.broken != ids;
            followed.broken = ids;
            changed
        });
    }

    fn settle(&self) {
        let applied = Applied {
            upto: self.upto,
            broken: self.sources.broken().clone(),
        };
        if catch_unwind(AssertUnwindSafe(|| self.catalog.settled(&applied))).is_err() {
            warn!("the catalog panicked in settled");
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::{BTreeMap, VecDeque};
    use std::path::PathBuf;
    use std::sync::Mutex;

    use dbmcp_config::{LoadOptions, load};
    use dbmcp_mcp::{Call, CallGuard, Check as Checked, Refusal, Verdict};
    use dbmcp_testing::log::Capture;
    use dbmcp_testing::net::{free_port, is_free};
    use dbmcp_types::{SourceIdError, privacy};
    use rmcp::model::Implementation;
    use serde_json::Value;
    use tokio::sync::Notify;

    use super::*;
    use crate::late::tests::{fixture_key, tunnelled as configured_tunnel};
    use crate::sources::tests::{call, configured, http_config, listed_tools, sqlite_memory, tools};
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

        pub(crate) fn holds(&self, sources: Vec<Listed>, upto: i64) {
            *self.0.all.lock().expect("all lock") = Some(Snapshot { sources, upto });
        }

        fn forgets(&self) {
            *self.0.all.lock().expect("all lock") = None;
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
            if let Some(name) = name(entries) {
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

    pub(crate) fn entries() -> Arc<Entries> {
        Arc::new(load(&LoadOptions::default()).expect("defaults load").entries)
    }

    pub(crate) fn served() -> watch::Sender<Arc<Entries>> {
        watch::Sender::new(entries())
    }

    /// `${NAME}` as `entries` resolve it; `None` if the entry is invalid.
    pub(crate) fn name(entries: &Entries) -> Option<String> {
        let entry = serde_json::json!({ "database": { "backend": "sqlite", "name": "${NAME}" } });
        let (source, _) = entries.check("env", &entry, &BTreeMap::new()).ok()?;
        source.database.name
    }

    pub(crate) fn feed(catalog: Fake, setup: Setup) -> Feed {
        Feed {
            catalog: Arc::new(catalog),
            setup,
        }
    }

    /// Writable and in memory, so a table it holds tells whether it was replaced.
    pub(crate) fn sqlite(key: &str, id: &str) -> Listed {
        let mut source = configured(Source::DEFAULT_ID, sqlite_memory(), None, None);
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

    pub(crate) fn tunnelled(key: &str, id: &str, file: PathBuf, port: u16) -> Listed {
        listed(key, id, configured_tunnel(file, port))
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
            let metrics = Metrics::default();
            let server = guard(Server::new(
                Implementation::new("test", "0"),
                metrics.clone(),
                Vec::new(),
            ));
            let process = Arc::new(Process::new([]).expect("process builds"));
            let follower =
                Follower::start(feed(fake.clone(), setup), entries(), process, server.clone(), metrics).await?;
            let mounted = server.clone();
            let router = crate::http::router(move || mounted.clone(), &http_config(0), &CancellationToken::new());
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

        async fn ids(&self) -> Vec<String> {
            let mut ids: Vec<String> = listed_tools(&self.server)
                .await
                .iter()
                .filter_map(|name| Some(dbmcp_types::SourceId::split_tool(name)?.0.to_owned()))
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
        assert!(tools(&one.server).await.contains(&"read".to_owned()));
        assert_eq!(tools(&none.server).await, Vec::<String>::new());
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
    async fn a_resync_whose_snapshot_fails_stays_due() {
        let mut fixture = Fixture::new(vec![sqlite("1", "one")]).await;
        fixture.fake.forgets();
        fixture.fake.push(Ok(Changes::Resync));
        fixture.follower.step().await;
        assert!(fixture.follower.followed().borrow().unreadable);

        fixture.fake.holds(vec![sqlite("1", "one"), sqlite("2", "two")], 2);
        fixture.follower.step().await;

        assert_eq!(fixture.ids().await, ["one", "two"]);
        assert!(!fixture.follower.followed().borrow().unreadable);
        assert_eq!(fixture.fake.asked(), [1], "the snapshot is read without asking again");
        fixture.follower.step().await;
        assert_eq!(fixture.fake.asked(), [2], "once read, it is no longer due");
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
        let mut followed = fixture.follower.followed();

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
    async fn a_source_whose_id_breaks_the_source_id_rule_is_broken() {
        let mut fixture = Fixture::new(vec![sqlite("1", "one"), sqlite("2", "two")]).await;

        let broken = fixture
            .change(delta(vec![sqlite("3", "Sales"), sqlite("4", "-ops")], &[], 2))
            .await;

        for key in ["3", "4"] {
            assert_eq!(broken[key], SourceIdError.to_string(), "{key}");
        }
        assert_eq!(fixture.ids().await, ["one", "two"]);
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
        assert!(is_free(port), "nothing opened it");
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
        let source = configured(Source::DEFAULT_ID, sqlite_memory(), Some(model), None);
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

        let started = Follower::start(
            feed(fake.clone(), Setup::Start),
            entries(),
            process,
            server,
            Metrics::default(),
        )
        .await;

        let error = started.err().expect("the start fails");
        assert!(
            matches!(&error, ErrorKind::Catalog(reason) if reason == "store unreachable"),
            "{error}"
        );
        assert!(fake.settled().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn an_outage_keeps_the_last_sources_and_is_logged_once() {
        let log = Capture::default();
        let _logging = log.install();
        let Fixture {
            fake, follower, server, ..
        } = Fixture::new(vec![sqlite("1", "one"), sqlite("2", "two")]).await;
        let mut followed = follower.followed();
        fake.push(Err("store unreachable".to_owned()));
        fake.push(Err("panic".to_owned()));
        fake.push(Err("store unreachable".to_owned()));
        fake.push(Ok(delta(Vec::new(), &["2"], 2)));
        fake.settled();
        let stop = CancellationToken::new();

        let following = async {
            followed.wait_for(|now| now.unreadable).await.expect("follower lives");
            let listed = tools(&server).await;
            assert_eq!(listed.len(), 8, "both serve: {listed:?}");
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
        let mut followed = follower.followed();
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
        assert!(is_free(ports[0]), "nothing opens before its first call");
        late.server.shutdown().await;

        let early = Fixture::with(sources(), Setup::Start, |server| server)
            .await
            .expect("one serves");
        assert!(!is_free(ports[0]), "its tunnel listens");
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
        let log = Capture::default();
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
            while !log.text().contains("did not answer") || is_free(port) {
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
