//! [`Extension`]: what a build plugs into [`App`](crate::App).

use std::fmt::Debug;
use std::sync::Arc;

use dbmcp_config::{Configuration, Entries, Sections, fragment};
use dbmcp_mcp::{CallGuard, CallObserver};
use dbmcp_types::Config;
use tokio::sync::watch;
use tokio::time::Instant;

use crate::announcer::Announcer;
use crate::check::Drafts;
use crate::contributions::Contributor;
use crate::hub::Hub;
use crate::storage::BoxFuture;

/// What [`Extension::init`] gets; owned, so an extension may keep any part.
#[non_exhaustive]
#[derive(Debug)]
pub struct ExtensionInit<T> {
    /// The extension's own sections, validated.
    pub config: T,
    /// The dbmcp config loaded at start.
    pub global: Arc<Config>,
    /// The dbmcp config, updated on each applied hotreload, after every [`Reconfigure::Commit`].
    ///
    /// It can run ahead of the extension's own sections: an extension that keys
    /// its section by source id must refuse ids the section does not name.
    pub live: watch::Receiver<Arc<Config>>,
    /// Checks a draft config before it is stored.
    pub drafts: Drafts,
    /// Checks one source entry, by the rules of a config file, before it is stored.
    ///
    /// It holds the `${}` variables and `privacy.model` the sources are served with.
    /// An applied hotreload that changes them sends new ones before any [`Reconfigure::Commit`] runs.
    pub entries: watch::Receiver<Arc<Entries>>,
    /// Announces a changed [`guard`](Extension::guard).
    pub announcer: Announcer,
}

/// How an extension takes its changed sections; see [`Extension::reconfigure`].
#[non_exhaustive]
pub enum Reconfigure {
    /// Only a restart applies them: the extension keeps what it runs on.
    Restart,
    /// Makes them live; dropped unrun if the reload is refused.
    ///
    /// Runs while tool calls are served: only swap a pointer, never block or panic.
    Commit(Box<dyn FnOnce() + Send>),
}

impl Reconfigure {
    /// Makes the sections live by running `commit`.
    #[must_use]
    pub fn commit(commit: impl FnOnce() + Send + 'static) -> Self {
        Self::Commit(Box::new(commit))
    }
}

impl Debug for Reconfigure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Restart => "Restart",
            Self::Commit(_) => "Commit",
        })
    }
}

/// A plug-in for [`App`](crate::App); every hook defaults to a no-op.
pub trait Extension: Debug + Send + Sync + 'static {
    /// The root sections the extension owns; `()` for none.
    type Config: Configuration + Debug + Send + Sync + 'static;

    /// Called once the config is loaded, one extension at a time in plug-in order.
    ///
    /// Write it as `async fn init`. It has no time limit, so bound any network
    /// call. A refusal or a panic ends the start, naming the extension; no later one runs.
    /// With a [`Storage::fallback`](crate::Storage::fallback), every extension runs
    /// `init` once more on the fallback's config instead. Nothing stops what the
    /// first `init` started, so keep it in `self` and reuse or end it there.
    ///
    /// Check section values in [`Configuration::validate`] instead, and rules
    /// that read the dbmcp config in [`Configuration::validate_with`]: `--check`,
    /// a draft check and a hotreload never run `init`.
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

    /// Prepares the extension's changed sections, so a hotreload can take them live.
    ///
    /// Write it as `async fn reconfigure`. Called one extension at a time in
    /// plug-in order, when its sections are valid and differ from the ones it
    /// runs on. `global` is the dbmcp config of this reload. The default leaves
    /// the sections to a restart.
    ///
    /// Change nothing here and do not block the thread: the reload can still be
    /// refused, and the future dropped at any await. Build the new state, then
    /// return a [`Reconfigure::commit`] that swaps it in. The commits run just
    /// after the sources are swapped: for a moment a call can reach a changed
    /// source under the old sections, even one whose id stayed the same.
    ///
    /// Return [`Reconfigure::Restart`] if any changed field cannot go live.
    /// `guard`, `observer`, `route` and `routes` are not read again: turning
    /// authentication off live would leave `/mcp` open.
    ///
    /// # Errors
    ///
    /// A value-free reason that refuses the whole reload, for sections `init`
    /// would refuse too; asked again at the next edit. A panic, or taking over
    /// 10 seconds, also refuses it.
    fn reconfigure(
        &self,
        config: Self::Config,
        global: Arc<Config>,
    ) -> impl Future<Output = Result<Reconfigure, String>> + Send {
        let _ = (config, global);
        async { Ok(Reconfigure::Restart) }
    }

    /// Whether, with `config`, [`Extension::route`] refuses every `/mcp` request it cannot authenticate.
    ///
    /// Trusted: `true` lets HTTP bind a non-loopback host without `http.auth_token`
    /// and turns that token's check off. A hotreload's answer only decides whether
    /// its config is refused.
    fn authenticates(config: &Self::Config) -> bool {
        let _ = config;
        false
    }

    /// Decides which tool calls may run, and so which tools a caller sees.
    ///
    /// Read once, after `init`. Once any extension returns a guard, a call runs
    /// only if at least one allows it and none denies it. `None` from all leaves
    /// calls unguarded; to forbid that, make the guard's section required.
    /// Announce a changed guard through [`ExtensionInit::announcer`].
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
    /// Add pages in [`Extension::routes`] instead: a route added here is also
    /// wrapped by every extension plugged in later.
    fn route(&self, router: axum::Router) -> axum::Router {
        router
    }

    /// Pages served beside `/mcp`, over HTTP only.
    ///
    /// Read once, after `init`. They skip the bearer check and every
    /// [`Extension::route`] layer, so a page that needs authentication adds
    /// its own layer. They get the `Host`/`Origin` check
    /// (DNS rebinding protection) and CORS: `Host` must be in
    /// `http.allowed_hosts`, and an `Origin`, if sent, in `http.allowed_origins`
    /// or the server's own. `Origin: null`, which a form sends under
    /// `Referrer-Policy: no-referrer`, is refused unless listed.
    ///
    /// A route that changes state by cookie still needs its own cross-site
    /// protection: an empty `http.allowed_origins` turns the `Origin` check off,
    /// and behind a TLS proxy without HSTS an `http://` page of the same host
    /// passes in a browser that sends no `Sec-Fetch-Site`.
    ///
    /// A page under `/mcp/` replaces the MCP endpoint and its checks at that path.
    ///
    /// # Panics
    ///
    /// The HTTP transport panics at start if two fallbacks are set, here or in
    /// [`Extension::route`], or if a route clashes with one already served:
    /// `/mcp`, or the same method on the same path, such as `GET /healthz`.
    fn routes(&self) -> Option<axum::Router> {
        None
    }

    /// Finishes queued work, such as an observer's writes, before the process ends.
    ///
    /// Write it as `async fn close`. Called once when serving ends, also after
    /// an error, but not when the start fails: no tool call was served. By then
    /// the transport has ended and [`CallObserver::on_call`] has seen every
    /// call, unless one still runs a second after closing began.
    ///
    /// All extensions close at the same time, beside the connection pools,
    /// until `deadline`: 3 seconds after closing began, the wait for the last
    /// calls included. Whatever is unwritten then is lost. A panic or a timeout
    /// is logged and changes nothing else.
    fn close(&self, deadline: Instant) -> impl Future<Output = ()> + Send {
        let _ = deadline;
        async {}
    }
}

/// Checks one extension's sections against the dbmcp config; `Ok(true)` if they authenticate, else a value-free reason.
pub(crate) type Checker = fn(&Sections, &Config) -> Result<bool, String>;

/// The app's object-safe view of an [`Extension`].
pub(crate) trait Plugged: Debug + Send + Sync {
    fn schema(&self) -> serde_json::Value;

    /// [`Plugged::check`] without keeping the sections.
    fn checker(&self) -> Checker;

    /// Takes and keeps the extension's sections.
    fn check(&mut self, sections: &Sections, global: &Config) -> Result<(), String>;

    fn init<'a>(&'a mut self, init: ExtensionInit<()>, hub: &'a mut Hub) -> BoxFuture<'a, Result<Contributor, String>>;

    fn name(&self) -> &'static str;

    fn reconfigure<'a>(
        &'a self,
        sections: &'a Sections,
        global: Arc<Config>,
    ) -> BoxFuture<'a, Result<Reconfigure, String>>;

    fn guard(&self) -> Option<Arc<dyn CallGuard>>;

    fn observer(&self) -> Option<Arc<dyn CallObserver>>;

    fn route(&self, router: axum::Router) -> axum::Router;

    fn routes(&self) -> Option<axum::Router>;

    fn close(&self, deadline: Instant) -> BoxFuture<'_, ()>;
}

pub(crate) fn plug(extension: impl Extension) -> Box<dyn Plugged> {
    Box::new(Plug {
        extension: Arc::new(extension),
        config: None,
    })
}

/// An initialised extension's hooks; `check` and `init` panic on it.
pub(crate) fn initialised<T: Extension>(extension: Arc<T>) -> Arc<dyn Plugged> {
    Arc::new(Plug {
        extension,
        config: None,
    })
}

#[derive(Debug)]
struct Plug<T: Extension> {
    extension: Arc<T>,
    config: Option<T::Config>,
}

impl<T: Extension> Plugged for Plug<T> {
    fn schema(&self) -> serde_json::Value {
        fragment::<T::Config>()
    }

    fn checker(&self) -> Checker {
        |sections, global| {
            sections
                .take::<T::Config>(global)
                .map(|config| T::authenticates(&config))
        }
    }

    fn check(&mut self, sections: &Sections, global: &Config) -> Result<(), String> {
        self.config = Some(sections.take::<T::Config>(global)?);
        Ok(())
    }

    fn init<'a>(&'a mut self, init: ExtensionInit<()>, hub: &'a mut Hub) -> BoxFuture<'a, Result<Contributor, String>> {
        let config = self.config.take().expect("check runs before init");
        let authenticates = T::authenticates(&config);
        let init = ExtensionInit {
            config,
            global: init.global,
            live: init.live,
            drafts: init.drafts,
            entries: init.entries,
            announcer: init.announcer,
        };
        hub.enter(std::any::type_name::<T>());
        Box::pin(async move {
            let extension = Arc::get_mut(&mut self.extension).expect("init runs before a contribution shares it");
            extension.init(init, hub).await?;
            Ok(Contributor::new(Arc::clone(&self.extension), authenticates))
        })
    }

    fn name(&self) -> &'static str {
        std::any::type_name::<T>()
    }

    fn reconfigure<'a>(
        &'a self,
        sections: &'a Sections,
        global: Arc<Config>,
    ) -> BoxFuture<'a, Result<Reconfigure, String>> {
        Box::pin(async move { self.extension.reconfigure(sections.take(&global)?, global).await })
    }

    fn guard(&self) -> Option<Arc<dyn CallGuard>> {
        self.extension.guard()
    }

    fn observer(&self) -> Option<Arc<dyn CallObserver>> {
        self.extension.observer()
    }

    fn route(&self, router: axum::Router) -> axum::Router {
        self.extension.route(router)
    }

    fn routes(&self) -> Option<axum::Router> {
        self.extension.routes()
    }

    fn close(&self, deadline: Instant) -> BoxFuture<'_, ()> {
        Box::pin(self.extension.close(deadline))
    }
}
