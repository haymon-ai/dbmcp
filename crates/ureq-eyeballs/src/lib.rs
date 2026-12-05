//! Happy Eyeballs (RFC 8305) TCP connector for ureq.
//!
//! ureq tries a host's resolved addresses one after another, giving the
//! first the largest share of the connect budget. On a host whose IPv6 is
//! advertised but broken, the IPv6 attempt hangs and IPv4 starts too late.
//!
//! [`Eyeballs`] replaces ureq's TCP step in a connector chain. It orders the
//! addresses so families alternate (§4), starts the next attempt
//! [`ATTEMPT_DELAY`] after the previous one or at once when one fails (§5),
//! and keeps the first socket that connects. Every attempt is bounded by the
//! request's connect timeout. Proxy and TLS steps stay ureq's own.
//!
//! ```
//! use ureq::unversioned::resolver::DefaultResolver;
//! use ureq::unversioned::transport::{ConnectProxyConnector, Connector as _};
//! use ureq_eyeballs::Eyeballs;
//!
//! let connector = ().chain(ConnectProxyConnector::default()).chain(Eyeballs::default());
//! let config = ureq::Agent::config_builder().build();
//! let agent = ureq::Agent::with_parts(config, connector, DefaultResolver::default());
//! # drop(agent);
//! ```
//!
//! Add TLS (`RustlsConnector`) after [`Eyeballs`] and SOCKS
//! (`SocksConnector`) before it, as in ureq's `DefaultConnector`. A SOCKS
//! connection passes through [`Eyeballs`] untouched.
//!
//! Built on `ureq::unversioned`, which may break in minor releases; the
//! workspace therefore pins `ureq` with `~`.

mod connector;
mod race;
mod transport;

pub use connector::Eyeballs;
pub use race::ATTEMPT_DELAY;
pub use transport::TcpTransport;

#[cfg(test)]
mod tests;
