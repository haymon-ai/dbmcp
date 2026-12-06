//! Unix signal handlers: `SIGINT`, `SIGTERM`, and `SIGHUP`.

use tracing::{info, warn};

/// Installs the shutdown signal handlers and returns a future resolving on the first.
///
/// Listens for `SIGINT`, `SIGTERM`, and `SIGHUP`, each unless ignored at
/// startup (e.g. under `nohup`). Once the first signal arrives, the same
/// signal again exits the process at once with `128 + signal`, skipping the
/// rest of the shutdown; a different signal is ignored. Dropping the future
/// before the first signal restores each signal's previous action.
///
/// # Panics
///
/// Panics if a handler cannot be installed, e.g. outside a Tokio runtime.
pub fn signal() -> impl Future<Output = ()> + Send + 'static {
    use tokio::signal::unix::SignalKind;

    let mut listeners: Vec<Listener> = [
        (SignalKind::interrupt(), "SIGINT"),
        (SignalKind::terminate(), "SIGTERM"),
        (SignalKind::hangup(), "SIGHUP"),
    ]
    .into_iter()
    .filter_map(|(kind, name)| Listener::install(kind, name))
    .collect();
    async move {
        let first = next_signal(&mut listeners).await;
        let (name, number) = (first.name, first.number);
        info!("{name} received, shutting down...");
        tokio::spawn(async move {
            loop {
                let next = next_signal(&mut listeners).await;
                if next.number == number {
                    warn!("{name} received again, exiting at once");
                    std::process::exit(128 + number);
                }
                info!("{} received during shutdown, ignored", next.name);
            }
        });
    }
}

/// One installed Unix signal handler; dropping it restores the previous action.
struct Listener {
    signal: tokio::signal::unix::Signal,
    name: &'static str,
    number: i32,
    previous: libc::sigaction,
}

impl Listener {
    /// Installs a handler for `kind`, unless `kind` was ignored at startup.
    fn install(kind: tokio::signal::unix::SignalKind, name: &'static str) -> Option<Self> {
        let number = kind.as_raw_value();
        // Read before installing the handler, which would replace it.
        let previous = sigaction(number, None);
        if previous.sa_sigaction == libc::SIG_IGN {
            return None;
        }
        let signal = tokio::signal::unix::signal(kind)
            .unwrap_or_else(|error| panic!("failed to install {name} handler: {error}"));
        Some(Self {
            signal,
            name,
            number,
            previous,
        })
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        sigaction(self.number, Some(&self.previous));
    }
}

/// Resolves on the next signal any of `listeners` receives; never without one.
async fn next_signal(listeners: &mut [Listener]) -> &Listener {
    let index = std::future::poll_fn(|cx| {
        listeners
            .iter_mut()
            .position(|listener| listener.signal.poll_recv(cx).is_ready())
            .map_or(std::task::Poll::Pending, std::task::Poll::Ready)
    })
    .await;
    &listeners[index]
}

/// Returns `signal`'s action, first replacing it with `new` if given.
#[allow(unsafe_code, reason = "reads and sets the action with `sigaction`; see SAFETY")]
fn sigaction(signal: libc::c_int, new: Option<&libc::sigaction>) -> libc::sigaction {
    let new = new.map_or(std::ptr::null(), std::ptr::from_ref);
    let mut old = std::mem::MaybeUninit::<libc::sigaction>::zeroed();
    // SAFETY: `sigaction` reads `new` only if it is not null, and writes the
    // previous action into `old`, which is valid for writes. Should the call
    // fail, `old` stays all zeroes, a valid `sigaction` reading `SIG_DFL`.
    unsafe {
        libc::sigaction(signal, new, old.as_mut_ptr());
        old.assume_init()
    }
}
