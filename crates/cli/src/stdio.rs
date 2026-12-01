//! Stdio transport.
//!
//! Runs the MCP server over stdin/stdout for use with Claude Desktop,
//! Cursor, and other MCP clients that communicate via stdio.

use dbmcp_server::Server;
use rmcp::ServiceExt;
use tracing::{error, info};

use crate::error::ErrorKind;
use crate::server::shutdown_signal;

/// Serves JSON-RPC over stdin/stdout until the client disconnects or a signal arrives.
///
/// The signal handlers are installed before the handshake; a signal
/// during the handshake ends serving too.
///
/// # Errors
///
/// Returns an error if the stdio transport fails to initialize.
pub(crate) async fn serve(server: Server) -> Result<(), ErrorKind> {
    info!("Starting MCP server via stdio transport...");
    // Installed before the handshake, so a signal never takes the OS default.
    let mut signal = std::pin::pin!(shutdown_signal());
    let transport = rmcp::transport::io::stdio();
    let running = tokio::select! {
        running = server.serve(transport) => running?,
        () = &mut signal => return Ok(()),
    };

    // Exit on stdin EOF (client disconnect) or a shutdown signal. On a
    // signal the losing `waiting()` future drops, cancelling the
    // service via `RunningService`'s `Drop`.
    tokio::select! {
        res = running.waiting() => {
            if let Err(join_error) = res {
                error!("stdio server task terminated abnormally: {join_error}");
            }
        }
        () = signal => {}
    }
    Ok(())
}
