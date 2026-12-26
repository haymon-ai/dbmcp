//! The [`Source`] trait.

/// A configured database: its redaction and lifecycle.
pub trait Source: Send + Sync + 'static {
    /// Applies PII redaction to an error message before the client gets it.
    ///
    /// The returned string is sent verbatim, so implementations must fail closed.
    /// Tool routing skips it for refusals, which hold no database text.
    fn redact(&self, message: &str) -> impl Future<Output = String> + Send;

    /// Resolves to `true` when the default database answers a trivial query.
    fn ping(&self) -> impl Future<Output = bool> + Send;

    /// Awaits a clean close of all connection pools. Idempotent.
    fn shutdown(&self) -> impl Future<Output = ()> + Send;
}
