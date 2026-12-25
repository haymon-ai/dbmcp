//! HTTP transport binding and security settings.

use std::net::IpAddr;

use secrecy::SecretString;

/// HTTP transport binding and security settings.
#[derive(Clone, Debug)]
pub struct Config {
    /// Bind host for HTTP transport.
    pub host: String,

    /// Bind port for HTTP transport.
    pub port: u16,

    /// Allowed browser origins for both CORS preflight and rmcp server-side validation.
    pub allowed_origins: Vec<String>,

    /// Allowed host names.
    pub allowed_hosts: Vec<String>,

    /// Bearer token required on every request; `None` disables authentication.
    pub auth_token: Option<SecretString>,

    /// Permits a non-loopback bind without an `auth_token`.
    pub allow_unauthenticated: bool,
}

impl Config {
    /// Default HTTP bind host.
    pub const DEFAULT_HOST: &'static str = "127.0.0.1";
    /// Default HTTP bind port.
    pub const DEFAULT_PORT: u16 = 9001;

    /// The secret settings, set or not, in a fixed order.
    ///
    /// [`Debug`] hides them, so a change check hashes them beside it.
    pub fn secrets(&self) -> impl Iterator<Item = Option<&SecretString>> {
        // No `..`: a new field must be sorted here as secret or not.
        let Self {
            host: _,
            port: _,
            allowed_origins: _,
            allowed_hosts: _,
            auth_token,
            allow_unauthenticated: _,
        } = self;
        [auth_token.as_ref()].into_iter()
    }

    /// Return default allowed CORS origins.
    ///
    /// Covers every loopback host in [`Self::default_allowed_hosts`], each
    /// with the `:*` port wildcard so local browser clients on any port
    /// (e.g. `http://localhost:5173`) are accepted.
    #[must_use]
    pub fn default_allowed_origins() -> Vec<String> {
        vec![
            "http://localhost:*".into(),
            "http://127.0.0.1:*".into(),
            "http://[::1]:*".into(),
            "https://localhost:*".into(),
            "https://127.0.0.1:*".into(),
            "https://[::1]:*".into(),
        ]
    }

    /// Returns default allowed host names.
    #[must_use]
    pub fn default_allowed_hosts() -> Vec<String> {
        vec!["localhost".into(), "127.0.0.1".into(), "::1".into()]
    }

    /// Returns `true` when `host` only accepts connections from this machine.
    ///
    /// Loopback IP literals and `localhost` count as loopback. Any other
    /// host name, and the unspecified addresses (`0.0.0.0`, `::`), do not.
    #[must_use]
    pub fn is_loopback(&self) -> bool {
        let host = self.host.trim();
        let host = host.strip_circumfix('[', ']').unwrap_or(host);
        if host.eq_ignore_ascii_case("localhost") {
            return true;
        }
        host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
    }
}

#[cfg(test)]
mod tests {
    use secrecy::ExposeSecret;

    use super::*;

    fn config(auth_token: Option<&str>) -> Config {
        Config {
            host: Config::DEFAULT_HOST.into(),
            port: Config::DEFAULT_PORT,
            allowed_origins: Config::default_allowed_origins(),
            allowed_hosts: Vec::new(),
            auth_token: auth_token.map(Into::into),
            allow_unauthenticated: false,
        }
    }

    fn exposed(config: &Config) -> Vec<Option<&str>> {
        config
            .secrets()
            .map(|secret| secret.map(ExposeSecret::expose_secret))
            .collect()
    }

    #[test]
    fn the_auth_token_is_a_secret() {
        assert_eq!(exposed(&config(Some("bearer"))), [Some("bearer")]);
    }

    #[test]
    fn an_unset_auth_token_keeps_its_place() {
        assert_eq!(exposed(&config(None)), [None]);
    }
}
