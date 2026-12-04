//! Shared helpers for approval tests.
//!
//! Provides duplex transport setup and client lifecycle management
//! used by tool schema snapshot tests.

use dbmcp_server::{Server, ToolHandler};
use rmcp::service::{ClientLifecycleMode, ClientServiceExt, Peer, RunningService, ServiceExt};

/// Connects a [`Server`] over a duplex transport, runs a closure, then cleans up.
///
/// Handles the full client lifecycle: duplex creation, server spawn, closure
/// execution, client cancellation, and server join.
pub async fn run_with_client<H, F, Fut>(server: Server<H>, f: F)
where
    H: ToolHandler,
    F: FnOnce(Peer<rmcp::RoleClient>) -> Fut,
    Fut: Future<Output = ()>,
{
    run_with_client_lifecycle(server, ClientLifecycleMode::Initialize, f).await;
}

/// Like [`run_with_client`], but the client uses the given lifecycle mode.
pub async fn run_with_client_lifecycle<H, F, Fut>(server: Server<H>, lifecycle: ClientLifecycleMode, f: F)
where
    H: ToolHandler,
    F: FnOnce(Peer<rmcp::RoleClient>) -> Fut,
    Fut: Future<Output = ()>,
{
    let (server_transport, client_transport) = tokio::io::duplex(4096);

    let server_handle = tokio::spawn(async move {
        let running = server.serve(server_transport).await.expect("server serve failed");
        running.waiting().await.ok();
    });

    let client: RunningService<rmcp::RoleClient, ()> =
        ().serve_with_lifecycle(client_transport, lifecycle)
            .await
            .expect("client serve failed");

    f(client.peer().clone()).await;

    client.cancel().await.expect("client cancel failed");
    server_handle.await.expect("server task failed");
}
