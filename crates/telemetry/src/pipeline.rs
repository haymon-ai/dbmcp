//! Meter provider wiring shared by every client: protobuf, delta, one reader.

use std::time::Duration;

use opentelemetry_http::HttpClient;
use opentelemetry_otlp::{ExporterBuildError, MetricExporter, Protocol, RetryPolicy, WithExportConfig, WithHttpConfig};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::metrics::{PeriodicReader, SdkMeterProvider, Temporality};

/// Exporter timeout; a hung export blocks every later one on the reader thread.
///
/// Below the shutdown bound. It is both ureq's per-request limit and the
/// exporter's retry deadline, so the one retry starts only inside it.
pub(crate) const EXPORT_TIMEOUT: Duration = Duration::from_millis(2500);

/// Largest request body; the exporter drops a larger one unsent and unretried.
pub(crate) const MAX_REQUEST: usize = 64 * 1024;

/// Builds a meter provider exporting through `client` every `interval`.
///
/// Sets endpoint, protocol, timeout, and temporality in code, not from
/// `OTEL_*`. The exporter still merges `OTEL_*` headers into each request,
/// so `client` must not forward request headers.
pub(crate) fn provider<C: HttpClient + 'static>(
    client: C,
    endpoint: &str,
    resource: Resource,
    interval: Duration,
    retry: RetryPolicy,
) -> Result<SdkMeterProvider, ExporterBuildError> {
    let exporter = MetricExporter::builder()
        .with_http()
        .with_http_client(client)
        .with_endpoint(endpoint)
        .with_protocol(Protocol::HttpBinary)
        .with_timeout(EXPORT_TIMEOUT)
        .with_retry_policy(retry)
        .with_max_request_body_size(MAX_REQUEST)
        .with_temporality(Temporality::Delta)
        .build()?;
    let reader = PeriodicReader::builder(exporter).with_interval(interval).build();
    Ok(SdkMeterProvider::builder()
        .with_resource(resource)
        .with_reader(reader)
        .build())
}
