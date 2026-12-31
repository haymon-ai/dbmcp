//! [`Contributions`]: what the extensions give, read once after every `init`.
//!
//! A hotreload never gets it, and must not call `guard`, `observer`, `route`, `routes` or `close` on its plugs.

use std::sync::Arc;

use dbmcp_mcp::{Call, CallGuard, CallObserver, Check, Scope, Scoped, Server};
use futures_util::future::join_all;
use tokio::time::{Instant, timeout_at};
use tracing::warn;

use crate::extension::{self, Extension, Plugged};

/// An initialised extension whose contribution is still to be read.
pub(crate) struct Contributor {
    hooks: Arc<dyn Plugged>,
    /// [`Extension::authenticates`] for its start sections.
    authenticates: bool,
}

impl Contributor {
    pub(crate) fn new<T: Extension>(extension: Arc<T>, authenticates: bool) -> Self {
        Self {
            hooks: extension::initialised(extension),
            authenticates,
        }
    }

    pub(crate) fn read(self) -> Contribution {
        Contribution {
            name: self.hooks.name(),
            authenticates: self.authenticates,
            guard: self.hooks.guard(),
            observer: self.hooks.observer(),
            hooks: self.hooks,
        }
    }
}

pub(crate) struct Contribution {
    name: &'static str,
    authenticates: bool,
    guard: Option<Arc<dyn CallGuard>>,
    observer: Option<Arc<dyn CallObserver>>,
    hooks: Arc<dyn Plugged>,
}

/// Every extension's [`Contribution`], in plug-in order.
#[derive(Default)]
pub(crate) struct Contributions(Box<[Contribution]>);

impl FromIterator<Contribution> for Contributions {
    fn from_iter<I: IntoIterator<Item = Contribution>>(contributions: I) -> Self {
        Self(contributions.into_iter().collect())
    }
}

impl Contributions {
    pub(crate) fn authenticators(&self) -> Vec<&'static str> {
        self.0
            .iter()
            .filter(|contribution| contribution.authenticates)
            .map(|contribution| contribution.name)
            .collect()
    }

    /// Whether an extension replaces `http.auth_token`.
    pub(crate) fn authenticated(&self) -> bool {
        self.0.iter().any(|contribution| contribution.authenticates)
    }

    pub(crate) fn guarded(&self) -> bool {
        self.0.iter().any(|contribution| contribution.guard.is_some())
    }

    pub(crate) fn guards(&self, mut server: Server) -> Server {
        for contribution in &self.0 {
            if let Some(guard) = &contribution.guard {
                server = server.guard(contribution.name, Shared(Arc::clone(guard)));
            }
        }
        server
    }

    pub(crate) fn observers(&self) -> impl Iterator<Item = (&'static str, Arc<dyn CallObserver>)> + '_ {
        self.0.iter().filter_map(|contribution| {
            let observer = contribution.observer.as_ref()?;
            Some((contribution.name, Arc::clone(observer)))
        })
    }

    /// Whether any extension is plugged in.
    pub(crate) fn any(&self) -> bool {
        !self.0.is_empty()
    }

    /// Wraps `mcp`, the last extension outermost, then adds every page outside those layers.
    pub(crate) fn mount(&self, mut mcp: axum::Router) -> axum::Router {
        for contribution in &self.0 {
            mcp = contribution.hooks.route(mcp);
        }
        let pages = self
            .0
            .iter()
            .filter_map(|contribution| contribution.hooks.routes())
            .fold(axum::Router::new(), axum::Router::merge);
        // `mcp` last: of two default fallbacks `merge` keeps the second, and only `mcp`'s has the layers.
        pages.merge(mcp)
    }

    /// Closes every extension at once, each in its own task, until `deadline`.
    pub(crate) async fn close(&self, deadline: Instant) {
        let closing = self.0.iter().map(|contribution| {
            let name = contribution.name;
            let hooks = Arc::clone(&contribution.hooks);
            let closed = tokio::spawn(async move { hooks.close(deadline).await });
            async move {
                match timeout_at(deadline, closed).await {
                    Ok(Ok(())) => {}
                    // The payload may quote values, so it is dropped unread.
                    Ok(Err(_)) => warn!("`{name}` panicked in close"),
                    Err(_) => warn!("`{name}` did not close in time; leaving it"),
                }
            }
        });
        join_all(closing).await;
    }
}

/// An extension's guard as [`Server::guard`] takes it.
struct Shared(Arc<dyn CallGuard>);

impl CallGuard for Shared {
    fn check<'a>(&'a self, call: &'a Call<'a>) -> Check<'a> {
        self.0.check(call)
    }

    fn scope<'a>(&'a self, scope: &'a Scope<'a>) -> Option<Scoped<'a>> {
        self.0.scope(scope)
    }
}

/// Skips `check` and `init`; authenticates nothing.
#[cfg(test)]
pub(crate) fn contribution(extension: impl Extension) -> Contribution {
    Contributor::new(Arc::new(extension), false).read()
}

#[cfg(test)]
mod tests {
    use dbmcp_mcp::{Decide, Verdict};

    use super::*;

    struct Allow;

    impl Decide for Allow {
        fn check(&self, _: &Call<'_>) -> Verdict {
            Verdict::allow()
        }
    }

    struct PerCaller;

    impl CallGuard for PerCaller {
        fn check<'a>(&'a self, _: &'a Call<'a>) -> Check<'a> {
            Box::pin(std::future::ready(Verdict::allow()))
        }

        fn scope<'a>(&'a self, _: &'a Scope<'a>) -> Option<Scoped<'a>> {
            Some(Box::pin(std::future::ready(Box::new(Allow) as Box<dyn Decide>)))
        }
    }

    #[test]
    fn an_extensions_guard_keeps_its_scope() {
        let caller = axum::http::Extensions::new();
        let shared = Shared(Arc::new(PerCaller));

        assert!(shared.scope(&Scope::new(&caller)).is_some());
    }
}
