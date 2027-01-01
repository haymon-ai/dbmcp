//! [`Storage`]: config a build keeps outside the config files; [`Stored`]: what the app last read of it.

use std::fmt::Debug;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;

use dbmcp_config::Document;
use futures_util::FutureExt as _;
use tokio::time::Instant;
use tracing::{info, warn};

use crate::error::ErrorKind;
use crate::outcome::ReloadOutcome;
use crate::reload::INTERVAL;

/// A boxed `Send` future, so [`Storage`] stays object safe.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Where a build keeps YAML that is not in the config files.
///
/// The app loads it once before the first config load and again after each new
/// [`Storage::revision`]; its documents are read after the config files, as
/// `stored_dir/<name>`. The revision is read before each load, so a change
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
    /// YAML again. The app drops the future at each file check, so a read of two
    /// seconds or more never finishes.
    ///
    /// # Errors
    ///
    /// A value-free reason, logged once; the running config keeps serving. A
    /// failure at the start makes the first read a change.
    fn revision(&self) -> BoxFuture<'_, Result<i64, String>>;

    /// Resolves when a new revision can be read, so it applies at once. Cancel-safe.
    ///
    /// A wake that brings no new revision is not trusted again before the next
    /// poll. The default never resolves.
    fn woken(&self) -> BoxFuture<'_, ()> {
        Box::pin(std::future::pending())
    }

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
///
/// Held from [`App::storage`](crate::App::storage) on: the start reads its
/// documents here, falls back here at most once, and the reloads poll it.
#[derive(Debug)]
pub(crate) struct Stored {
    storage: Option<Box<dyn Storage>>,
    /// The storage's as last loaded, its fallback, or those the options gave.
    documents: Vec<Document>,
    /// The revision last seen; `None` until one is read.
    revision: Option<i64>,
    poll_at: Instant,
    /// Cleared by a wake that brought nothing, until the next poll.
    wakes: bool,
    unreadable: bool,
    load: Load,
    /// The last load has not applied yet.
    unsettled: bool,
    /// Why the start took the fallback.
    left: Option<&'static str>,
    /// The fallback was asked for.
    asked: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Load {
    Current,
    Due,
    Failed,
}

impl Stored {
    /// Nothing read yet: no documents and no revision, so a first read is a change.
    pub(crate) fn new(storage: Option<Box<dyn Storage>>) -> Self {
        let exists = storage.is_some();
        Self {
            storage,
            documents: Vec::new(),
            revision: None,
            poll_at: Instant::now() + INTERVAL,
            wakes: true,
            unreadable: false,
            load: Load::Current,
            unsettled: exists,
            left: None,
            asked: false,
        }
    }

    /// The documents a start reads: the storage's newest, its fallback once
    /// [`fall_back`](Self::fall_back) took it, or `given` without a storage.
    ///
    /// # Errors
    ///
    /// The storage's value-free reason.
    pub(crate) async fn start_documents(&mut self, given: Vec<Document>) -> Result<Vec<Document>, String> {
        match &self.storage {
            None => self.documents = given,
            Some(_) if self.left.is_some() => {}
            Some(storage) => {
                // Before the load, so a change during it is seen at the next poll.
                self.revision = storage.revision().await.ok();
                self.poll_at = Instant::now() + INTERVAL;
                self.documents = storage.load().await?;
            }
        }
        Ok(self.documents.clone())
    }

    /// Asks the storage once for its fallback, after a start on the newest documents failed with `error`.
    ///
    /// `true` when the next [`start_documents`](Self::start_documents) returns it.
    /// A panic in [`Storage::fallback`] counts as no fallback; its payload may quote
    /// values, so it is dropped unread.
    pub(crate) async fn fall_back(&mut self, error: &ErrorKind) -> bool {
        if std::mem::replace(&mut self.asked, true) {
            return false;
        }
        let Some(storage) = &self.storage else {
            return false;
        };
        // Called inside the future, so a panic before it returns its future is caught too.
        let fallback = AssertUnwindSafe(async { storage.fallback().await })
            .catch_unwind()
            .await
            .ok()
            .flatten();
        let Some(documents) = fallback else {
            return false;
        };
        self.documents = documents;
        self.left = Some(left(error));
        true
    }

    /// Why the start took the fallback; `None` on the newest documents.
    pub(crate) const fn fell_back(&self) -> Option<&'static str> {
        self.left
    }

    /// The storage's documents, loaded once more without changing what was last read;
    /// `None` without a storage.
    pub(crate) async fn read(&self) -> Option<Result<Vec<Document>, String>> {
        Some(self.storage.as_ref()?.load().await)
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
    /// Cancel-safe: a drop loses at most one wake or one read.
    pub(crate) async fn changed(&mut self) {
        let Some(storage) = &self.storage else {
            return std::future::pending().await;
        };
        loop {
            let woken = if self.wakes {
                storage.woken()
            } else {
                Box::pin(std::future::pending())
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

    /// Settles the start once the transport listens. `broken`: ids of the broken sources.
    /// On the fallback, no reload settles until the next change.
    pub(crate) fn listened(&mut self, broken: Vec<String>) {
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

/// Why a start left the stored documents, as logged and settled: value-free.
pub(crate) fn left(error: &ErrorKind) -> &'static str {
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

#[cfg(test)]
pub(crate) mod tests {
    use std::hash::{DefaultHasher, Hash as _, Hasher as _};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use dbmcp_config::Document;
    use dbmcp_testing::log::Capture;
    use tokio::sync::Notify;
    use tokio::time::timeout;

    use super::{BoxFuture, Storage, Stored};
    use crate::ReloadOutcome;
    use crate::error::ErrorKind;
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
    }

    /// Answers `revision` from `now`, counting its reads; `wake` resolves `woken`.
    #[derive(Clone, Debug)]
    pub(crate) struct Polled {
        now: Arc<Mutex<Result<i64, String>>>,
        pub(crate) wake: Arc<Notify>,
        reads: Arc<AtomicUsize>,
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

        pub(crate) fn reads(&self) -> usize {
            self.reads.load(Ordering::Relaxed)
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
    pub(crate) fn stored(storage: impl Storage, revision: Option<i64>) -> Stored {
        let mut stored = Stored::new(Some(Box::new(storage)));
        stored.revision = revision;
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

        fn settled(&self, outcome: &ReloadOutcome) {
            self.0.lock().expect("settled lock").push(outcome.clone());
        }
    }

    /// Loads `newest` at revision 7, then `older` as its fallback; counts the calls
    /// and records how each load settled.
    #[derive(Debug)]
    struct Fallback {
        newest: Result<&'static str, &'static str>,
        older: Option<&'static str>,
        panics: bool,
        revisions: Arc<AtomicUsize>,
        calls: Arc<AtomicUsize>,
        settled: Arc<Mutex<Vec<ReloadOutcome>>>,
    }

    impl Fallback {
        fn new(newest: Result<&'static str, &'static str>, older: Option<&'static str>) -> Self {
            Self {
                newest,
                older,
                panics: false,
                revisions: Arc::default(),
                calls: Arc::default(),
                settled: Arc::default(),
            }
        }
    }

    impl Storage for Fallback {
        fn load(&self) -> BoxFuture<'_, Result<Vec<Document>, String>> {
            let newest = self.newest.map(documents).map_err(str::to_owned);
            Box::pin(async move { newest })
        }

        fn revision(&self) -> BoxFuture<'_, Result<i64, String>> {
            self.revisions.fetch_add(1, Ordering::Relaxed);
            Box::pin(async { Ok(7) })
        }

        fn settled(&self, outcome: &ReloadOutcome) {
            self.settled.lock().expect("settled lock").push(outcome.clone());
        }

        fn fallback(&self) -> BoxFuture<'_, Option<Vec<Document>>> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            assert!(!self.panics, "fallback panicked");
            let older = self.older.map(documents);
            Box::pin(async move { older })
        }
    }

    fn documents(text: &str) -> Vec<Document> {
        vec![Document::new("stored.yaml", text)]
    }

    fn refused(kind: &'static str) -> ReloadOutcome {
        ReloadOutcome::Refused {
            kind,
            pending_restart: Vec::new(),
        }
    }

    fn load_failed() -> ErrorKind {
        ErrorKind::Refused {
            class: "invalid settings",
            problems: Vec::new(),
            warnings: Vec::new(),
        }
    }

    #[tokio::test]
    async fn a_start_reads_the_revision_then_the_newest_documents_and_settles_them_once_listened() {
        let storage = Fallback::new(Ok("newest"), Some("older"));
        let (calls, settled) = (Arc::clone(&storage.calls), Arc::clone(&storage.settled));
        let mut stored = Stored::new(Some(Box::new(storage)));

        let read = stored.start_documents(documents("given")).await;

        assert_eq!(read, Ok(documents("newest")));
        assert_eq!(stored.revision(), Some(7));
        assert!(settled.lock().expect("settled lock").is_empty(), "not before listening");
        stored.listened(vec!["crm".to_owned()]);
        let applied = ReloadOutcome::Applied {
            pending_restart: Vec::new(),
            broken: vec!["crm".to_owned()],
        };
        assert_eq!(*settled.lock().expect("settled lock"), [applied]);
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn a_start_on_the_fallback_reads_it_keeps_the_revision_and_settles_as_refused() {
        let storage = Fallback::new(Err("store unreachable"), Some("older"));
        let (revisions, settled) = (Arc::clone(&storage.revisions), Arc::clone(&storage.settled));
        let mut stored = Stored::new(Some(Box::new(storage)));

        let failed = stored.start_documents(Vec::new()).await.expect_err("the load fails");
        assert!(stored.fall_back(&ErrorKind::Storage(failed)).await);
        let read = stored.start_documents(Vec::new()).await;
        stored.listened(Vec::new());

        assert_eq!(read, Ok(documents("older")));
        assert_eq!(stored.fell_back(), Some("storage"));
        assert_eq!(stored.revision(), Some(7));
        assert_eq!(
            revisions.load(Ordering::Relaxed),
            1,
            "read before the newest documents only"
        );
        assert_eq!(*settled.lock().expect("settled lock"), [refused("storage")]);
    }

    #[tokio::test]
    async fn the_fallback_is_asked_at_most_once() {
        let storage = Fallback::new(Ok("newest"), Some("older"));
        let calls = Arc::clone(&storage.calls);
        let mut stored = Stored::new(Some(Box::new(storage)));

        assert!(stored.fall_back(&load_failed()).await);
        assert!(!stored.fall_back(&load_failed()).await);

        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(stored.fell_back(), Some("load"));
    }

    #[tokio::test]
    async fn no_fallback_or_a_panicking_one_keeps_the_newest_documents() {
        for panics in [false, true] {
            let mut storage = Fallback::new(Ok("newest"), None);
            storage.panics = panics;
            let mut stored = Stored::new(Some(Box::new(storage)));
            stored.start_documents(Vec::new()).await.expect("loads");

            assert!(!stored.fall_back(&load_failed()).await, "panics: {panics}");

            assert_eq!(stored.fell_back(), None);
            assert_eq!(stored.start_documents(Vec::new()).await, Ok(documents("newest")));
        }
    }

    #[tokio::test]
    async fn without_a_storage_a_start_reads_the_given_documents_and_never_falls_back() {
        let mut stored = Stored::new(None);

        assert_eq!(stored.start_documents(documents("given")).await, Ok(documents("given")));
        assert!(!stored.fall_back(&load_failed()).await);
        assert_eq!(stored.read().await, None);
        assert_eq!(stored.documents().await, Ok(documents("given")));
    }

    #[tokio::test]
    async fn a_start_on_the_fallback_settles_as_refused_until_a_load_applies() {
        let storage = Fallback::new(Ok("newest"), Some("older"));
        let settled = Arc::clone(&storage.settled);
        let mut stored = Stored::new(Some(Box::new(storage)));
        assert!(stored.fall_back(&load_failed()).await);

        stored.listened(Vec::new());
        stored.settled(&APPLIED);
        // What `changed` sets.
        stored.unsettled = true;
        stored.load = super::Load::Due;
        stored.documents().await.expect("loads");
        stored.settled(&APPLIED);
        stored.settled(&APPLIED);

        assert_eq!(*settled.lock().expect("settled lock"), [refused("load"), APPLIED]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_revision_is_seen_at_the_next_poll() {
        let storage = Polled::at(1);
        let mut stored = stored(storage.clone(), Some(1));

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
        let mut stored = stored(storage.clone(), Some(1));

        assert!(timeout(INTERVAL * 5, stored.changed()).await.is_err());

        assert!(storage.reads() >= 4, "polled each interval: {}", storage.reads());
    }

    #[tokio::test(start_paused = true)]
    async fn a_smaller_revision_is_a_change() {
        let storage = Polled::at(5);
        let mut stored = stored(storage.clone(), Some(5));

        storage.set(Ok(3));

        assert!(timeout(INTERVAL * 2, stored.changed()).await.is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn a_wake_is_read_at_once() {
        let storage = Polled::at(1);
        let mut stored = stored(storage.clone(), Some(1));

        storage.set(Ok(2));
        storage.wake.notify_one();

        assert!(timeout(INTERVAL / 10, stored.changed()).await.is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn a_wake_that_brings_nothing_is_not_trusted_before_the_next_poll() {
        let storage = Polled::at(1);
        let mut stored = stored(storage.clone(), Some(1));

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
        let mut stored = stored(storage.clone(), Some(1));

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
        let mut stored = stored(storage.clone(), None);

        assert!(timeout(INTERVAL * 2, stored.changed()).await.is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn without_a_storage_nothing_changes() {
        let mut stored = Stored::new(None);

        assert!(timeout(INTERVAL * 5, stored.changed()).await.is_err());
    }
}
