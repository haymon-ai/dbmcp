//! Resolved telemetry settings.

use secrecy::SecretString;

use super::{Channel, Destination, Sink};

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
/// Present on [`crate::Config`] only when telemetry resolved on.
#[derive(Clone, Debug)]
pub struct Config {
    /// What the pipeline does with each request.
    pub sink: Sink,
    /// The collector requests go to.
    pub destination: Destination,
    /// How this binary was installed.
    pub channel: Channel,
}

impl Config {
    /// Base URL of the default collector, used when `telemetry.endpoint` is unset.
    pub const DEFAULT_ENDPOINT: &str = "https://telemetry.haymon.ai";

    /// Full metrics URL of [`Self::DEFAULT_ENDPOINT`], where [`Destination::Default`] sends.
    pub const DEFAULT_METRICS: &str = "https://telemetry.haymon.ai/v1/metrics";

    /// The secret settings in a fixed order: own header values by key.
    ///
    /// [`Debug`] hides them, so a change check hashes them beside it.
    pub fn secrets(&self) -> impl Iterator<Item = Option<&SecretString>> {
        // No `..`: a new field must be sorted here as secret or not.
        let Self {
            sink: _,
            destination,
            channel: _,
        } = self;
        let headers = match destination {
            Destination::Default => None,
            Destination::Own {
                endpoint: _,
                headers,
                ssl_ca: _,
                resource_attributes: _,
            } => Some(headers),
        };
        headers.into_iter().flat_map(|headers| headers.values().map(Some))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use secrecy::ExposeSecret;

    use super::*;

    fn config(destination: Destination) -> Config {
        Config {
            sink: Sink::Otlp,
            destination,
            channel: Channel::Direct,
        }
    }

    fn exposed(config: &Config) -> Vec<Option<&str>> {
        config
            .secrets()
            .map(|secret| secret.map(ExposeSecret::expose_secret))
            .collect()
    }

    #[test]
    fn own_header_values_are_secrets_in_key_order() {
        let own = config(Destination::Own {
            endpoint: "https://collector.example/v1/metrics".into(),
            headers: BTreeMap::from([("x-b".into(), "two".into()), ("x-a".into(), "one".into())]),
            ssl_ca: None,
            resource_attributes: BTreeMap::new(),
        });
        assert_eq!(exposed(&own), [Some("one"), Some("two")]);
    }

    #[test]
    fn the_default_collector_has_no_secrets() {
        assert_eq!(exposed(&config(Destination::Default)), []);
    }

    #[test]
    fn default_endpoint_is_telemetry_haymon_ai() {
        assert_eq!(Config::DEFAULT_ENDPOINT, "https://telemetry.haymon.ai");
    }
}
