//! Top-level [`Config`] composing the transport, the [`Source`] list, and the http and telemetry sections.

use secrecy::SecretString;

use crate::transport::Transport;
use crate::{database, http, privacy, ssh, telemetry};

/// Runtime configuration for the MCP server.
///
/// Composes the selected [`Transport`] with the [`Source`] list and the
/// optional [`http::Config`] and [`telemetry::Config`] sections.
/// HTTP config is present only when `transport` / `DBMCP_TRANSPORT` is `http`;
/// telemetry config only when telemetry resolves on.
#[non_exhaustive]
#[derive(Clone, Debug)]
pub struct Config {
    /// MCP transport the server runs on.
    pub transport: Transport,

    /// One per `sources:` entry in config order, or [`Source::DEFAULT_ID`]; never empty.
    pub sources: Vec<Source>,

    /// HTTP transport settings (present only when the HTTP transport is selected).
    pub http: Option<http::Config>,

    /// Telemetry settings, or why telemetry resolved off.
    pub telemetry: Result<telemetry::Config, telemetry::Off>,

    /// Whether edits to the config and env files apply while serving.
    pub hotreload: bool,
}

impl Config {
    /// Composes a config from its parts.
    #[must_use]
    pub fn new(
        transport: Transport,
        sources: Vec<Source>,
        http: Option<http::Config>,
        telemetry: Result<telemetry::Config, telemetry::Off>,
        hotreload: bool,
    ) -> Self {
        Self {
            transport,
            sources,
            http,
            telemetry,
            hotreload,
        }
    }
}

/// One source to serve: its connection, privacy, and SSH settings.
///
/// Privacy config is present only when the source's `privacy.mode` is not
/// `none`; SSH config only when its `ssh.host` is set.
#[derive(Clone, Debug)]
pub struct Source {
    /// Names the source; unique within [`Config::sources`].
    pub id: String,

    /// Database connection and behavior settings.
    pub database: database::Config,

    /// Privacy settings (`None` = privacy mode `none`).
    pub privacy: Option<privacy::Config>,

    /// SSH tunnel settings (`None` = connect to the database directly).
    pub ssh: Option<ssh::Config>,
}

impl Source {
    /// Id of the one source the loader builds from the root without `sources:`.
    pub const DEFAULT_ID: &str = "default";

    /// Secret settings, set or not, in a fixed order.
    pub fn secrets(&self) -> impl Iterator<Item = Option<&SecretString>> {
        let Self {
            id: _,
            database,
            privacy,
            ssh,
        } = self;
        database
            .secrets()
            .chain(ssh.iter().flat_map(ssh::Config::secrets))
            .chain(privacy.iter().flat_map(privacy::Config::secrets))
    }
}
