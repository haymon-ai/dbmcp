//! [`Contributions`]: what the extensions give, read once after every `init`.
//!
//! A hotreload never gets it, so it cannot read the hooks again.

use std::sync::Arc;

use dbmcp_mcp::{Call, CallGuard, CallObserver, Check, Server};
use futures_util::future::join_all;
use tokio::time::{Instant, timeout_at};
use tracing::warn;

use crate::extension::Extension;
use crate::storage::BoxFuture;

/// An initialised extension whose contribution is still to be read.
pub(crate) struct Contributor {
    hooks: Arc<dyn Hooks>,
    /// What [`Extension::authenticates`] answered for the sections it started with.
    authenticates: bool,
}

impl Contributor {
    pub(crate) fn new<T: Extension>(extension: Arc<T>, authenticates: bool) -> Self {
        Self {
            hooks: extension,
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
    hooks: Arc<dyn Hooks>,
}

trait Hooks: Send + Sync {
    fn name(&self) -> &'static str;

    fn guard(&self) -> Option<Arc<dyn CallGuard>>;

    fn observer(&self) -> Option<Arc<dyn CallObserver>>;

    fn route(&self, router: axum::Router) -> axum::Router;

    fn open(&self, router: axum::Router) -> axum::Router;

    fn close(&self) -> BoxFuture<'_, ()>;
}

impl<T: Extension> Hooks for T {
    fn name(&self) -> &'static str {
        std::any::type_name::<T>()
    }

    fn guard(&self) -> Option<Arc<dyn CallGuard>> {
        Extension::guard(self)
    }

    fn observer(&self) -> Option<Arc<dyn CallObserver>> {
        Extension::observer(self)
    }

    fn route(&self, router: axum::Router) -> axum::Router {
        Extension::route(self, router)
    }

    fn open(&self, router: axum::Router) -> axum::Router {
        Extension::open(self, router)
    }

    fn close(&self) -> BoxFuture<'_, ()> {
        Box::pin(Extension::close(self))
    }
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

    /// The last extension plugged in is outermost.
    pub(crate) fn mount(&self, mut mcp: axum::Router, mut open: axum::Router) -> (axum::Router, axum::Router) {
        for contribution in &self.0 {
            mcp = contribution.hooks.route(mcp);
            open = contribution.hooks.open(open);
        }
        (mcp, open)
    }

    /// Closes every extension at once, each in its own task, until `deadline`.
    pub(crate) async fn close(&self, deadline: Instant) {
        let closing = self.0.iter().map(|contribution| {
            let name = contribution.name;
            let hooks = Arc::clone(&contribution.hooks);
            let closed = tokio::spawn(async move { hooks.close().await });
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
}

/// Skips `check` and `init`; authenticates nothing.
#[cfg(test)]
pub(crate) fn contribution(extension: impl Extension) -> Contribution {
    Contributor::new(Arc::new(extension), false).read()
}

/// As [`contribution`], but its sections authenticate.
#[cfg(test)]
pub(crate) fn authenticating(extension: impl Extension) -> Contribution {
    Contributor::new(Arc::new(extension), true).read()
}
