//! Top-level [`Config`] composing the transport, the [`Source`] list, and the http and telemetry sections.

use crate::transport::Transport;
use crate::{Source, http, telemetry};

/// Runtime configuration for the MCP server.
#[derive(Clone, Debug)]
pub struct Config {
    /// MCP transport the server runs on.
    pub transport: Transport,

    /// One per `sources:` entry in config order, or [`Source::DEFAULT_ID`]; empty if kept outside the config.
    pub sources: Vec<Source>,

    /// HTTP transport settings (present only when the HTTP transport is selected).
    pub http: Option<http::Config>,

    /// Telemetry settings, or why telemetry resolved off.
    pub telemetry: Result<telemetry::Config, telemetry::Off>,

    /// Whether edits to the config and env files apply while serving.
    pub hotreload: bool,
}
