//! [`Storage`]: config a build keeps outside the config files; [`Stored`]: what the app last read of it.

use std::fmt::Debug;
use std::pin::Pin;

use dbmcp_config::Document;
use tokio::time::Instant;
use tracing::{info, warn};

use crate::outcome::ReloadOutcome;
use crate::reload::INTERVAL;

/// A boxed `Send` future, so [`Storage`] stays object safe.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Where a build keeps YAML that is not in the config files.
///
/// The app loads it once before the first config load and again after each new
/// [`Storage::revision`]; its documents are read after the config files, as
/// `stored_dir/<name>`. The revision is read before each load, so a change made
/// during a load is seen at the next poll.
pub trait Storage: Debug + Send + Sync + 'static {
    /// Reads the stored YAML.
    ///
    /// # Errors
    ///
    /// A value-free reason: the start fails with it, a reload is refused.
    fn load(&self) -> BoxFuture<'_, Result<Vec<Document>, String>>;

    /// The stored YAML's version; asked every two seconds, so it must be cheap.
    ///
    /// Compared for equality only: any other value, a smaller one too, loads the
    /// YAML again. A value that never changes never reloads. The app drops the
    /// future at each file check, so a read that takes two seconds or more
    /// never finishes and the change is never seen.
    ///
    /// # Errors
    ///
    /// A value-free reason, logged once; the running config keeps serving and the
    /// next poll asks again. A failure at the start makes the first read a change.
    fn revision(&self) -> BoxFuture<'_, Result<i64, String>>;

    /// Resolves when a new revision can be read, so it applies at once. Cancel-safe.
    ///
    /// Without such a signal, return [`pending`](std::future::pending). A wake
    /// that brings no new revision is not trusted again before the next poll.
    fn woken(&self) -> BoxFuture<'_, ()>;

    /// How the config from the last [`Storage::load`] ended: at the start once
    /// the transport listens, then after each reload from a new load until one applies.
    ///
    /// Stdio listens at once, so a failed handshake comes after it. A start on the
    /// [`fallback`](Self::fallback) settles as [`Refused`](ReloadOutcome::Refused).
    fn settled(&self, outcome: &ReloadOutcome) {
        let _ = outcome;
    }

    /// Older YAML that served before, for a start the newest documents fail.
    ///
    /// Asked at most once, when the start's storage load, config check or an
    /// [`Extension::init`](crate::Extension::init) fails, never once the sources
    /// build. The start runs again on these documents and, if they fail too,
    /// fails with the first failure. They serve until the next change. `None`,
    /// the default, fails the start.
    fn fallback(&self) -> BoxFuture<'_, Option<Vec<Document>>> {
        Box::pin(async { None })
    }
}

/// The documents outside the config files, and the [`Storage`] they come from.
pub(crate) struct Stored {
    storage: Option<Box<dyn Storage>>,
    /// The storage's as last loaded, or those the options gave.
    documents: Vec<Document>,
    /// The revision last seen; `None` until one is read.
    revision: Option<i64>,
    /// When the revision is read next without a wake.
    poll_at: Instant,
    /// Whether to wait for [`Storage::woken`]; cleared by a wake that brought nothing.
    wakes: bool,
    /// The last revision read failed.
    unreadable: bool,
    load: Load,
    /// The last load has not applied yet.
    unsettled: bool,
    /// Why the start took the fallback.
    left: Option<&'static str>,
}

#[derive(PartialEq, Eq)]
enum Load {
    Current,
    Due,
    Failed,
}

impl Stored {
    /// `documents`: the storage's first load, which has yet to apply, or the options'.
    /// `revision`: the storage's, as read before that load.
    pub(crate) fn new(storage: Option<Box<dyn Storage>>, documents: Vec<Document>, revision: Option<i64>) -> Self {
        let exists = storage.is_some();
        Self {
            storage,
            documents,
            revision,
            poll_at: Instant::now() + INTERVAL,
            wakes: true,
            unreadable: false,
            load: Load::Current,
            unsettled: exists,
            left: None,
        }
    }

    /// Marks `documents` as the storage's fallback.
    pub(crate) const fn fell_back(mut self, left: Option<&'static str>) -> Self {
        self.left = left;
        self
    }

    pub(crate) fn exists(&self) -> bool {
        self.storage.is_some()
    }

    pub(crate) fn degraded(&self) -> bool {
        self.load == Load::Failed
    }

    #[cfg(test)]
    pub(crate) const fn revision(&self) -> Option<i64> {
        self.revision
    }

    /// Resolves at a new revision; never without a storage.
    ///
    /// Cancel-safe: the poll time and the revision seen are kept in `self`, so a
    /// drop loses at most one wake or one read.
    pub(crate) async fn changed(&mut self) {
        let Some(storage) = &self.storage else {
            return std::future::pending().await;
        };
        loop {
            let wakes = self.wakes;
            let woken = async {
                if wakes {
                    storage.woken().await;
                } else {
                    std::future::pending::<()>().await;
                }
            };
            let woke = tokio::time::timeout_at(self.poll_at, woken).await.is_ok();
            let read = storage.revision().await;
            self.poll_at = Instant::now() + INTERVAL;
            let changed = match read {
                Ok(revision) => {
                    if std::mem::replace(&mut self.unreadable, false) {
                        info!("the storage revision can be read again");
                    }
                    self.revision.replace(revision) != Some(revision)
                }
                Err(reason) => {
                    if !std::mem::replace(&mut self.unreadable, true) {
                        warn!("the storage revision cannot be read, keeping the running config: {reason}");
                    }
                    false
                }
            };
            self.wakes = !woke || changed;
            if changed {
                break;
            }
        }
        self.unsettled = true;
        // A failed load stays one until the next succeeds.
        if self.load == Load::Current {
            self.load = Load::Due;
        }
    }

    /// Loads again after a change or a failed load.
    pub(crate) async fn documents(&mut self) -> Result<Vec<Document>, String> {
        if self.load != Load::Current
            && let Some(storage) = &self.storage
        {
            let loaded = storage.load().await;
            self.load = if loaded.is_ok() { Load::Current } else { Load::Failed };
            self.documents = loaded?;
        }
        Ok(self.documents.clone())
    }

    /// `broken`: ids of the broken sources. On the fallback, no reload settles until the next change.
    pub(crate) fn started(&mut self, broken: Vec<String>) {
        let pending_restart = Vec::new();
        self.settled(&match self.left {
            Some(kind) => ReloadOutcome::Refused { kind, pending_restart },
            None => ReloadOutcome::Applied {
                pending_restart,
                broken,
            },
        });
        self.unsettled = false;
    }

    /// Tells the storage how its last load ended, until it applies.
    pub(crate) fn settled(&mut self, outcome: &ReloadOutcome) {
        if self.unsettled
            && let Some(storage) = &self.storage
        {
            storage.settled(outcome);
        }
        self.unsettled &= !matches!(outcome, ReloadOutcome::Applied { .. });
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::hash::{DefaultHasher, Hash as _, Hasher as _};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use dbmcp_config::Document;
    use dbmcp_testing::log::Capture;
    use futures_util::FutureExt as _;
    use tokio::sync::Notify;
    use tokio::time::timeout;

    use super::{BoxFuture, Storage, Stored};
    use crate::ReloadOutcome;
    use crate::reload::INTERVAL;
    use crate::reload::tests::APPLIED;

    /// A revision that changes with the name or text of any document.
    pub(crate) fn digest(documents: Option<&[Document]>) -> i64 {
        let mut hasher = DefaultHasher::new();
        for document in documents.into_iter().flatten() {
            (&document.name, &document.text).hash(&mut hasher);
        }
        documents.is_some().hash(&mut hasher);
        i64::from_ne_bytes(hasher.finish().to_ne_bytes())
    }

    /// Each send is a change, seen at the next poll.
    impl Storage for tokio::sync::watch::Receiver<Vec<Document>> {
        fn load(&self) -> BoxFuture<'_, Result<Vec<Document>, String>> {
            let documents = self.borrow().clone();
            Box::pin(async move { Ok(documents) })
        }

        fn revision(&self) -> BoxFuture<'_, Result<i64, String>> {
            let revision = digest(Some(&self.borrow()));
            Box::pin(async move { Ok(revision) })
        }

        fn woken(&self) -> BoxFuture<'_, ()> {
            Box::pin(std::future::pending())
        }
    }

    /// Answers `revision` from `now`, counting its reads; `wake` resolves `woken`.
    #[derive(Debug)]
    pub(crate) struct Polled {
        pub(crate) now: Arc<Mutex<Result<i64, String>>>,
        pub(crate) wake: Arc<Notify>,
        pub(crate) reads: Arc<AtomicUsize>,
    }

    impl Polled {
        pub(crate) fn at(revision: i64) -> Self {
            Self {
                now: Arc::new(Mutex::new(Ok(revision))),
                wake: Arc::default(),
                reads: Arc::default(),
            }
        }

        pub(crate) fn set(&self, revision: Result<i64, String>) {
            *self.now.lock().expect("revision lock") = revision;
        }

        fn reads(&self) -> usize {
            self.reads.load(Ordering::Relaxed)
        }

        fn handle(&self) -> Self {
            Self {
                now: Arc::clone(&self.now),
                wake: Arc::clone(&self.wake),
                reads: Arc::clone(&self.reads),
            }
        }
    }

    impl Storage for Polled {
        fn load(&self) -> BoxFuture<'_, Result<Vec<Document>, String>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn revision(&self) -> BoxFuture<'_, Result<i64, String>> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            let now = self.now.lock().expect("revision lock").clone();
            Box::pin(async move { now })
        }

        fn woken(&self) -> BoxFuture<'_, ()> {
            Box::pin(self.wake.notified())
        }
    }

    /// `storage` at `revision`, as after a start that applied its documents.
    fn stored(storage: &Polled, revision: Option<i64>) -> Stored {
        let mut stored = Stored::new(Some(Box::new(storage.handle())), Vec::new(), revision);
        stored.settled(&APPLIED);
        stored
    }

    #[derive(Debug, Default)]
    pub(crate) struct Recording(pub(crate) Arc<Mutex<Vec<ReloadOutcome>>>);

    impl Storage for Recording {
        fn load(&self) -> BoxFuture<'_, Result<Vec<Document>, String>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn revision(&self) -> BoxFuture<'_, Result<i64, String>> {
            Box::pin(async { Ok(0) })
        }

        fn woken(&self) -> BoxFuture<'_, ()> {
            Box::pin(std::future::pending())
        }

        fn settled(&self, outcome: &ReloadOutcome) {
            self.0.lock().expect("settled lock").push(outcome.clone());
        }
    }

    #[test]
    fn a_start_on_the_fallback_settles_as_refused_until_a_load_applies() {
        let storage = Recording::default();
        let settled = Arc::clone(&storage.0);
        let mut stored = Stored::new(Some(Box::new(storage)), Vec::new(), Some(0)).fell_back(Some("load"));

        stored.started(Vec::new());
        stored.settled(&APPLIED);
        // What `changed` sets.
        stored.unsettled = true;
        stored.load = super::Load::Due;
        stored.documents().now_or_never().expect("ready").expect("loads");
        stored.settled(&APPLIED);
        stored.settled(&APPLIED);

        let refused = ReloadOutcome::Refused {
            kind: "load",
            pending_restart: Vec::new(),
        };
        assert_eq!(*settled.lock().expect("settled lock"), [refused, APPLIED]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_revision_is_seen_at_the_next_poll() {
        let storage = Polled::at(1);
        let mut stored = stored(&storage, Some(1));

        storage.set(Ok(2));

        assert!(
            timeout(INTERVAL / 2, stored.changed()).await.is_err(),
            "not before the poll"
        );
        assert!(timeout(INTERVAL, stored.changed()).await.is_ok(), "at the poll");
        assert!(timeout(INTERVAL * 3, stored.changed()).await.is_err(), "seen once");
    }

    #[tokio::test(start_paused = true)]
    async fn the_same_revision_is_no_change() {
        let storage = Polled::at(1);
        let mut stored = stored(&storage, Some(1));

        assert!(timeout(INTERVAL * 5, stored.changed()).await.is_err());

        assert!(storage.reads() >= 4, "polled each interval: {}", storage.reads());
    }

    #[tokio::test(start_paused = true)]
    async fn a_smaller_revision_is_a_change() {
        let storage = Polled::at(5);
        let mut stored = stored(&storage, Some(5));

        storage.set(Ok(3));

        assert!(timeout(INTERVAL * 2, stored.changed()).await.is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn a_wake_is_read_at_once() {
        let storage = Polled::at(1);
        let mut stored = stored(&storage, Some(1));

        storage.set(Ok(2));
        storage.wake.notify_one();

        assert!(timeout(INTERVAL / 10, stored.changed()).await.is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn a_wake_that_brings_nothing_is_not_trusted_before_the_next_poll() {
        let storage = Polled::at(1);
        let mut stored = stored(&storage, Some(1));

        storage.wake.notify_one();
        assert!(timeout(INTERVAL / 2, stored.changed()).await.is_err());
        assert_eq!(storage.reads(), 1, "the wake is read");
        storage.wake.notify_one();
        assert!(timeout(INTERVAL / 4, stored.changed()).await.is_err());

        assert_eq!(storage.reads(), 1, "the second wake waits for the poll");
    }

    #[tokio::test(start_paused = true)]
    async fn an_unreadable_revision_is_logged_once_and_so_is_its_return() {
        let log = Capture::default();
        let _logging = log.install();
        let storage = Polled::at(1);
        let mut stored = stored(&storage, Some(1));

        storage.set(Err("store unreachable".to_owned()));
        assert!(timeout(INTERVAL * 3, stored.changed()).await.is_err());
        storage.set(Ok(1));
        assert!(
            timeout(INTERVAL * 3, stored.changed()).await.is_err(),
            "the same revision"
        );

        let text = log.text();
        assert_eq!(text.matches("cannot be read").count(), 1, "{text}");
        assert_eq!(text.matches("store unreachable").count(), 1, "{text}");
        assert_eq!(text.matches("can be read again").count(), 1, "{text}");
    }

    #[tokio::test(start_paused = true)]
    async fn the_first_revision_read_is_a_change_when_the_start_read_none() {
        let storage = Polled::at(1);
        let mut stored = stored(&storage, None);

        assert!(timeout(INTERVAL * 2, stored.changed()).await.is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn without_a_storage_nothing_changes() {
        let mut stored = Stored::new(None, Vec::new(), None);

        assert!(timeout(INTERVAL * 5, stored.changed()).await.is_err());
    }
}
