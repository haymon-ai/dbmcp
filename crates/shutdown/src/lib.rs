//! Shutdown signal for a Tokio server; the same signal again exits at once.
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
