//! [`Contributions`]: what the extensions give, read once after every `init`.
//!
//! A hotreload never gets it, so it cannot read the hooks again.

use std::sync::Arc;

use dbmcp_mcp::{Call, CallGuard, CallObserver, Check, Server};

use crate::extension::Extension;

/// An initialised extension whose contribution is still to be read.
pub(crate) struct Contributor(Arc<dyn Hooks>);

impl Contributor {
    pub(crate) fn new<T: Extension>(extension: Arc<T>) -> Self {
        Self(extension)
    }

    pub(crate) fn read(self) -> Contribution {
        Contribution {
            name: self.0.name(),
            authenticates: self.0.authenticates(),
            guard: self.0.guard(),
            observer: self.0.observer(),
            hooks: self.0,
        }
    }
}

/// What one extension gives.
pub(crate) struct Contribution {
    name: &'static str,
    authenticates: bool,
    guard: Option<Arc<dyn CallGuard>>,
    observer: Option<Arc<dyn CallObserver>>,
    hooks: Arc<dyn Hooks>,
}

/// [`Extension`]'s hooks, type-erased.
trait Hooks: Send + Sync {
    fn name(&self) -> &'static str;

    fn authenticates(&self) -> bool;

    fn guard(&self) -> Option<Arc<dyn CallGuard>>;

    fn observer(&self) -> Option<Arc<dyn CallObserver>>;

    fn route(&self, router: axum::Router) -> axum::Router;

    fn open(&self, router: axum::Router) -> axum::Router;
}

impl<T: Extension> Hooks for T {
    fn name(&self) -> &'static str {
        std::any::type_name::<T>()
    }

    fn authenticates(&self) -> bool {
        Extension::authenticates(self)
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
    /// The type names of the extensions that authenticate HTTP requests.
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
    pub(crate) fn routed(&self) -> bool {
        !self.0.is_empty()
    }

    /// Runs each extension's HTTP hooks; the last plugged in is outermost.
    pub(crate) fn mount(&self, mut mcp: axum::Router, mut open: axum::Router) -> (axum::Router, axum::Router) {
        for contribution in &self.0 {
            mcp = contribution.hooks.route(mcp);
            open = contribution.hooks.open(open);
        }
        (mcp, open)
    }
}

/// An extension's guard as [`Server::guard`] takes it.
struct Shared(Arc<dyn CallGuard>);

impl CallGuard for Shared {
    fn check<'a>(&'a self, call: &'a Call<'a>) -> Check<'a> {
        self.0.check(call)
    }
}

/// Test helper: skips `check` and `init`.
#[cfg(test)]
pub(crate) fn contribution(extension: impl Extension) -> Contribution {
    Contributor::new(Arc::new(extension)).read()
}
