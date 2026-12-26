//! `Host` allowlist parsing and matching.
//!
//! [`AllowedHosts`] mirrors the private rules rmcp applies in its Streamable
//! HTTP `Host` validator (rmcp 3.17), so routes beside `/mcp` read the
//! configured `allowed_hosts` list the same way. Re-check these rules when
//! upgrading rmcp: `extension_routes_and_rmcp_agree_on_hosts` in the app's
//! HTTP tests fails when the two drift apart.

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
    Some(Authority::try_from(entry).map_or_else(
        |_| Host {
            name: normalize(entry),
            port: None,
        },
        |authority| Host::from(&authority),
    ))
}

/// Trims `[` and then `]`, as rmcp does: `localhost[]` keeps its `[`.
fn normalize(host: &str) -> String {
    host.trim_matches('[').trim_matches(']').to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Matching semantics are covered against rmcp by the app's
    // `extension_routes_and_rmcp_agree_on_hosts`; this covers only the
    // input that table cannot express.

    #[test]
    fn empty_allowlist_rejects_everything() {
        assert!(!AllowedHosts::new(&[]).allows(&Authority::from_static("localhost")));
    }
}
