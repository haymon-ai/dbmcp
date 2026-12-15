//! The [`Source`] trait.

use crate::Mode;

/// A configured database: its mode, redaction, and lifecycle.
///
/// The operations are inherent methods of each source; its MCP tools and
/// instructions come from `dbmcp-mcp`'s `Features`.
pub trait Source: Send + Sync + 'static {
    /// What this source offers; fixed for the life of the process.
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
