//! [`ReloadOutcome`]: how a hot reload attempt ended.

/// How a hot reload attempt ended; value-free.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReloadOutcome {
    /// The reloaded config serves.
    Applied {
        /// The extension sections that differ from the start's, sorted; only a restart applies them.
        pending_restart: Vec<String>,
    },
    /// The running config keeps serving, and what the last `Applied` left pending still is.
    Refused {
        /// Why, as logged as `kind`.
        kind: &'static str,
        /// The restart-only settings and extension sections that changed, when a setting among them refused it.
        pending_restart: Vec<String>,
    },
}
