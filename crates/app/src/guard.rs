//! [`Guard`]: an extension's call guard as the app serves it.

use std::fmt;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use dbmcp_mcp::{Call, CallGuard, Check, Verdict};
use futures_util::FutureExt as _;
use tracing::warn;

use crate::observers::PANICKED;

/// An extension's [`CallGuard`] with the extension's type name, so a panic can name it.
#[derive(Clone)]
pub(crate) struct Guard {
    extension: &'static str,
    guard: Arc<dyn CallGuard>,
}

impl Guard {
    pub(crate) fn new(extension: &'static str, guard: Arc<dyn CallGuard>) -> Self {
        Self { extension, guard }
    }
}

impl fmt::Debug for Guard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Guard")
            .field("extension", &self.extension)
            .finish_non_exhaustive()
    }
}

/// Denies the call when the extension's guard panics, its payload dropped unread.
impl CallGuard for Guard {
    fn check<'a>(&'a self, call: &'a Call<'a>) -> Check<'a> {
        Box::pin(async move {
            AssertUnwindSafe(async { self.guard.check(call).await })
                .catch_unwind()
                .await
                .unwrap_or_else(|_| {
                    warn!("the call guard of {} panicked", self.extension);
                    Verdict::Deny(PANICKED)
                })
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use dbmcp_mcp::{Call, CallGuard, Check, Refusal, Verdict};

    use super::Guard;

    struct Fixed(Verdict);

    impl CallGuard for Fixed {
        fn check<'a>(&'a self, _: &'a Call<'a>) -> Check<'a> {
            Box::pin(std::future::ready(self.0))
        }
    }

    /// Panics before it returns its future, or inside it.
    struct Panicking {
        early: bool,
    }

    impl CallGuard for Panicking {
        fn check<'a>(&'a self, _: &'a Call<'a>) -> Check<'a> {
            assert!(!self.early, "the guard broke");
            Box::pin(async { panic!("the guard broke") })
        }
    }

    async fn verdict(guard: impl CallGuard) -> Verdict {
        let caller = axum::http::Extensions::new();
        Guard::new("test", Arc::new(guard))
            .check(&Call::new("default", "read", &caller))
            .await
    }

    #[tokio::test]
    async fn an_extensions_verdict_passes_unchanged() {
        for given in [
            Verdict::Allow,
            Verdict::NoOpinion,
            Verdict::Deny(Refusal::new("no grant")),
        ] {
            assert_eq!(verdict(Fixed(given)).await, given);
        }
    }

    #[tokio::test]
    async fn a_panicking_guard_denies_the_call() {
        for early in [true, false] {
            assert_eq!(
                verdict(Panicking { early }).await,
                Verdict::Deny(Refusal::new("internal error"))
            );
        }
    }
}
