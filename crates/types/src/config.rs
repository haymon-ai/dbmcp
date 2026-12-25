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
    pub hot_reload: bool,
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

    /// The secret settings of every section, in a fixed order.
    ///
    /// [`Debug`] hides them, so a change check hashes them beside it.
    pub fn secrets(&self) -> impl Iterator<Item = Option<&SecretString>> {
        // No `..`: a new field must be sorted here as secret or not.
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

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use secrecy::ExposeSecret;

    use super::*;

    #[test]
    fn a_source_lists_database_ssh_and_privacy_secrets_in_order() {
        let source = Source {
            id: Source::DEFAULT_ID.into(),
            database: database::Config {
                password: Some("db".into()),
                ..database::Config::default()
            },
            privacy: Some(privacy::Config {
                key: Some("hmac".into()),
                ..privacy::Config::default()
            }),
            ssh: Some(ssh::Config {
                host: "bastion".into(),
                port: ssh::Config::DEFAULT_PORT,
                user: "ops".into(),
                password: Some("ssh".into()),
                key: None,
                key_passphrase: Some("phrase".into()),
                known_hosts: None,
                strict_host_key_checking: ssh::Config::DEFAULT_STRICT_HOST_KEY_CHECKING,
                keepalive_interval: Duration::ZERO,
                local_port: None,
            }),
        };
        let secrets: Vec<_> = source
            .secrets()
            .map(|secret| secret.map(ExposeSecret::expose_secret))
            .collect();
        assert_eq!(secrets, [Some("db"), Some("ssh"), Some("phrase"), Some("hmac")]);
    }

    #[test]
    fn a_source_without_ssh_or_privacy_lists_the_database_password_only() {
        let source = Source {
            id: Source::DEFAULT_ID.into(),
            database: database::Config::default(),
            privacy: None,
            ssh: None,
        };
        let secrets: Vec<_> = source.secrets().map(|secret| secret.is_some()).collect();
        assert_eq!(secrets, [false]);
    }
}
