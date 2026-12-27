//! [`Storage`]: config a build keeps outside the config files; [`Stored`]: what the app last read of it.

use std::fmt::Debug;
use std::pin::Pin;

use dbmcp_config::Document;
use tokio::sync::watch;

use crate::outcome::ReloadOutcome;

/// A boxed `Send` future, so [`Storage`] stays object safe.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Where a build keeps YAML that is not in the config files.
///
/// The app loads it once before the first config load and again after each
/// [`Storage::changed`]; its documents are read after the config files, as
/// `working_dir/<name>`.
pub trait Storage: Debug + Send + Sync + 'static {
    /// Reads the stored YAML.
    ///
    /// # Errors
    ///
    /// A value-free reason: the start fails with it, a reload is refused.
    fn load(&self) -> BoxFuture<'_, Result<Vec<Document>, String>>;

    /// Resolves when the stored YAML may have changed; `false` once it never
    /// will again: the app stops waiting, but may still call [`load`](Self::load) and
    /// [`settled`](Self::settled). If only the watch broke, reconnect or return `true` instead.
    ///
    /// Must be cancel-safe, as [`watch::Receiver::changed`] is: the app drops the
    /// future at every file check, so keep what was seen in `self`.
    fn changed(&mut self) -> BoxFuture<'_, bool>;

    /// How the config from the last [`Storage::load`] ended: at the start once
    /// its sources built, then after each reload from a new load until one applies.
    fn settled(&self, outcome: &ReloadOutcome) {
        let _ = outcome;
    }
}

/// Each send is a change; dropping the sender ends the changes.
impl Storage for watch::Receiver<Vec<Document>> {
    fn load(&self) -> BoxFuture<'_, Result<Vec<Document>, String>> {
        let documents = self.borrow().clone();
        Box::pin(async move { Ok(documents) })
    }

    fn changed(&mut self) -> BoxFuture<'_, bool> {
        Box::pin(async move { watch::Receiver::changed(self).await.is_ok() })
    }
}

/// The documents outside the config files, and the [`Storage`] they come from.
pub(crate) struct Stored {
    /// `None` when the build has none.
    storage: Option<Box<dyn Storage>>,
    /// The storage's as last loaded, or those the options gave.
    documents: Vec<Document>,
    /// Whether the storage may still change.
    changes: bool,
    load: Load,
    /// The last load has not applied yet.
    unsettled: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Load {
    Current,
    /// The storage changed since the last load.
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
        }
    }

    pub(crate) fn exists(&self) -> bool {
        self.storage.is_some()
    }

    /// Whether the last load failed.
    pub(crate) fn degraded(&self) -> bool {
        self.load == Load::Failed
    }

    /// Resolves when the storage may have changed, never once it cannot; cancel-safe.
    pub(crate) async fn changed(&mut self) {
        if self.changes
            && let Some(storage) = &mut self.storage
        {
            self.changes = storage.changed().await;
            if self.changes {
                self.unsettled = true;
                // A failed load stays one until the next succeeds.
                if self.load == Load::Current {
                    self.load = Load::Due;
                }
                return;
            }
        }
        std::future::pending::<()>().await;
    }

    /// The documents, loaded again after a change or a failed load.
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
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use dbmcp_config::Document;
    use futures_util::FutureExt as _;
    use tokio::sync::watch;

    use super::{BoxFuture, Storage, Stored};

    /// Never changes again; counts its `changed` calls.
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

    /// Fails to load while `None` is stored.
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
}
