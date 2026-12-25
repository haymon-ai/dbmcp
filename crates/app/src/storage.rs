//! [`Storage`]: config a build keeps outside the config files, and the signal that it changed.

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

    /// Resolves when the stored YAML may have changed; `false` once it never will again.
    ///
    /// Must be cancel-safe, as [`watch::Receiver::changed`] is: the app drops the
    /// future at every file check, so keep what was seen in `self`.
    fn changed(&mut self) -> BoxFuture<'_, bool>;

    /// How the config read from the last [`Storage::load`] ended: after the
    /// start built its sources, and after each reload that loaded the storage
    /// and each later one until a reload applies.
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
