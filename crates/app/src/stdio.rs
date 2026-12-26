//! Stdio transport.

use rmcp::{ServerHandler, ServiceExt};
use tracing::info;

use crate::error::ErrorKind;

/// Serves until the client disconnects or `signal` resolves, during the handshake too.
pub(crate) async fn serve<H: ServerHandler>(server: H, signal: impl Future<Output = ()>) -> Result<(), ErrorKind> {
    info!("Starting MCP server via stdio transport...");
    let mut signal = std::pin::pin!(signal);
    let transport = rmcp::transport::io::stdio();
    let running = tokio::select! {
        running = server.serve(transport) => running.map_err(|e| ErrorKind::Transport(Box::new(e)))?,
        () = &mut signal => return Ok(()),
    };

    // On a signal the losing `waiting()` future drops, cancelling the
    // service via `RunningService`'s `Drop`.
    tokio::select! {
        res = running.waiting() => {
            res.map_err(|_| ErrorKind::Task)?;
        }
        () = signal => {}
    }
    Ok(())
}
