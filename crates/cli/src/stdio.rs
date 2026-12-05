//! Stdio transport.
//!
//! Runs the MCP server over stdin/stdout for use with Claude Desktop,
//! Cursor, and other MCP clients that communicate via stdio.

use dbmcp_server::{Server, ToolHandler};
use rmcp::ServiceExt;
use tracing::info;

use crate::error::ErrorKind;

/// Serves JSON-RPC over stdin/stdout until the client disconnects or `signal` resolves.
///
/// `signal` resolving during the handshake ends serving too.
///
/// # Errors
///
/// Returns an error if the stdio transport fails to initialize, or
/// [`ErrorKind::Task`] if the server task panics.
pub(crate) async fn serve<H: ToolHandler>(
    server: Server<H>,
    signal: impl Future<Output = ()>,
) -> Result<(), ErrorKind> {
    info!("Starting MCP server via stdio transport...");
    let mut signal = std::pin::pin!(signal);
    let transport = rmcp::transport::io::stdio();
    let running = tokio::select! {
        running = server.serve(transport) => running.map_err(|e| ErrorKind::Transport(Box::new(e)))?,
        () = &mut signal => return Ok(()),
    };

    // Exit on stdin EOF (client disconnect) or a shutdown signal. On a
    // signal the losing `waiting()` future drops, cancelling the
    // service via `RunningService`'s `Drop`.
    tokio::select! {
        res = running.waiting() => {
            res.map_err(ErrorKind::Task)?;
        }
        () = signal => {}
    }
    Ok(())
}
