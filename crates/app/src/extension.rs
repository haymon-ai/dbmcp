//! [`Extension`]: what a build plugs into [`App`](crate::App).

use std::fmt::Debug;
use std::sync::Arc;

use dbmcp_config::{Configuration, Sections, fragment};
use dbmcp_mcp::CallObserver;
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
    ///
    /// It can run ahead of `config`: an extension that keys its section by source
    /// id must refuse ids the section does not name.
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
    /// Check section values in [`Configuration::validate`] instead: a hotreload runs only that.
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

    /// Sees every routed tool call and handshake after the app's metrics, in
    /// plug-in order. Read once, after `init`; a panic in it is contained.
    ///
    /// Its [`CallObserver::before`] is asked in the same order until one
    /// refuses the call; a panic there refuses the call too.
    fn observer(&self) -> Option<Arc<dyn CallObserver>> {
        None
    }

    /// Wraps the HTTP `/mcp` router outside its bearer check and inside CORS;
    /// the last extension plugged in is outermost.
    ///
    /// Added routes skip the bearer check and the `Host`/`Origin` check (DNS
    /// rebinding protection), so they must check `Host` themselves before
    /// they serve anything not meant for every caller.
    fn route(&self, router: axum::Router) -> axum::Router {
        router
    }
}

/// Checks one extension's sections; fails with a value-free reason.
pub(crate) type Checker = fn(&Sections) -> Result<(), String>;

/// The app's object-safe view of an [`Extension`].
pub(crate) trait Plugged: Debug + Send + Sync {
    fn schema(&self) -> serde_json::Value;

    /// [`Plugged::check`] without keeping the sections.
    fn checker(&self) -> Checker;

    /// Takes and keeps the extension's sections.
    fn check(&mut self, sections: &Sections) -> Result<(), String>;

    fn init(
        &mut self,
        live: watch::Receiver<Arc<Config>>,
        reloads: watch::Receiver<Option<ReloadOutcome>>,
    ) -> Result<(), String>;

    /// The extension's type name if it authenticates HTTP requests; `None` before `init`.
    fn authenticator(&self) -> Option<&'static str>;

    fn observer(&self) -> Option<(&'static str, Arc<dyn CallObserver>)>;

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

    fn checker(&self) -> Checker {
        |sections| sections.take::<T::Config>().map(drop)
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

    fn observer(&self) -> Option<(&'static str, Arc<dyn CallObserver>)> {
        self.extension
            .observer()
            .map(|observer| (std::any::type_name::<T>(), observer))
    }

    fn route(&self, router: axum::Router) -> axum::Router {
        self.extension.route(router)
    }
}
