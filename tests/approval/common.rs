//! Shared helpers for approval tests.
//!
//! Provides duplex transport setup and client lifecycle management
//! used by tool schema snapshot tests.

use dbmcp_mcp::{Features, Mount, Server};
use dbmcp_policy::Privacy;
use dbmcp_source::{Mode, Timeout};
use dbmcp_sqlite::SqliteSource;
use dbmcp_types::{Source, database};
use rmcp::model::Implementation;
use rmcp::service::{ClientLifecycleMode, ClientServiceExt, Peer, RunningService, ServiceExt};
use std::sync::Arc;

/// Serves `source` under the default id with this package's Cargo metadata.
pub fn new_server<S: Features>(source: S) -> Server {
    serve_mounts(vec![Mount::new(Source::DEFAULT_ID, source)])
}

/// Serves `mounts`, in order, with this package's Cargo metadata.
pub fn serve_mounts(mounts: Vec<Mount>) -> Server {
    let info = Implementation::new(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"))
        .with_description(env!("CARGO_PKG_DESCRIPTION"))
        .with_website_url(env!("CARGO_PKG_HOMEPAGE"));
    Server::new(info, (), mounts)
}

/// A read-write in-memory `SQLite` source `local`, without privacy.
#[allow(dead_code, reason = "used by the server backends only")]
pub fn sqlite_local() -> Mount {
    let config = database::Config {
        backend: database::Backend::Sqlite,
        name: Some(":memory:".into()),
        readonly: false,
        ..database::Config::default()
    };
    let mode = Mode {
        readonly: false,
        pinned: true,
        rules: false,
        masking: false,
        timeout: Timeout::offered(config.query_timeout, config.max_query_timeout),
    };
    Mount::new(
        "local",
        SqliteSource::new(&config, Privacy::default(), mode, Arc::default()),
    )
}

/// Connects a [`Server`] over a duplex transport, runs a closure, then cleans up.
///
/// Handles the full client lifecycle: duplex creation, server spawn, closure
/// execution, client cancellation, and server join.
pub async fn run_with_client<F, Fut>(server: Server, f: F)
where
    F: FnOnce(Peer<rmcp::RoleClient>) -> Fut,
    Fut: Future<Output = ()>,
{
    run_with_client_lifecycle(server, ClientLifecycleMode::Initialize, f).await;
}

/// Like [`run_with_client`], but the client uses the given lifecycle mode.
pub async fn run_with_client_lifecycle<F, Fut>(server: Server, lifecycle: ClientLifecycleMode, f: F)
where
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
