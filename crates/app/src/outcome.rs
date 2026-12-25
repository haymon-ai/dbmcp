//! [`ReloadOutcome`]: how a hot reload attempt ended.

/// How a hot reload attempt ended; value-free.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReloadOutcome {
    /// The reloaded config serves.
    Applied,
    /// The running config keeps serving.
    Refused {
        /// Why, as logged as `kind`.
        kind: &'static str,
        /// The restart-only settings that changed, when they refused it.
        pending_restart: Vec<&'static str>,
    },
}
