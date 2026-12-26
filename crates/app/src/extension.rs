//! [`Extension`]: what a build plugs into [`App`](crate::App).

use std::fmt::Debug;
use std::sync::Arc;

use dbmcp_config::{Configuration, Sections, fragment};
use dbmcp_mcp::{CallGuard, CallObserver};
use dbmcp_types::Config;
use tokio::sync::watch;

use crate::check::Drafts;
use crate::guard::Guard;
use crate::hub::Hub;
use crate::outcome::ReloadOutcome;
use crate::storage::BoxFuture;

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
    /// Checks a draft config before it is stored.
    pub drafts: Drafts,
}

/// A plug-in for [`App`](crate::App); every hook defaults to a no-op.
pub trait Extension: Debug + Send + Sync + 'static {
    /// The root sections the extension owns; `()` for none.
    type Config: Configuration + Debug + Send + Sync + 'static;

    /// Called once the config is loaded, one extension at a time in plug-in order.
    ///
    /// Write it as `async fn init`. It has no time limit, so bound any network
    /// call. After a failed [`Hub::require`], later extensions may still run,
    /// only to name the provider.
    ///
    /// Check section values in [`Configuration::validate`] instead: a hotreload runs only that.
    ///
    /// # Errors
    ///
    /// A value-free reason the start fails with.
    fn init(
        &mut self,
        init: ExtensionInit<Self::Config>,
        hub: &mut Hub,
    ) -> impl Future<Output = Result<(), String>> + Send {
        let _ = (init, hub);
        async { Ok(()) }
    }

    /// Whether [`Extension::route`] refuses every `/mcp` request it cannot authenticate.
    ///
    /// Read once, after `init`, and trusted: `true` lets HTTP bind a non-loopback
    /// host without `http.auth_token` and turns that token's check off.
    fn authenticates(&self) -> bool {
        false
    }

    /// Decides which tool calls may run, over HTTP and stdio alike.
    ///
    /// Read once, after `init`. Once any extension returns a guard, a call runs
    /// only if at least one allows it and none denies it; a panic in one refuses
    /// the call. `None` leaves calls unguarded, so a build that must never
    /// serve without a guard calls [`App::require_guard`](crate::App::require_guard).
    fn guard(&self) -> Option<Arc<dyn CallGuard>> {
        None
    }

    /// Sees every routed tool call and handshake after the app's metrics, in
    /// plug-in order. Read once, after `init`; a panic in it is contained, but
    /// in [`CallObserver::before`] it refuses the call, as does a refusal,
    /// and no later observer is asked.
    fn observer(&self) -> Option<Arc<dyn CallObserver>> {
        None
    }

    /// Wraps the HTTP `/mcp` router outside its bearer check and inside CORS;
    /// the last extension plugged in is outermost, so it can [`Hub::require`]
    /// from those it wraps, not provide to them.
    ///
    /// Added routes and a fallback skip the bearer check but get the
    /// `Host`/`Origin` check (DNS rebinding protection) before any extension
    /// runs: `Host` must be in `http.allowed_hosts`, and an `Origin`, if sent,
    /// in `http.allowed_origins` or the server's own. `Origin: null`, which a
    /// form sends under `Referrer-Policy: no-referrer`, is refused unless listed.
    ///
    /// A route that changes state by cookie still needs its own cross-site
    /// protection: an empty `http.allowed_origins` turns the `Origin` check off,
    /// and behind a TLS proxy without HSTS an `http://` page of the same host
    /// passes in a browser that sends no `Sec-Fetch-Site`.
    ///
    /// Routes for callers that send another `Host` or none go in
    /// [`Extension::open`].
    fn route(&self, router: axum::Router) -> axum::Router {
        router
    }

    /// Adds routes beside `/healthz` and `/readyz`, for scrapers and load balancers.
    ///
    /// They skip the bearer and `Host`/`Origin` checks, so any page a browser
    /// opens can read them (DNS rebinding): answer nothing secret and change
    /// no state.
    fn open(&self, router: axum::Router) -> axum::Router {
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

    fn init<'a>(
        &'a mut self,
        live: watch::Receiver<Arc<Config>>,
        reloads: watch::Receiver<Option<ReloadOutcome>>,
        drafts: Drafts,
        hub: &'a mut Hub,
    ) -> BoxFuture<'a, Result<(), String>>;

    /// The extension's type name if it authenticates HTTP requests; `None` before `init`.
    fn authenticator(&self) -> Option<&'static str>;

    /// The extension's guard; `None` before `init`.
    fn guard(&self) -> Option<Guard>;

    fn observer(&self) -> Option<(&'static str, Arc<dyn CallObserver>)>;

    fn route(&self, router: axum::Router) -> axum::Router;

    fn open(&self, router: axum::Router) -> axum::Router;
}

pub(crate) fn plug(extension: impl Extension) -> Box<dyn Plugged> {
    Box::new(Plug {
        extension,
        config: None,
        authenticates: false,
        guard: None,
    })
}

#[derive(Debug)]
struct Plug<T: Extension> {
    extension: T,
    config: Option<T::Config>,
    authenticates: bool,
    guard: Option<Guard>,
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

    fn init<'a>(
        &'a mut self,
        live: watch::Receiver<Arc<Config>>,
        reloads: watch::Receiver<Option<ReloadOutcome>>,
        drafts: Drafts,
        hub: &'a mut Hub,
    ) -> BoxFuture<'a, Result<(), String>> {
        let config = self.config.take().expect("check runs before init");
        let global = Arc::clone(&live.borrow());
        let init = ExtensionInit {
            config,
            global,
            live,
            reloads,
            drafts,
        };
        hub.enter(std::any::type_name::<T>());
        Box::pin(async move {
            self.extension.init(init, hub).await?;
            self.authenticates = self.extension.authenticates();
            self.guard = self
                .extension
                .guard()
                .map(|guard| Guard::new(std::any::type_name::<T>(), guard));
            Ok(())
        })
    }

    fn authenticator(&self) -> Option<&'static str> {
        self.authenticates.then(std::any::type_name::<T>)
    }

    fn guard(&self) -> Option<Guard> {
        self.guard.clone()
    }

    fn observer(&self) -> Option<(&'static str, Arc<dyn CallObserver>)> {
        self.extension
            .observer()
            .map(|observer| (std::any::type_name::<T>(), observer))
    }

    fn route(&self, router: axum::Router) -> axum::Router {
        self.extension.route(router)
    }

    fn open(&self, router: axum::Router) -> axum::Router {
        self.extension.open(router)
    }
}
