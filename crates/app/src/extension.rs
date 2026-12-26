//! [`Extension`]: what a build plugs into [`App`](crate::App).

use std::fmt::Debug;
use std::sync::Arc;

use dbmcp_config::{Configuration, Sections, fragment};
use dbmcp_types::Config;
use tokio::sync::watch;

use crate::outcome::ReloadOutcome;

/// What [`Extension::init`] gets; owned, so an extension may keep any part.
#[non_exhaustive]
#[derive(Debug)]
pub struct ExtensionInit<T> {
    /// The extension's own sections, validated.
    pub config: T,
    /// The dbmcp config loaded at start.
    pub global: Arc<Config>,
    /// The dbmcp config, updated on each applied hotreload; extension sections stay restart-only.
    pub live: watch::Receiver<Arc<Config>>,
    /// How each hotreload attempt ended; `None` before the first.
    pub reloads: watch::Receiver<Option<ReloadOutcome>>,
}

/// A plug-in for [`App`](crate::App); every hook defaults to a no-op.
pub trait Extension: Debug + Send + Sync + 'static {
    /// The root sections the extension owns; `()` for none.
    type Config: Configuration + Debug + Send + Sync + 'static;

    /// Called once the config is loaded, in plug-in order.
    ///
    /// # Errors
    ///
    /// A value-free reason the start fails with.
    fn init(&mut self, init: ExtensionInit<Self::Config>) -> Result<(), String> {
        let _ = init;
        Ok(())
    }

    /// Whether [`Extension::route`] refuses every `/mcp` request it cannot authenticate.
    ///
    /// Read once, after `init`, and trusted: `true` lets HTTP bind a non-loopback
    /// host without `http.auth_token` and turns that token's check off.
    fn authenticates(&self) -> bool {
        false
    }

    /// Wraps the HTTP `/mcp` router outside its bearer check and inside CORS;
    /// the last extension plugged in is outermost.
    ///
    /// Added routes and a fallback skip the bearer check, but get the
    /// `Host`/`Origin` check (DNS rebinding protection) before any extension
    /// runs: a request needs a `Host` in `http.allowed_hosts`, and an `Origin`,
    /// if sent, in `http.allowed_origins` or naming that same host and port.
    /// `Origin: null`, which a form sends under `Referrer-Policy: no-referrer`,
    /// is refused unless listed. An empty `http.allowed_origins` turns the
    /// `Origin` check off, so a route that changes state by cookie still needs
    /// its own cross-site protection.
    fn route(&self, router: axum::Router) -> axum::Router {
        router
    }
}

/// The app's object-safe view of an [`Extension`].
pub(crate) trait Plugged: Debug + Send + Sync {
    fn schema(&self) -> serde_json::Value;

    /// Takes and keeps the extension's sections.
    fn check(&mut self, sections: &Sections) -> Result<(), String>;

    fn init(
        &mut self,
        live: watch::Receiver<Arc<Config>>,
        reloads: watch::Receiver<Option<ReloadOutcome>>,
    ) -> Result<(), String>;

    /// The extension's type name if it authenticates HTTP requests; `None` before `init`.
    fn authenticator(&self) -> Option<&'static str>;

    fn route(&self, router: axum::Router) -> axum::Router;
}

pub(crate) fn plug(extension: impl Extension) -> Box<dyn Plugged> {
    Box::new(Plug {
        extension,
        config: None,
        authenticates: false,
    })
}

#[derive(Debug)]
struct Plug<T: Extension> {
    extension: T,
    config: Option<T::Config>,
    authenticates: bool,
}

impl<T: Extension> Plugged for Plug<T> {
    fn schema(&self) -> serde_json::Value {
        fragment::<T::Config>()
    }

    fn check(&mut self, sections: &Sections) -> Result<(), String> {
        self.config = Some(sections.take::<T::Config>()?);
        Ok(())
    }

    fn init(
        &mut self,
        live: watch::Receiver<Arc<Config>>,
        reloads: watch::Receiver<Option<ReloadOutcome>>,
    ) -> Result<(), String> {
        let config = self.config.take().expect("check runs before init");
        let global = Arc::clone(&live.borrow());
        self.extension.init(ExtensionInit {
            config,
            global,
            live,
            reloads,
        })?;
        self.authenticates = self.extension.authenticates();
        Ok(())
    }

    fn authenticator(&self) -> Option<&'static str> {
        self.authenticates.then(std::any::type_name::<T>)
    }

    fn route(&self, router: axum::Router) -> axum::Router {
        self.extension.route(router)
    }
}
