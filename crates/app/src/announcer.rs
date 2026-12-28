//! [`Announcer`]: how an extension says that its guard changed its mind.

use std::convert::Infallible;
use std::time::Duration;

use dbmcp_mcp::Server;
use tokio::sync::watch;

/// The least time between two announcements.
const PAUSE: Duration = Duration::from_secs(1);

/// Tells clients that an extension's [`guard`](crate::Extension::guard) now answers differently.
///
/// Keep it past [`init`](crate::Extension::init): without a watched `hotreload`,
/// `tools.listChanged` is advertised only while a guarding extension holds one.
#[derive(Clone, Debug)]
pub struct Announcer(watch::Sender<()>);

impl Announcer {
    pub(crate) fn new() -> (Self, watch::Receiver<()>) {
        let (sender, changes) = watch::channel(());
        (Self(sender), changes)
    }

    /// Asks the guards again and tells each listening client whose tools changed.
    ///
    /// Never blocks, works before the server serves, and merges calls within a second.
    /// HTTP clients without a `subscriptions/listen` stream see the change at their next `tools/list`.
    pub fn tools_changed(&self) {
        self.0.send_replace(());
    }
}

/// Passes `changes` on to `server`, at most once per [`PAUSE`].
pub(crate) async fn forward(mut changes: watch::Receiver<()>, server: Server) -> Infallible {
    while changes.changed().await.is_ok() {
        server.tool_list_changed();
        tokio::time::sleep(PAUSE).await;
    }
    std::future::pending().await
}
