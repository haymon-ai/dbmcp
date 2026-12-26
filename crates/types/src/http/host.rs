//! `Host` allowlist parsing and matching.
//!
//! [`AllowedHosts`] mirrors rmcp's private `Host` validator (rmcp 3.17), so
//! routes beside `/mcp` read `allowed_hosts` the same way. The app's
//! `extension_routes_and_rmcp_agree_on_hosts` test fails when the two drift.

use ::http::uri::Authority;

/// Parsed allowlist of request hosts.
#[derive(Debug)]
pub struct AllowedHosts(Vec<Host>);

impl AllowedHosts {
    /// Parses each entry: a host name or address, with or without a port.
    #[must_use]
    pub fn new(entries: &[String]) -> Self {
        Self(entries.iter().filter_map(|entry| parse_entry(entry)).collect())
    }

    /// Returns `true` when the request's authority matches any allowlist entry.
    ///
    /// An entry without a port matches any port. An empty list matches nothing.
    #[must_use]
    pub fn allows(&self, authority: &Authority) -> bool {
        let host = Host::from(authority);
        self.0
            .iter()
            .any(|allowed| allowed.name == host.name && (allowed.port.is_none() || allowed.port == host.port))
    }
}

/// Lowercase host without IPv6 brackets, and its explicit port.
#[derive(Debug)]
struct Host {
    name: String,
    port: Option<u16>,
}

impl From<&Authority> for Host {
    fn from(authority: &Authority) -> Self {
        Self {
            name: normalize(authority.host()),
            port: authority.port_u16(),
        }
    }
}

/// Parses an allowlist entry; a bare IPv6 address is no authority, so it is taken whole.
fn parse_entry(entry: &str) -> Option<Host> {
    let entry = entry.trim();
    if entry.is_empty() {
        return None;
    }
    Some(match Authority::try_from(entry) {
        Ok(authority) => Host::from(&authority),
        Err(_) => Host {
            name: normalize(entry),
            port: None,
        },
    })
}

/// Trims `[` and then `]`, as rmcp does: `localhost[]` keeps its `[`.
pub(super) fn normalize(host: &str) -> String {
    host.trim_matches('[').trim_matches(']').to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Unlike rmcp, which then allows every host; the config loader refuses an empty list.
    #[test]
    fn empty_allowlist_rejects_everything() {
        assert!(!AllowedHosts::new(&[]).allows(&Authority::from_static("localhost")));
    }
}
