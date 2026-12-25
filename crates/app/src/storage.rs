//! [`Storage`]: config a build keeps outside the config files, and the signal that it changed.

use std::fmt::Debug;
use std::pin::Pin;

use dbmcp_config::Document;
use tokio::sync::watch;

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

    /// Resolves when the stored YAML may have changed; `false` once it never will again.
    ///
    /// # Cancel safety
    ///
    /// Must be cancel-safe, as [`watch::Receiver::changed`] is: the app drops
    /// the future whenever another event wins. After a periodic config file
    /// check it calls `changed` again; after a stop it never does. No future
    /// is polled while a reload runs either, which can outlast a check
    /// interval. Keep what has been seen in `self`, not in the future, so a
    /// change that happened while no future was polled still resolves the
    /// next one; a future that only resolves after sleeping or long-polling
    /// longer than the check interval never resolves at all.
    fn changed(&mut self) -> BoxFuture<'_, bool>;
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
