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
/// Attempts start [`ATTEMPT_DELAY`] apart, or at once when a running one
/// fails. Losers finish on their own and are dropped: their send hits a
/// closed channel. Every attempt gets the time left until `deadline`.
///
/// # Errors
///
/// `TimedOut` once `deadline` passes, the last attempt's error when every
/// attempt failed, `InvalidInput` for no addresses, or the error of a
/// thread that failed to spawn.
pub(crate) fn race<T, F>(addrs: &[SocketAddr], deadline: Option<Instant>, connect: F) -> io::Result<T>
where
    T: Send + 'static,
    F: Fn(SocketAddr, Option<Duration>) -> io::Result<T> + Copy + Send + 'static,
{
    let (tx, rx) = mpsc::channel::<io::Result<T>>();
    let mut queue = addrs.iter().copied();
    let mut pending = 0_usize;
    let mut last: Option<io::Error> = None;
    let mut next_start = Instant::now();

    loop {
        let now = Instant::now();
        if deadline.is_some_and(|end| now >= end) {
            return Err(io::ErrorKind::TimedOut.into());
        }
        if now >= next_start
            && let Some(addr) = queue.next()
        {
            let budget = deadline.map(|end| end.saturating_duration_since(now));
            let sender = tx.clone();
            std::thread::Builder::new()
                .name("ureq-eyeballs".to_owned())
                .spawn(move || {
                    let _ = sender.send(connect(addr, budget));
                })?;
            pending += 1;
            next_start = now + ATTEMPT_DELAY;
            continue;
        }
        let more = queue.len() > 0;
        if pending == 0 && !more {
            return Err(last.unwrap_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no address to connect to")));
        }
        let wake = [more.then_some(next_start), deadline].into_iter().flatten().min();
        let outcome = match wake {
            Some(wake) => match rx.recv_timeout(wake.saturating_duration_since(now)) {
                Ok(outcome) => outcome,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => unreachable!("the race holds a sender"),
            },
            None => rx.recv().expect("the race holds a sender"),
        };
        match outcome {
            Ok(stream) => return Ok(stream),
            Err(error) => {
                pending -= 1;
                last = Some(error);
                next_start = Instant::now();
            }
        }
    }
}
