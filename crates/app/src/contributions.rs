//! [`Contributions`]: what the extensions give once their `init` ends.
//!
//! Each extension's `init` gives a [`Contributor`]. Once every `init` ended,
//! the start reads each one's `authenticates`, `guard`, `observer`, `route`
//! and `open` into a [`Contribution`], collects them into [`Contributions`]
//! and hands that to the transport and the server; a hotreload never gets it,
//! so it cannot read them again.

use std::fmt;
use std::sync::Arc;

use dbmcp_mcp::{Call, CallGuard, CallObserver, Check, Server};

use crate::extension::Extension;

/// An initialised extension whose contribution is still to be read.
pub(crate) struct Contributor(Box<dyn FnOnce() -> Contribution + Send>);

impl Contributor {
    pub(crate) fn new<T: Extension>(extension: Arc<T>) -> Self {
        Self(Box::new(move || Contribution::read(&extension)))
    }

    /// Reads the contribution; call it once every extension's `init` ended.
    pub(crate) fn read(self) -> Contribution {
        (self.0)()
    }
}

/// What one extension gives once every `init` ended, with its type name.
pub(crate) struct Contribution {
    name: &'static str,
    authenticates: bool,
    guard: Option<Arc<dyn CallGuard>>,
    observer: Option<Arc<dyn CallObserver>>,
    routes: Arc<dyn Routes>,
}

impl Contribution {
    fn read<T: Extension>(extension: &Arc<T>) -> Self {
        Self {
            name: std::any::type_name::<T>(),
            authenticates: extension.authenticates(),
            guard: extension.guard(),
            observer: extension.observer(),
            routes: Arc::clone(extension) as Arc<dyn Routes>,
        }
    }
}

impl fmt::Debug for Contribution {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Contribution")
            .field("name", &self.name)
            .field("authenticates", &self.authenticates)
            .field("guard", &self.guard.is_some())
            .field("observer", &self.observer.is_some())
            .finish_non_exhaustive()
    }
}

/// An extension's HTTP hooks, kept after `init`.
trait Routes: Send + Sync {
    fn route(&self, router: axum::Router) -> axum::Router;

    fn open(&self, router: axum::Router) -> axum::Router;
}

impl<T: Extension> Routes for T {
    fn route(&self, router: axum::Router) -> axum::Router {
        Extension::route(self, router)
    }

    fn open(&self, router: axum::Router) -> axum::Router {
        Extension::open(self, router)
    }
}

/// Every extension's [`Contribution`], in plug-in order.
#[derive(Debug, Default)]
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

    /// Whether an extension authenticates HTTP requests in place of `http.auth_token`.
    pub(crate) fn authenticated(&self) -> bool {
        self.0.iter().any(|contribution| contribution.authenticates)
    }

    /// Whether an extension guards tool calls.
    pub(crate) fn guarded(&self) -> bool {
        self.0.iter().any(|contribution| contribution.guard.is_some())
    }

    /// Adds each extension's guard to `server`, in plug-in order.
    pub(crate) fn guard(&self, mut server: Server) -> Server {
        for contribution in &self.0 {
            if let Some(guard) = &contribution.guard {
                server = server.guard(contribution.name, Shared(Arc::clone(guard)));
            }
        }
        server
    }

    /// Each extension's observer with its type name, in plug-in order.
    pub(crate) fn observers(&self) -> impl Iterator<Item = (&'static str, Arc<dyn CallObserver>)> + '_ {
        self.0.iter().filter_map(|contribution| {
            let observer = contribution.observer.as_ref()?;
            Some((contribution.name, Arc::clone(observer)))
        })
    }

    /// Whether an extension may add routes, and so needs the `Host`/`Origin` check.
    ///
    /// Every extension may: the hooks cannot tell an added route from none.
    pub(crate) fn routed(&self) -> bool {
        !self.0.is_empty()
    }

    /// Wraps `mcp` and adds to `open` with each extension's hooks; the last plugged in is outermost.
    pub(crate) fn mount(&self, mut mcp: axum::Router, mut open: axum::Router) -> (axum::Router, axum::Router) {
        for contribution in &self.0 {
            mcp = contribution.routes.route(mcp);
            open = contribution.routes.open(open);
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

/// `extension`'s contribution without `check` or `init`.
#[cfg(test)]
pub(crate) fn contribution(extension: impl Extension) -> Contribution {
    Contribution::read(&Arc::new(extension))
}
