//! Resolved telemetry settings.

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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_endpoint_is_telemetry_haymon_ai() {
        assert_eq!(Config::DEFAULT_ENDPOINT, "https://telemetry.haymon.ai");
    }
}
