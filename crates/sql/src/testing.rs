//! Test-only overrides of the client timeout backstop.
//!
//! An override holds for the whole process. nextest runs each test in its own
//! process, so it reaches only the test that sets it.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// The overridden grace in milliseconds; `u64::MAX` keeps the built-in one.
static GRACE_MILLIS: AtomicU64 = AtomicU64::new(u64::MAX);

/// Sets the grace of every later query and kill in this process.
///
/// # Panics
///
/// Panics if `grace` does not fit in `u64::MAX - 1` milliseconds.
pub fn set_grace(grace: Duration) {
    let millis = u64::try_from(grace.as_millis())
        .ok()
        .filter(|millis| *millis < u64::MAX)
        .expect("a grace below u64::MAX milliseconds");
    GRACE_MILLIS.store(millis, Ordering::SeqCst);
}

/// The grace [`set_grace`] set, if any.
pub(crate) fn grace() -> Option<Duration> {
    match GRACE_MILLIS.load(Ordering::SeqCst) {
        u64::MAX => None,
        millis => Some(Duration::from_millis(millis)),
    }
}
