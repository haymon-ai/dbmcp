//! `PostgreSQL` approval tests.
//!
//! Captures MCP tool schemas and server info as golden files using `insta`.

mod common;

use dbmcp_mcp::{Mount, Server};
use dbmcp_policy::Privacy;
use dbmcp_postgres::PostgresSource;
use dbmcp_source::{Mode, Timeout};
use dbmcp_sqlite::SqliteSource;
use dbmcp_types::source;
use std::sync::Arc;

/// Builds the source with the mode `serve` derives from its config and `privacy`.
fn new_source(source: &source::Config, privacy: Privacy) -> PostgresSource {
    let mode = Mode {
        readonly: source.readonly,
        pinned: source.database.is_some(),
        rules: privacy.ruled().is_some(),
        masking: privacy.masks(),
        timeout: Timeout::offered(source.query_timeout, source.max_query_timeout),
    };
    PostgresSource::new(source, privacy, mode, Arc::default())
}

/// Creates a `PostgreSQL`-backed [`Server`] from `DBMCP_SOURCE_HOST` and `DBMCP_SOURCE_PORT` environment variables.
///
/// `pinned` sets `database` to `"app"`; otherwise it stays `None`.
fn server(readonly: bool, pinned: bool) -> Server {
    let config = source::Config {
        backend: source::Backend::Postgres,
        host: std::env::var("DBMCP_SOURCE_HOST").expect("DBMCP_SOURCE_HOST must be set"),
        port: std::env::var("DBMCP_SOURCE_PORT")
            .expect("DBMCP_SOURCE_PORT must be set")
            .parse()
            .expect("DBMCP_SOURCE_PORT must be a valid port number"),
        user: "postgres".into(),
        database: pinned.then(|| "app".into()),
        readonly,
        ..source::Config::default()
    };
    common::new_server(new_source(&config, Privacy::default()))
}

/// Serves the job's database unpinned and read-only as `app`, then a read-write in-memory `SQLite` source `local`.
fn mixed() -> Server {
    let job = source::Config {
        backend: source::Backend::Postgres,
        host: std::env::var("DBMCP_SOURCE_HOST").expect("DBMCP_SOURCE_HOST must be set"),
        port: std::env::var("DBMCP_SOURCE_PORT")
            .expect("DBMCP_SOURCE_PORT must be set")
            .parse()
            .expect("DBMCP_SOURCE_PORT must be a valid port number"),
        readonly: true,
        ..source::Config::default()
    };
    let local = source::Config {
        backend: source::Backend::Sqlite,
        database: Some(":memory:".into()),
        readonly: false,
        ..source::Config::default()
    };
    let local_mode = Mode {
        readonly: false,
        pinned: true,
        rules: false,
        masking: false,
        timeout: Timeout::offered(local.query_timeout, local.max_query_timeout),
    };
    common::serve_mounts(vec![
        Mount::new("app", new_source(&job, Privacy::default())),
        Mount::new(
            "local",
            SqliteSource::new(&local, Privacy::default(), local_mode, Arc::default()),
        ),
    ])
}

#[tokio::test]
async fn test_server_info_mixed_sources() {
    common::run_with_client(mixed(), |peer| async move {
        let info = peer.peer_info().expect("missing peer_info");
        insta::assert_json_snapshot!("server_info_mixed_sources", info, {
            ".serverInfo.version" => "[version]"
        });
    })
    .await;
}

#[tokio::test]
async fn test_list_tools_mixed_sources() {
    common::run_with_client(mixed(), |peer| async move {
        let tools = peer.list_all_tools().await.expect("list_all_tools failed");
        insta::assert_json_snapshot!("list_tools_mixed_sources", tools);
    })
    .await;
}

#[tokio::test]
async fn test_server_info_read_write_pinned() {
    common::run_with_client(server(false, true), |peer| async move {
        let info = peer.peer_info().expect("missing peer_info");
        insta::assert_json_snapshot!("server_info_read_write_pinned", info, {
            ".serverInfo.version" => "[version]"
        });
    })
    .await;
}

#[tokio::test]
async fn test_server_info_read_write_unpinned() {
    common::run_with_client(server(false, false), |peer| async move {
        let info = peer.peer_info().expect("missing peer_info");
        insta::assert_json_snapshot!("server_info_read_write_unpinned", info, {
            ".serverInfo.version" => "[version]"
        });
    })
    .await;
}

#[tokio::test]
async fn test_server_info_readonly_pinned() {
    common::run_with_client(server(true, true), |peer| async move {
        let info = peer.peer_info().expect("missing peer_info");
        insta::assert_json_snapshot!("server_info_readonly_pinned", info, {
            ".serverInfo.version" => "[version]"
        });
    })
    .await;
}

#[tokio::test]
async fn test_server_info_readonly_unpinned() {
    common::run_with_client(server(true, false), |peer| async move {
        let info = peer.peer_info().expect("missing peer_info");
        insta::assert_json_snapshot!("server_info_readonly_unpinned", info, {
            ".serverInfo.version" => "[version]"
        });
    })
    .await;
}

#[tokio::test]
async fn test_list_tools_read_write_pinned() {
    common::run_with_client(server(false, true), |peer| async move {
        let tools = peer.list_all_tools().await.expect("list_all_tools failed");
        insta::assert_json_snapshot!("list_tools_read_write_pinned", tools);
    })
    .await;
}

#[tokio::test]
async fn test_list_tools_read_write_unpinned() {
    common::run_with_client(server(false, false), |peer| async move {
        let tools = peer.list_all_tools().await.expect("list_all_tools failed");
        insta::assert_json_snapshot!("list_tools_read_write_unpinned", tools);
    })
    .await;
}

#[tokio::test]
async fn test_list_tools_readonly_pinned() {
    common::run_with_client(server(true, true), |peer| async move {
        let tools = peer.list_all_tools().await.expect("list_all_tools failed");
        insta::assert_json_snapshot!("list_tools_readonly_pinned", tools);
    })
    .await;
}

#[tokio::test]
async fn test_list_tools_readonly_unpinned() {
    common::run_with_client(server(true, false), |peer| async move {
        let tools = peer.list_all_tools().await.expect("list_all_tools failed");
        insta::assert_json_snapshot!("list_tools_readonly_unpinned", tools);
    })
    .await;
}
