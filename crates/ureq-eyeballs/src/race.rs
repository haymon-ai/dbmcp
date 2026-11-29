//! Address ordering (RFC 8305 §4) and the staggered race (§5).

use std::io;
use std::net::SocketAddr;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

/// Wait before the next connection attempt starts: RFC 8305 §5's 250 ms.
pub const ATTEMPT_DELAY: Duration = Duration::from_millis(250);

/// Leads with the first address's family, then alternates families.
///
/// RFC 8305 §4 with a First Address Family Count of 1; order within a
/// family is kept.
pub(crate) fn interleave(addrs: &[SocketAddr]) -> Vec<SocketAddr> {
    let Some(first) = addrs.first() else {
        return Vec::new();
    };
    let (lead, other): (Vec<SocketAddr>, Vec<SocketAddr>) =
        addrs.iter().partition(|addr| addr.is_ipv6() == first.is_ipv6());
    let mut lead = lead.into_iter();
    let mut other = other.into_iter();
    let mut order = Vec::with_capacity(addrs.len());
    loop {
        match (lead.next(), other.next()) {
            (None, None) => return order,
            (a, b) => order.extend(a.into_iter().chain(b)),
        }
    }
}

/// Runs `connect` per address on its own thread; the first success wins.
///
/// Attempts start `delay` apart, or at once when a running one fails.
/// Losers finish on their own and are dropped: their send hits a closed
/// channel. Every attempt gets the time left until `deadline`.
///
/// # Errors
///
/// `TimedOut` once `deadline` passes, the last attempt's error when every
/// attempt failed, `InvalidInput` for no addresses, or the error of a
/// thread that failed to spawn.
pub(crate) fn race<T, F>(addrs: &[SocketAddr], deadline: Option<Instant>, delay: Duration, connect: F) -> io::Result<T>
where
    T: Send + 'static,
    F: Fn(SocketAddr, Option<Duration>) -> io::Result<T> + Copy + Send + 'static,
{
    let left = || deadline.map(|end| end.saturating_duration_since(Instant::now()));
    let (tx, rx) = mpsc::channel::<io::Result<T>>();
    let mut pending = 0_usize;
    let mut last: Option<io::Error> = None;

    for &addr in addrs {
        let budget = left();
        if budget == Some(Duration::ZERO) {
            break;
        }
        let sender = tx.clone();
        std::thread::Builder::new()
            .name("ureq-eyeballs".to_owned())
            .spawn(move || {
                let _ = sender.send(connect(addr, budget));
            })?;
        pending += 1;

        // Wait out the delay, never past the deadline.
        let wait = budget.map_or(delay, |budget| budget.min(delay));
        match rx.recv_timeout(wait) {
            Ok(Ok(stream)) => return Ok(stream),
            Ok(Err(error)) => {
                pending -= 1;
                last = Some(error);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => unreachable!("the race holds a sender"),
        }
    }
    drop(tx);

    while pending > 0 {
        let outcome = match left() {
            Some(left) => rx
                .recv_timeout(left)
                .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?,
            None => rx.recv().map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?,
        };
        match outcome {
            Ok(stream) => return Ok(stream),
            Err(error) => {
                pending -= 1;
                last = Some(error);
            }
        }
    }
    if left() == Some(Duration::ZERO) {
        return Err(io::ErrorKind::TimedOut.into());
    }
    Err(last.unwrap_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no address to connect to")))
}
