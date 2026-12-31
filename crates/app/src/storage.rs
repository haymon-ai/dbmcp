//! [`Storage`]: config a build keeps outside the config files; [`Stored`]: what the app last read of it.

use std::fmt::Debug;
use std::pin::Pin;

use dbmcp_config::Document;

use crate::outcome::ReloadOutcome;

/// A boxed `Send` future, so [`Storage`] stays object safe.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Where a build keeps YAML that is not in the config files.
///
/// The app loads it once before the first config load and again after each
/// [`Storage::changed`]; its documents are read after the config files, as
/// `stored_dir/<name>`.
pub trait Storage: Debug + Send + Sync + 'static {
    /// Reads the stored YAML.
    ///
    /// # Errors
    ///
    /// A value-free reason: the start fails with it, a reload is refused.
    fn load(&self) -> BoxFuture<'_, Result<Vec<Document>, String>>;

    /// Resolves when the stored YAML may have changed; `false` once it never will again.
    ///
    /// After `false` the app stops waiting, but may still call [`load`](Self::load) and
    /// [`settled`](Self::settled). If only the watch broke, reconnect, then return `true`.
    ///
    /// Must be cancel-safe, as [`tokio::sync::watch::Receiver::changed`] is: the app drops the
    /// future at every file check, so keep what was seen in `self`.
    fn changed(&mut self) -> BoxFuture<'_, bool>;

    /// How the config from the last [`Storage::load`] ended: at the start once
    /// the transport listens, then after each reload from a new load until one applies.
    ///
    /// Stdio listens at once, so a failed handshake comes after it. A start that
    /// serves the [`fallback`](Self::fallback) settles as
    /// [`Refused`](ReloadOutcome::Refused), with why the newest documents were left.
    fn settled(&self, outcome: &ReloadOutcome) {
        let _ = outcome;
    }

    /// Older YAML that served before, for a start the newest documents fail.
    ///
    /// Asked at most once, when the start's storage load, config check or an
    /// [`Extension::init`](crate::Extension::init) fails; a failure once the
    /// sources build, a failed bind included, does not ask. The start then runs
    /// again on these documents, and fails with the first failure if they fail
    /// too before the sources build; a later failure is answered as its own.
    /// They serve until the next change. `None`, the default, fails the start.
    fn fallback(&self) -> BoxFuture<'_, Option<Vec<Document>>> {
        Box::pin(async { None })
    }
}

/// Each send is a change; dropping the sender ends the changes.
#[cfg(test)]
impl Storage for tokio::sync::watch::Receiver<Vec<Document>> {
    fn load(&self) -> BoxFuture<'_, Result<Vec<Document>, String>> {
        let documents = self.borrow().clone();
        Box::pin(async move { Ok(documents) })
    }

    fn changed(&mut self) -> BoxFuture<'_, bool> {
        Box::pin(async move { tokio::sync::watch::Receiver::changed(self).await.is_ok() })
    }
}

/// The documents outside the config files, and the [`Storage`] they come from.
pub(crate) struct Stored {
    storage: Option<Box<dyn Storage>>,
    /// The storage's as last loaded, or those the options gave.
    documents: Vec<Document>,
    /// Whether the storage may still change.
    changes: bool,
    load: Load,
    /// The last load has not applied yet.
    unsettled: bool,
    /// Why the start left the newest documents for the fallback's; cleared once the storage loads again.
    /// Until then no reload settles: it applied the fallback, not the last load.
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
    pub(crate) fn new(storage: Option<Box<dyn Storage>>, documents: Vec<Document>) -> Self {
        let exists = storage.is_some();
        Self {
            storage,
            documents,
            changes: exists,
            load: Load::Current,
            unsettled: exists,
            left: None,
        }
    }

    /// Marks `documents` as the storage's fallback, taken because the newest failed as `left`.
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

    /// Never resolves once the storage cannot change; cancel-safe.
    pub(crate) async fn changed(&mut self) {
        if self.changes
            && let Some(storage) = &mut self.storage
        {
            self.changes = storage.changed().await;
        }
        if !self.changes {
            std::future::pending::<()>().await;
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
            self.left = None;
            let loaded = storage.load().await;
            self.load = if loaded.is_ok() { Load::Current } else { Load::Failed };
            self.documents = loaded?;
        }
        Ok(self.documents.clone())
    }

    /// Tells the storage how the start ended once the transport listens; `broken`: ids of the broken sources.
    pub(crate) fn started(&mut self, broken: Vec<String>) {
        let Some(kind) = self.left else {
            self.settled(&ReloadOutcome::Applied {
                pending_restart: Vec::new(),
                broken,
            });
            return;
        };
        if self.unsettled
            && let Some(storage) = &self.storage
        {
            storage.settled(&ReloadOutcome::Refused {
                kind,
                pending_restart: Vec::new(),
            });
        }
    }

    /// Tells the storage how its last load ended, until it applies.
    pub(crate) fn settled(&mut self, outcome: &ReloadOutcome) {
        if self.left.is_some() {
            return;
        }
        if self.unsettled
            && let Some(storage) = &self.storage
        {
            storage.settled(outcome);
        }
        self.unsettled &= !matches!(outcome, ReloadOutcome::Applied { .. });
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use dbmcp_config::Document;
    use futures_util::FutureExt as _;

    use super::{BoxFuture, Storage, Stored};
    use crate::ReloadOutcome;

    /// Counts its `changed` calls.
    #[derive(Debug, Default)]
    struct Ended(Arc<AtomicUsize>);

    impl Storage for Ended {
        fn load(&self) -> BoxFuture<'_, Result<Vec<Document>, String>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn changed(&mut self) -> BoxFuture<'_, bool> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Box::pin(async { false })
        }
    }

    /// Records each settle.
    #[derive(Debug, Default)]
    struct Settles(Arc<std::sync::Mutex<Vec<ReloadOutcome>>>);

    impl Storage for Settles {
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

    #[test]
    fn a_start_on_the_fallback_settles_as_refused_until_a_load_applies() {
        let storage = Settles::default();
        let settled = Arc::clone(&storage.0);
        let mut stored = Stored::new(Some(Box::new(storage)), Vec::new()).fell_back(Some("load"));
        let applied = ReloadOutcome::Applied {
            pending_restart: Vec::new(),
            broken: Vec::new(),
        };

        stored.started(Vec::new());
        // A reload of the config files applies the fallback, not the newest documents.
        stored.settled(&applied);
        stored.load = super::Load::Due;
        stored.documents().now_or_never().expect("ready").expect("loads");
        stored.settled(&applied);
        stored.settled(&applied);

        let refused = ReloadOutcome::Refused {
            kind: "load",
            pending_restart: Vec::new(),
        };
        assert_eq!(*settled.lock().expect("settled lock"), [refused, applied]);
    }

    #[test]
    fn a_storage_that_never_changes_again_is_no_longer_awaited() {
        let storage = Ended::default();
        let calls = Arc::clone(&storage.0);
        let mut stored = Stored::new(Some(Box::new(storage)), Vec::new());

        for _ in 0..2 {
            assert!(stored.changed().now_or_never().is_none());
        }

        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }
}
