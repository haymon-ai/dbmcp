//! Loopback ports for servers that tests start.

use std::net::{Ipv4Addr, TcpListener};

/// A loopback port that nothing listens on right now.
///
/// # Panics
///
/// When the system has no free port.
#[must_use]
pub fn free_port() -> u16 {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .and_then(|listener| listener.local_addr())
        .expect("reserve a free port")
        .port()
}

/// Whether nothing listens on the loopback `port`.
///
/// Binds instead of connecting: MySQL blocks a host after too many dropped connections.
#[must_use]
pub fn is_free(port: u16) -> bool {
    TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok()
}
