//! Test-only override of the client timeout backstop grace, for the whole process.

use std::sync::OnceLock;
use std::time::Duration;

static GRACE: OnceLock<Duration> = OnceLock::new();

/// Sets the grace of every later query and kill in this process; the first call wins.
pub fn set_grace(grace: Duration) {
    let _ = GRACE.set(grace);
}

pub(crate) fn grace() -> Option<Duration> {
    GRACE.get().copied()
}
