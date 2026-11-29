//! The connector step: races the resolved addresses, wraps the winner.

use std::io;
use std::net::{SocketAddr, TcpStream};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use ureq::unversioned::transport::{ConnectionDetails, Connector, Either, LazyBuffers, ShutdownHandle, Transport};

use crate::race::{ATTEMPT_DELAY, interleave, race};
use crate::transport::TcpTransport;

/// TCP step for a ureq connector chain; replaces ureq's `TcpConnector`.
///
/// Passes a transport from an earlier step (a SOCKS connection) through.
/// Otherwise connects with Happy Eyeballs within the connect timeout and
/// registers the socket for `Agent::shutdown`.
#[derive(Debug, Default)]
pub struct Eyeballs;

impl<In: Transport> Connector<In> for Eyeballs {
    type Out = Either<In, TcpTransport>;

    fn connect(&self, details: &ConnectionDetails, chained: Option<In>) -> Result<Option<Self::Out>, ureq::Error> {
        if let Some(transport) = chained {
            return Ok(Some(Either::A(transport)));
        }
        if details.timeout.after.is_zero() {
            return Err(ureq::Error::Timeout(details.timeout.reason));
        }
        let deadline = details.timeout.not_zero().map(|after| Instant::now() + *after);
        let stream = race(&interleave(&details.addrs), deadline, ATTEMPT_DELAY, connect_tcp).map_err(|error| {
            if error.kind() == io::ErrorKind::TimedOut {
                ureq::Error::Timeout(details.timeout.reason)
            } else {
                ureq::Error::Io(error)
            }
        })?;
        if details.config.no_delay() {
            stream.set_nodelay(true)?;
        }
        let stream = Arc::new(stream);
        (details.register_shutdown)(Arc::downgrade(&stream) as Weak<dyn ShutdownHandle>)?;
        let buffers = LazyBuffers::new(details.config.input_buffer_size(), details.config.output_buffer_size());
        Ok(Some(Either::B(TcpTransport::new(stream, buffers))))
    }
}

/// One blocking connect, bounded by `budget` when set.
pub(crate) fn connect_tcp(addr: SocketAddr, budget: Option<Duration>) -> io::Result<TcpStream> {
    tracing::trace!(%addr, ?budget, "eyeballs: connect attempt");
    let result = match budget {
        Some(budget) => TcpStream::connect_timeout(&addr, budget),
        None => TcpStream::connect(addr),
    };
    tracing::trace!(%addr, ok = result.is_ok(), "eyeballs: attempt done");
    result
}
