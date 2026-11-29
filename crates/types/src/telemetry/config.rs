//! Resolved telemetry settings.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use secrecy::SecretString;

use super::{Channel, Mode};

/// Header names the telemetry client sets itself, lowercase; `telemetry.headers` cannot set them.
pub const CLIENT_HEADERS: [&str; 5] = [
    "content-type",
    "content-length",
    "host",
    "user-agent",
    "content-encoding",
];

/// Resolved telemetry settings.
///
/// Present on [`crate::Config`] only when telemetry resolved on. The
/// headers, CA, and resource attributes are empty unless the user set
/// `telemetry.endpoint`, so they never reach the default endpoint.
#[derive(Clone, Debug)]
pub struct Config {
    /// [`Mode::Otlp`] or [`Mode::Log`]; never [`Mode::Off`].
    pub mode: Mode,
    /// Full metrics URL: the base endpoint with `/v1/metrics` appended.
    pub endpoint: String,
    /// Extra request headers; values are secret and never logged.
    pub headers: BTreeMap<String, SecretString>,
    /// Extra CA certificate added to the `WebPKI` roots for `https`.
    pub ssl_ca: Option<PathBuf>,
    /// Extra resource attributes; no key starts with `dbmcp.`.
    pub resource_attributes: BTreeMap<String, String>,
    /// Export interval.
    pub interval: Duration,
    /// How this binary was installed.
    pub channel: Channel,
}

impl Config {
    /// Base URL of the dbmcp maintainers' collector, used when `telemetry.endpoint` is unset.
    pub const DEFAULT_ENDPOINT: &str = "https://telemetry.haymon.ai";

    /// Default export interval.
    pub const DEFAULT_INTERVAL: Duration = Duration::from_hours(1);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_endpoint_is_the_maintainers_collector() {
        assert_eq!(Config::DEFAULT_ENDPOINT, "https://telemetry.haymon.ai");
    }

    #[test]
    fn default_interval_is_one_hour() {
        assert_eq!(Config::DEFAULT_INTERVAL.as_secs(), 3600);
    }
}
