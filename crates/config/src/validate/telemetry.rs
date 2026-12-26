//! Validation rules for the `telemetry` endpoint, headers, and resource attributes.
//!
//! The loader runs them in every telemetry mode, so a bad value fails
//! startup even while telemetry is off or the endpoint is the default.

use std::collections::BTreeMap;

use http::{HeaderName, HeaderValue};
use url::Url;

use dbmcp_types::telemetry::CLIENT_HEADERS;

use crate::error::{ConfigError, Diagnostic, into_result};
use crate::registry;

const RESERVED_ATTRIBUTE_PREFIX: &str = "dbmcp.";

/// Turns the `telemetry.endpoint` base URL into the OTLP metrics URL.
///
/// Strips one trailing `/` from the path, appends `/v1/metrics`, and keeps
/// the query. Errors are value-free.
pub(crate) fn metrics_url(base: &str) -> Result<String, ConfigError> {
    let mut url = Url::parse(base).map_err(|_| ConfigError::TelemetryEndpointNotHttp)?;
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
        return Err(ConfigError::TelemetryEndpointNotHttp);
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(ConfigError::TelemetryEndpointUserinfo);
    }
    let path = url.path().trim_suffix('/');
    if path.ends_with("/v1/metrics") {
        return Err(ConfigError::TelemetryEndpointSignalPath);
    }
    let path = format!("{path}/v1/metrics");
    url.set_path(&path);
    Ok(url.into())
}

/// Validates the `telemetry.headers` and `telemetry.resource_attributes` maps.
///
/// Diagnostics name reserved header names only, never a value.
pub(crate) fn telemetry(
    headers: &BTreeMap<String, String>,
    resource_attributes: &BTreeMap<String, String>,
) -> Result<(), Vec<Diagnostic>> {
    let mut errors: Vec<Diagnostic> = CLIENT_HEADERS
        .iter()
        .filter(|reserved| headers.keys().any(|name| name.eq_ignore_ascii_case(reserved)))
        .map(|reserved| {
            Diagnostic::new(ConfigError::ReservedTelemetryHeader(reserved)).involving(&[registry::TELEMETRY_HEADERS])
        })
        .collect();
    let mut seen = std::collections::BTreeSet::new();
    if headers.iter().any(|(name, value)| {
        HeaderName::from_bytes(name.as_bytes()).is_err()
            || HeaderValue::from_str(value).is_err()
            || !seen.insert(name.to_ascii_lowercase())
    }) {
        errors.push(Diagnostic::new(ConfigError::InvalidTelemetryHeader).involving(&[registry::TELEMETRY_HEADERS]));
    }
    if resource_attributes
        .keys()
        .any(|key| key.starts_with(RESERVED_ATTRIBUTE_PREFIX))
    {
        errors.push(
            Diagnostic::new(ConfigError::ReservedTelemetryAttribute)
                .involving(&[registry::TELEMETRY_RESOURCE_ATTRIBUTES]),
        );
    }
    into_result(errors)
}
