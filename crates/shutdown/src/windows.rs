//! Windows console event handlers.

use tracing::{info, warn};

/// Installs the console event handlers and returns a future resolving on the first.
///
/// It listens for Ctrl-C, Ctrl-Break,
/// a closing console window, logoff, and system shutdown; Windows ends the
/// process about 5 seconds after a close, logoff, or shutdown event. Once
/// the first event arrives, the same event again exits the process at once
/// with code 1, skipping the rest of the shutdown; a different one is ignored.
///
/// Call it before the server accepts a client, so a signal never takes the
/// OS default once a client can talk to the server.
///
/// # Panics
///
/// Panics if a handler cannot be installed, e.g. outside a Tokio runtime.
pub fn signal() -> impl Future<Output = ()> + Send + 'static {
    use tokio::signal::windows;

    let mut events = ConsoleEvents {
        ctrl_c: windows::ctrl_c().expect("failed to install Ctrl-C handler"),
        ctrl_break: windows::ctrl_break().expect("failed to install Ctrl-Break handler"),
        close: windows::ctrl_close().expect("failed to install console close handler"),
        logoff: windows::ctrl_logoff().expect("failed to install logoff handler"),
        shutdown: windows::ctrl_shutdown().expect("failed to install system shutdown handler"),
    };
    async move {
        let first = events.next().await;
        info!("{first} received, shutting down...");
        tokio::spawn(async move {
            loop {
                let next = events.next().await;
                if next == first {
                    warn!("{first} received again, exiting at once");
                    std::process::exit(1);
                }
                info!("{next} received during shutdown, ignored");
            }
        });
    }
}

/// The installed Windows console event handlers.
struct ConsoleEvents {
    ctrl_c: tokio::signal::windows::CtrlC,
    ctrl_break: tokio::signal::windows::CtrlBreak,
    close: tokio::signal::windows::CtrlClose,
    logoff: tokio::signal::windows::CtrlLogoff,
    shutdown: tokio::signal::windows::CtrlShutdown,
}

impl ConsoleEvents {
    /// Resolves on the next console event, naming it.
    async fn next(&mut self) -> &'static str {
        std::future::poll_fn(|cx| {
            use std::task::Poll;

            if self.ctrl_c.poll_recv(cx).is_ready() {
                Poll::Ready("Ctrl-C")
            } else if self.ctrl_break.poll_recv(cx).is_ready() {
                Poll::Ready("Ctrl-Break")
            } else if self.close.poll_recv(cx).is_ready() {
                Poll::Ready("console close")
            } else if self.logoff.poll_recv(cx).is_ready() {
                Poll::Ready("logoff")
            } else if self.shutdown.poll_recv(cx).is_ready() {
                Poll::Ready("system shutdown")
            } else {
                Poll::Pending
            }
        })
        .await
    }
}
