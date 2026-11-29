//! Validation rules for the `telemetry` endpoint, headers, and resource attributes.
//!
//! The loader runs them in every telemetry mode, so a bad value fails
//! startup even while telemetry is off or the endpoint is the default.

use std::collections::BTreeMap;

use http::{HeaderName, HeaderValue};
use url::Url;

use dbmcp_types::telemetry::CLIENT_HEADERS;

use crate::env;
use crate::error::{ConfigError, Diagnostic, into_result};

/// Resource attribute key prefix dbmcp owns.
const RESERVED_ATTRIBUTE_PREFIX: &str = "dbmcp.";

/// Turns the `telemetry.endpoint` base URL into the OTLP metrics URL.
///
/// Strips one trailing `/` from the path, appends `/v1/metrics`, and keeps
/// the query.
///
/// # Errors
///
/// Returns a value-free error when `base` is not an absolute `http` or
/// `https` URL with a host, carries a user name or password, or its path
/// already ends in `/v1/metrics`.
pub(crate) fn metrics_url(base: &str) -> Result<String, ConfigError> {
    let mut url = Url::parse(base).map_err(|_| ConfigError::TelemetryEndpointNotHttp)?;
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
        return Err(ConfigError::TelemetryEndpointNotHttp);
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(ConfigError::TelemetryEndpointUserinfo);
    }
    let path = url.path();
    let path = path.strip_suffix('/').unwrap_or(path);
    if path.ends_with("/v1/metrics") {
        return Err(ConfigError::TelemetryEndpointSignalPath);
    }
    let path = format!("{path}/v1/metrics");
    url.set_path(&path);
    Ok(url.into())
}

/// Validates the `telemetry.headers` and `telemetry.resource_attributes` maps.
///
/// Rules enforced:
/// - No header name is one the client owns ([`CLIENT_HEADERS`], any case).
/// - Every header name and value is valid HTTP, and no name repeats in
///   another case.
/// - No resource attribute key starts with `dbmcp.`.
///
/// Diagnostics name reserved header names only, never a value.
///
/// # Errors
///
/// Returns one [`Diagnostic`] per reserved header, one for any invalid or
/// repeated header, and one for any `dbmcp.` key.
pub(crate) fn telemetry(
    headers: &BTreeMap<String, String>,
    resource_attributes: &BTreeMap<String, String>,
) -> Result<(), Vec<Diagnostic>> {
    let mut errors: Vec<Diagnostic> = CLIENT_HEADERS
        .iter()
        .filter(|reserved| headers.keys().any(|name| name.eq_ignore_ascii_case(reserved)))
        .map(|reserved| {
            Diagnostic::new(ConfigError::ReservedTelemetryHeader(reserved)).involving(&[env::TELEMETRY_HEADERS])
        })
        .collect();
    let mut seen = std::collections::BTreeSet::new();
    if headers.iter().any(|(name, value)| {
        HeaderName::from_bytes(name.as_bytes()).is_err()
            || HeaderValue::from_str(value).is_err()
            || !seen.insert(name.to_ascii_lowercase())
    }) {
        errors.push(Diagnostic::new(ConfigError::InvalidTelemetryHeader).involving(&[env::TELEMETRY_HEADERS]));
    }
    if resource_attributes
        .keys()
        .any(|key| key.starts_with(RESERVED_ATTRIBUTE_PREFIX))
    {
        errors.push(
            Diagnostic::new(ConfigError::ReservedTelemetryAttribute).involving(&[env::TELEMETRY_RESOURCE_ATTRIBUTES]),
        );
    }
    into_result(errors)
}
