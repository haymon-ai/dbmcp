//! Top-level [`Config`] composing the transport, the [`Source`] list, and the http and telemetry sections.

use crate::transport::Transport;
use crate::{http, privacy, source, ssh, telemetry};

/// Runtime configuration for the MCP server.
///
/// Composes the selected [`Transport`] with the [`Source`] list and the
/// optional [`http::Config`] and [`telemetry::Config`] sections.
/// HTTP config is present only when `transport` / `DBMCP_TRANSPORT` is `http`;
/// telemetry config only when telemetry resolves on.
#[derive(Clone, Debug)]
pub struct Config {
    /// MCP transport the server runs on.
    pub transport: Transport,

    /// The sources to serve, in config order; never empty.
    ///
    /// The loader fills one per `sources:` entry, or without `sources:` one
    /// named [`Source::DEFAULT_ID`].
    pub sources: Vec<Source>,

    /// HTTP transport settings (present only when the HTTP transport is selected).
    pub http: Option<http::Config>,

    /// Telemetry settings, or why telemetry resolved off.
    pub telemetry: Result<telemetry::Config, telemetry::Off>,
}

/// One source to serve: its connection, privacy, and SSH settings.
///
/// Privacy config is present only when the source's `privacy.mode` is not
/// `none`; SSH config only when its `ssh.host` is set.
#[derive(Clone, Debug)]
pub struct Source {
    /// Names the source; unique within [`Config::sources`].
    pub id: String,

    /// Source connection and behavior settings.
    pub source: source::Config,

    /// Privacy settings (`None` = privacy mode `none`).
    pub privacy: Option<privacy::Config>,

    /// SSH tunnel settings (`None` = connect to the database directly).
    pub ssh: Option<ssh::Config>,
}

impl Source {
    /// Id of the one source the loader builds from the root without `sources:`.
    pub const DEFAULT_ID: &str = "default";
}
