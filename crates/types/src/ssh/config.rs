//! Resolved SSH tunnel settings.

use std::path::PathBuf;
use std::time::Duration;

use secrecy::SecretString;

use super::StrictHostKeyChecking;

/// Resolved SSH tunnel settings.
///
/// Present on [`Config`](crate::Config) only when `ssh.host` / `DBMCP_SSH_HOST` is set.
/// Paths are already `~`-expanded and the `known_hosts` default is resolved.
#[derive(Clone, Debug)]
pub struct Config {
    /// SSH server host.
    pub host: String,

    /// SSH server port (resolved default: [`Self::DEFAULT_PORT`]).
    pub port: u16,

    /// SSH user.
    pub user: String,

    /// SSH password.
    pub password: Option<SecretString>,

    /// Path to the SSH private key.
    pub key: Option<PathBuf>,

    /// Passphrase for the SSH private key.
    pub key_passphrase: Option<SecretString>,

    /// Path to the `known_hosts` file (`None` only when unverified and no home).
    pub known_hosts: Option<PathBuf>,

    /// Host-key verification policy.
    pub strict_host_key_checking: StrictHostKeyChecking,

    /// Keepalive interval (`Duration::ZERO` disables keepalive).
    pub keepalive_interval: Duration,

    /// Local tunnel port (`None` = ephemeral).
    pub local_port: Option<u16>,
}

impl Config {
    /// Default SSH server port.
    pub const DEFAULT_PORT: u16 = 22;
    /// Default host-key verification policy.
    pub const DEFAULT_STRICT_HOST_KEY_CHECKING: StrictHostKeyChecking = StrictHostKeyChecking::Yes;
    /// Default keepalive interval in seconds.
    pub const DEFAULT_KEEPALIVE_INTERVAL_SECS: u64 = 30;

    /// The secret settings, set or not, in a fixed order.
    ///
    /// [`Debug`] hides them, so a change check hashes them beside it.
    pub fn secrets(&self) -> impl Iterator<Item = Option<&SecretString>> {
        // No `..`: a new field must be sorted here as secret or not.
        let Self {
            host: _,
            port: _,
            user: _,
            password,
            key: _,
            key_passphrase,
            known_hosts: _,
            strict_host_key_checking: _,
            keepalive_interval: _,
            local_port: _,
        } = self;
        [password.as_ref(), key_passphrase.as_ref()].into_iter()
    }
}

#[cfg(test)]
mod tests {
    use secrecy::ExposeSecret;

    use super::*;

    fn config(password: Option<&str>, key_passphrase: Option<&str>) -> Config {
        Config {
            host: "bastion".into(),
            port: Config::DEFAULT_PORT,
            user: "deploy".into(),
            password: password.map(Into::into),
            key: None,
            key_passphrase: key_passphrase.map(Into::into),
            known_hosts: None,
            strict_host_key_checking: Config::DEFAULT_STRICT_HOST_KEY_CHECKING,
            keepalive_interval: Duration::ZERO,
            local_port: None,
        }
    }

    fn exposed(config: &Config) -> Vec<Option<&str>> {
        config
            .secrets()
            .map(|secret| secret.map(ExposeSecret::expose_secret))
            .collect()
    }

    #[test]
    fn the_password_and_key_passphrase_are_secrets() {
        assert_eq!(
            exposed(&config(Some("pw"), Some("phrase"))),
            [Some("pw"), Some("phrase")]
        );
    }

    #[test]
    fn an_unset_secret_keeps_its_place() {
        assert_eq!(exposed(&config(None, Some("phrase"))), [None, Some("phrase")]);
    }
}
