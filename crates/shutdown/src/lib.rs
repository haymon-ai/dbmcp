//! Shutdown signal for a Tokio server; the same signal again exits at once.
//!
//! [`signal`] installs the handlers at once and returns a future that
//! resolves on the first shutdown signal. After that, the same signal again
//! ends the process at once; a different one is logged and ignored.
//!
//! | Platform | Signals | Same signal again |
//! |----------|---------|-------------------|
//! | Unix | `SIGINT`, `SIGTERM`, `SIGHUP`, each unless ignored at startup | exit `128 + signal` |
//! | Windows | Ctrl-C, Ctrl-Break, console close, logoff, system shutdown | exit `1` |

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
pub use unix::signal;
#[cfg(windows)]
pub use windows::signal;
