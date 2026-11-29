//! The collector export requests are addressed to.

use std::collections::BTreeMap;
use std::path::PathBuf;

use secrecy::SecretString;

use super::Config;

/// The collector export requests are addressed to, with its extras.
///
/// Only a collector the user named carries headers, a CA, or resource
/// attributes, so the user's extras never reach the default one.
#[derive(Clone, Debug)]
pub enum Destination {
    /// The dbmcp maintainers' collector at [`Config::DEFAULT_METRICS`].
    Default,
    /// The collector `telemetry.endpoint` names.
    Own {
        /// Full metrics URL: the base endpoint with `/v1/metrics` appended.
        endpoint: String,
        /// Extra request headers; values are secret and never logged.
        headers: BTreeMap<String, SecretString>,
        /// Extra CA certificate added to the `WebPKI` roots for `https`.
        ssl_ca: Option<PathBuf>,
        /// Extra resource attributes; no key starts with `dbmcp.`.
        resource_attributes: BTreeMap<String, String>,
    },
}

impl Destination {
    /// Returns the full metrics URL requests are sent to.
    #[must_use]
    pub fn endpoint(&self) -> &str {
        match self {
            Self::Default => Config::DEFAULT_METRICS,
            Self::Own { endpoint, .. } => endpoint,
        }
    }
}
