//! Shared helpers for approval tests.

use dbmcp_mcp::{Features, Mount, Server};
use dbmcp_policy::Privacy;
use dbmcp_source::{Mode, Timeout};
use dbmcp_sqlite::SqliteSource;
use dbmcp_types::{SourceId, database};
use rmcp::model::Implementation;
use rmcp::service::{ClientLifecycleMode, ClientServiceExt, Peer, RunningService, ServiceExt};
use std::sync::Arc;

/// Generates the server-info and tool-list snapshot tests of `$server`, named after `$name`.
macro_rules! snapshot_tests {
    ($name:ident, $info:ident, $tools:ident, $server:expr) => {
        #[tokio::test]
        async fn $info() {
            $crate::common::run_with_client($server, |peer| async move {
                let info = peer.peer_info().expect("missing peer_info");
                insta::assert_json_snapshot!(concat!("server_info_", stringify!($name)), info, {
                    ".serverInfo.version" => "[version]"
                });
            })
            .await;
        }

        #[tokio::test]
        async fn $tools() {
            $crate::common::run_with_client($server, |peer| async move {
                let tools = peer.list_all_tools().await.expect("list_all_tools failed");
                insta::assert_json_snapshot!(concat!("list_tools_", stringify!($name)), tools);
            })
            .await;
        }
    };
}
pub(crate) use snapshot_tests;

/// Generates the snapshot tests of a server backend: one server per `(readonly, pinned)` and a mixed pair.
#[allow(unused_macros, reason = "used by the server backends only")]
macro_rules! server_backend_tests {
    ($source:ty, $backend:expr) => {
        /// The pool is lazy, so no database is needed.
        fn source(readonly: bool, pinned: bool) -> $source {
            let config = dbmcp_types::database::Config {
                backend: $backend,
                name: pinned.then(|| "app".into()),
                readonly,
                ..dbmcp_types::database::Config::default()
            };
            let mode = dbmcp_source::Mode {
                readonly,
                pinned,
                rules: false,
                masking: false,
                timeout: dbmcp_source::Timeout::offered(config.query_timeout, config.max_query_timeout),
            };
            <$source>::new(
                &config,
                dbmcp_policy::Privacy::default(),
                mode,
                std::sync::Arc::default(),
            )
        }

        fn server(readonly: bool, pinned: bool) -> dbmcp_mcp::Server {
            $crate::common::new_server(source(readonly, pinned))
        }

        /// Serves an unpinned `app` beside an in-memory SQLite `local`.
        fn mixed() -> dbmcp_mcp::Server {
            let app = dbmcp_types::SourceId::parse("app").expect("valid id");
            $crate::common::serve_mounts(vec![
                dbmcp_mcp::Mount::new(app, source(true, false)),
                $crate::common::sqlite_local(),
            ])
        }

        $crate::common::snapshot_tests!(
            mixed_sources,
            test_server_info_mixed_sources,
            test_list_tools_mixed_sources,
            mixed()
        );
        $crate::common::snapshot_tests!(
            read_write_pinned,
            test_server_info_read_write_pinned,
            test_list_tools_read_write_pinned,
            server(false, true)
        );
        $crate::common::snapshot_tests!(
            read_write_unpinned,
            test_server_info_read_write_unpinned,
            test_list_tools_read_write_unpinned,
            server(false, false)
        );
        $crate::common::snapshot_tests!(
            readonly_pinned,
            test_server_info_readonly_pinned,
            test_list_tools_readonly_pinned,
            server(true, true)
        );
        $crate::common::snapshot_tests!(
            readonly_unpinned,
            test_server_info_readonly_unpinned,
            test_list_tools_readonly_unpinned,
            server(true, false)
        );
    };
}
#[allow(unused_imports, reason = "used by the server backends only")]
pub(crate) use server_backend_tests;

/// Serves `source` under the default id with this package's Cargo metadata.
pub fn new_server<S: Features>(source: S) -> Server {
    serve_mounts(vec![Mount::new(SourceId::default(), source)])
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
        SourceId::parse("local").expect("valid id"),
        SqliteSource::new(&config, Privacy::default(), mode, Arc::default()),
    )
}

/// Runs `f` against a client connected to `server` over a duplex transport.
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
