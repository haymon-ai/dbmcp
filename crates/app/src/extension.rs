//! [`Extension`]: what a build plugs into [`App`](crate::App) with
//! [`AppBuilder::extension`](crate::AppBuilder::extension).
//!
//! An extension owns root sections of the config files ([`Extension::Config`]),
//! gets them once the config is loaded ([`Extension::init`]), and may wrap the
//! HTTP `/mcp` route ([`Extension::route`]). Every hook defaults to doing
//! nothing; the dbmcp binary plugs in none.

use std::fmt::Debug;
use std::sync::Arc;

use dbmcp_config::{Configuration, Sections, fragment};
use dbmcp_types::Config;

/// What [`Extension::init`] gets.
///
/// Owned, so an extension may keep any part. New fields may be added: read
/// them, never build or fully destructure it.
#[non_exhaustive]
#[derive(Debug)]
pub struct ExtensionInit<T> {
    /// The extension's own sections: schema-checked, deserialized, validated.
    pub config: T,
    /// The loaded dbmcp config, shared read-only.
    pub server: Arc<Config>,
}

/// What a build plugs into [`App`](crate::App); every hook is optional.
pub trait Extension: Debug + Send + Sync + 'static {
    /// The extension's root sections, loaded from the same files as the dbmcp
    /// settings; `()` for none.
    type Config: Configuration + Debug + Send + Sync + 'static;

    /// Builds the extension's state from its config once the dbmcp config is
    /// loaded. The default ignores it.
    ///
    /// # Errors
    ///
    /// A value-free reason the start fails with.
    fn init(&mut self, init: ExtensionInit<Self::Config>) -> Result<(), String> {
        let _ = init;
        Ok(())
    }

    /// Wraps the HTTP `/mcp` `router` and may add routes; the default returns it as is.
    ///
    /// Layers wrap `/mcp` outside its bearer check and inside CORS; routes
    /// added here skip the bearer check. The last extension plugged in is
    /// outermost.
    ///
    /// Only `/mcp` checks the `Host` and `Origin` headers (DNS rebinding
    /// protection): a route added here accepts any `Host`, so it must check
    /// `Host` itself before it serves anything not meant for every caller.
    fn route(&self, router: axum::Router) -> axum::Router {
        router
    }
}

/// The app's object-safe view of an [`Extension`].
pub(crate) trait Plugged: Debug + Send + Sync {
    /// The schema fragment of [`Extension::Config`].
    fn fragment(&self) -> serde_json::Value;

    /// Takes the extension's own sections only to check them.
    fn check(&self, sections: &Sections) -> Result<(), String>;

    /// Takes the extension's own sections and passes them to [`Extension::init`].
    fn init(&mut self, server: &Arc<Config>, sections: &Sections) -> Result<(), String>;

    /// The extension's [`Extension::route`].
    fn layer(&self, router: axum::Router) -> axum::Router;
}

impl<T: Extension> Plugged for T {
    fn fragment(&self) -> serde_json::Value {
        fragment::<T::Config>()
    }

    fn check(&self, sections: &Sections) -> Result<(), String> {
        sections.take::<T::Config>().map(drop)
    }

    fn init(&mut self, server: &Arc<Config>, sections: &Sections) -> Result<(), String> {
        let config = sections.take::<T::Config>()?;
        Extension::init(
            self,
            ExtensionInit {
                config,
                server: Arc::clone(server),
            },
        )
    }

    fn layer(&self, router: axum::Router) -> axum::Router {
        self.route(router)
    }
}
