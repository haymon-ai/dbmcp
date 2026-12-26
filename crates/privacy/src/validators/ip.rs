//! IP-address validator delegating to [`std::net::IpAddr::from_str`].

use std::net::IpAddr;
use std::str::FromStr;

use super::prelude::*;

/// CIDR suffixes (`/24`) and IPv6 zone identifiers (`%eth0`) are stripped first:
/// `from_str` rejects both.
pub(super) fn validate(candidate: &str) -> ValidationOutcome {
    let trimmed = candidate.split(['/', '%']).next().unwrap_or("");
    ValidationOutcome::from_bool(IpAddr::from_str(trimmed).is_ok())
}
