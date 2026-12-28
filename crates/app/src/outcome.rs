//! [`ReloadOutcome`]: how a hot reload attempt ended.

/// How a hot reload attempt ended; value-free.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReloadOutcome {
    /// The reloaded config serves.
    Applied {
        /// Changed extension sections not taken live, sorted; only a restart applies them.
        pending_restart: Vec<String>,
        /// Ids of the [`Catalog`](crate::Catalog)'s broken sources, sorted.
        broken: Vec<String>,
    },
    /// The running config keeps serving.
    Refused {
        /// Why, as logged as `kind`.
        kind: &'static str,
        /// The restart-only settings and extension sections that changed, when a setting refused it.
        pending_restart: Vec<String>,
    },
}
