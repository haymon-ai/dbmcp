//! `PostgreSQL` approval tests.
//!
//! Captures MCP tool schemas and server info as golden files using `insta`.

mod common;

use dbmcp_policy::Privacy;
use dbmcp_postgres::PostgresBackend;
use dbmcp_server::{Mode, Server, Timeout};
use dbmcp_types::database;

/// Builds the backend with the mode `serve` derives from `database` and `privacy`.
fn new_backend(database: &database::Config, privacy: Privacy) -> PostgresBackend {
    let mode = Mode {
        readonly: database.read_only,
        pinned: database.name.is_some(),
        rules: privacy.ruled().is_some(),
        masking: privacy.masks(),
        timeout: Timeout::offered(database.query_timeout, database.max_query_timeout),
    };
    PostgresBackend::new(database, privacy, mode)
}

/// Creates a `PostgreSQL`-backed [`Server`] from `DBMCP_DB_HOST` and `DBMCP_DB_PORT` environment variables.
///
/// `pinned == true` sets the config `name` to `"app"`; `false` leaves it `None`.
fn server(read_only: bool, pinned: bool) -> Server<PostgresBackend> {
    let database = database::Config {
        backend: database::Backend::Postgres,
        host: std::env::var("DBMCP_DB_HOST").expect("DBMCP_DB_HOST must be set"),
        port: std::env::var("DBMCP_DB_PORT")
            .expect("DBMCP_DB_PORT must be set")
            .parse()
            .expect("DBMCP_DB_PORT must be a valid port number"),
        user: "postgres".into(),
        name: pinned.then(|| "app".into()),
        read_only,
        ..database::Config::default()
    };
    Server::new(new_backend(&database, Privacy::default()))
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
async fn test_server_info_read_only_pinned() {
    common::run_with_client(server(true, true), |peer| async move {
        let info = peer.peer_info().expect("missing peer_info");
        insta::assert_json_snapshot!("server_info_read_only_pinned", info, {
            ".serverInfo.version" => "[version]"
        });
    })
    .await;
}

#[tokio::test]
async fn test_server_info_read_only_unpinned() {
    common::run_with_client(server(true, false), |peer| async move {
        let info = peer.peer_info().expect("missing peer_info");
        insta::assert_json_snapshot!("server_info_read_only_unpinned", info, {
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
async fn test_list_tools_read_only_pinned() {
    common::run_with_client(server(true, true), |peer| async move {
        let tools = peer.list_all_tools().await.expect("list_all_tools failed");
        insta::assert_json_snapshot!("list_tools_read_only_pinned", tools);
    })
    .await;
}

#[tokio::test]
async fn test_list_tools_read_only_unpinned() {
    common::run_with_client(server(true, false), |peer| async move {
        let tools = peer.list_all_tools().await.expect("list_all_tools failed");
        insta::assert_json_snapshot!("list_tools_read_only_unpinned", tools);
    })
    .await;
}
