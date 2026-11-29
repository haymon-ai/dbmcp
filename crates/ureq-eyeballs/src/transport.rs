//! A plain TCP transport: ureq does not export its own.

use std::io::{self, Read as _, Write as _};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ureq::unversioned::transport::{Buffers, LazyBuffers, NextTimeout, Transport};

/// The TCP [`Transport`] that [`Eyeballs`](crate::Eyeballs) produces.
///
/// Applies ureq's read and write timeouts, setting each only when it
/// changes; `is_open` lets ureq's pool reuse a socket the server kept open.
#[derive(Debug)]
pub struct TcpTransport {
    /// Shared with the handle `Agent::shutdown` uses.
    stream: Arc<TcpStream>,
    buffers: LazyBuffers,
    read_timeout: Option<Duration>,
    write_timeout: Option<Duration>,
}

impl TcpTransport {
    pub(crate) const fn new(stream: Arc<TcpStream>, buffers: LazyBuffers) -> Self {
        Self {
            stream,
            buffers,
            read_timeout: None,
            write_timeout: None,
        }
    }
}

/// A socket timeout is `WouldBlock` on Unix and `TimedOut` on Windows.
fn io_error(error: io::Error, timeout: NextTimeout) -> ureq::Error {
    match error.kind() {
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => ureq::Error::Timeout(timeout.reason),
        _ => ureq::Error::Io(error),
    }
}

/// Sets a socket timeout through `set` unless `current` already holds it.
pub(crate) fn update(
    current: &mut Option<Duration>,
    wanted: Option<Duration>,
    set: impl FnOnce(Option<Duration>) -> io::Result<()>,
) -> io::Result<()> {
    if *current == wanted {
        return Ok(());
    }
    match set(wanted) {
        Ok(()) => *current = wanted,
        // macOS refuses the change once the peer closed with request data
        // unread, though the reply may still be readable (as in ureq).
        Err(error) if cfg!(target_os = "macos") && error.kind() == io::ErrorKind::InvalidInput => {}
        Err(error) => return Err(error),
    }
    Ok(())
}

impl Transport for TcpTransport {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        let timeout = timeout.for_write();
        if timeout.after.is_zero() {
            return Err(ureq::Error::Timeout(timeout.reason));
        }
        let stream = &*self.stream;
        update(&mut self.write_timeout, timeout.not_zero().map(|after| *after), |t| {
            stream.set_write_timeout(t)
        })?;
        let output = &self.buffers.output()[..amount];
        (&*self.stream)
            .write_all(output)
            .map_err(|error| io_error(error, timeout))
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        let timeout = timeout.for_read();
        if timeout.after.is_zero() {
            return Err(ureq::Error::Timeout(timeout.reason));
        }
        let limit = timeout.not_zero().map(|after| *after);
        let stream = &*self.stream;
        update(&mut self.read_timeout, limit, |t| stream.set_read_timeout(t))?;
        let started = Instant::now();
        let input = self.buffers.input_append_buf();
        let amount = loop {
            match (&*self.stream).read(input) {
                // A signal: retry with the time left (as ureq); without a
                // limit, the interruption is the caller's to see.
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                    let Some(limit) = limit else {
                        return Err(ureq::Error::Io(error));
                    };
                    let left = limit.saturating_sub(started.elapsed());
                    if left.is_zero() {
                        return Err(ureq::Error::Timeout(timeout.reason));
                    }
                    update(&mut self.read_timeout, Some(left), |t| stream.set_read_timeout(t))?;
                }
                result => break result.map_err(|error| io_error(error, timeout))?,
            }
        };
        self.buffers.input_appended(amount);
        Ok(amount > 0)
    }
    fn is_open(&mut self) -> bool {
        // Reusable when a non-blocking read would block: nothing sent, not closed.
        let stream = &*self.stream;
        if stream.set_nonblocking(true).is_err() {
            return false;
        }
        let mut byte = [0_u8];
        let open = matches!((&*stream).read(&mut byte), Err(error) if error.kind() == io::ErrorKind::WouldBlock);
        stream.set_nonblocking(false).is_ok() && open
    }
}
