//! The [`Source`] trait.

use crate::Mode;

/// A configured database: its mode, redaction, and lifecycle.
pub trait Source: Send + Sync + 'static {
    /// This source's [`Mode`].
    fn mode(&self) -> Mode;

    /// Rewrites an error message before it is returned to the client.
    ///
    /// Sources use this to apply PII redaction to error text. The returned
    /// string is sent verbatim, so implementations must fail closed.
    fn redact(&self, message: &str) -> impl Future<Output = String> + Send;

    /// Resolves to `true` when the default database answers a trivial query.
    fn ping(&self) -> impl Future<Output = bool> + Send;

    /// Awaits a clean close of all connection pools. Idempotent.
    fn shutdown(&self) -> impl Future<Output = ()> + Send;
}
