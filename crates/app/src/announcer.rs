//! [`Announcer`]: how an extension says that its guard changed its mind.

use std::convert::Infallible;
use std::time::Duration;

use dbmcp_mcp::Server;
use tokio::sync::watch;

/// The least time between two rounds of asking the guards for every listening client.
const PAUSE: Duration = Duration::from_secs(1);

/// Tells clients that an extension's [`guard`](crate::Extension::guard) now answers differently.
///
/// Keep it past [`init`](crate::Extension::init): a server whose `hotreload` watches
/// nothing advertises `tools.listChanged` only if an extension guards calls and
/// one still holds an announcer when the server starts.
#[derive(Clone, Debug)]
pub struct Announcer(watch::Sender<()>);

impl Announcer {
    pub(crate) fn new() -> (Self, watch::Receiver<()>) {
        let (sender, changes) = watch::channel(());
        (Self(sender), changes)
    }

    /// Has the guards asked again, and tells each listening client whose tools changed.
    ///
    /// Call it once the guard gives its new answers. It never blocks, works
    /// before the server serves, and may be called often: calls close together
    /// are answered as one, up to a second later.
    ///
    /// Stdio clients and HTTP clients with an open `subscriptions/listen` stream
    /// are told. Other HTTP clients never are: they see the change at their next
    /// `tools/list`. Until a client lists again it may show an outdated list, but
    /// the guards decide every call.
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
