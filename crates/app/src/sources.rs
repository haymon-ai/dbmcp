//! [`build`]: builds every configured source's [`Mount`], SSH tunnel and version [`Check`].

use std::sync::Arc;

use dbmcp_mcp::{ErrorContext, Mount, Outcome};
use dbmcp_mysql::MysqlSource;
use dbmcp_policy::{Privacy, Process};
use dbmcp_postgres::PostgresSource;
use dbmcp_source::{Mode, Timeout};
use dbmcp_sql::support::Check;
use dbmcp_sqlite::SqliteSource;
use dbmcp_ssh::{Tunnel, TunnelHandle};
use dbmcp_types::{Source, database};
use tracing::info;

use crate::error::ErrorKind;

/// Builds every source's mount, version check and SSH tunnel, in config order.
///
/// Every privacy is built before any tunnel starts; the first failure stops
/// the build. Beside other sources, a source's errors, start lines and
/// warnings carry its id. While a tunnel fails, its connection errors gain a
/// `(SSH tunnel: <cause>)` suffix. The tunnels must outlive the mounts.
///
/// # Errors
///
/// Returns [`ErrorKind::Privacy`] if the privacy state or a redactor cannot be
/// built, or [`ErrorKind::Ssh`] if an SSH tunnel cannot start.
pub(crate) async fn build(
    configured: &[Source],
) -> Result<(Vec<Mount>, Vec<TunnelHandle>, Vec<Arc<Check>>), ErrorKind> {
    let named = configured.len() > 1;
    let id = |source: &Source| named.then(|| source.id.as_str().into());
    let process = Process::from_configs(configured.iter().filter_map(|source| source.privacy.as_ref()))
        .map_err(|error| ErrorKind::Privacy { id: None, error })?;
    let mut privacies = Vec::with_capacity(configured.len());
    for source in configured {
        if source.database.readonly {
            const READ_ONLY: &str = "Server running in READ-ONLY mode. Write operations are disabled.";
            if named {
                info!(source = %source.id, "{READ_ONLY}");
            } else {
                info!("{READ_ONLY}");
            }
        }
        let privacy = Privacy::from_config(source.privacy.as_ref(), &process)
            .map_err(|error| ErrorKind::Privacy { id: id(source), error })?;
        privacies.push(privacy);
    }
    let mut mounts = Vec::with_capacity(configured.len());
    let mut tunnels = Vec::new();
    let mut checks = Vec::with_capacity(configured.len());
    for (source, privacy) in configured.iter().zip(privacies) {
        let tunnel = match &source.ssh {
            None => None,
            Some(ssh) => Some(
                Tunnel::start(ssh, &source.database.host, source.database.port)
                    .await
                    .map_err(|error| ErrorKind::Ssh {
                        id: id(source),
                        error: Box::new(error),
                    })?,
            ),
        };
        let check = Arc::new(Check::new(id(source)));
        mounts.push(mount(source, privacy, Arc::clone(&check), tunnel.as_ref()));
        tunnels.extend(tunnel);
        checks.push(check);
    }
    Ok((mounts, tunnels, checks))
}

/// Builds `configured`'s mount over `privacy`, connecting through `tunnel` when set.
fn mount(configured: &Source, privacy: Privacy, check: Arc<Check>, tunnel: Option<&TunnelHandle>) -> Mount {
    let id = configured.id.as_str();
    let mut database = configured.database.clone();
    let mode = Mode {
        readonly: database.readonly,
        pinned: database.name.is_some(),
        rules: privacy.ruled().is_some(),
        masking: privacy.masks(),
        timeout: Timeout::offered(database.query_timeout, database.max_query_timeout),
    };
    if let Some(tunnel) = tunnel {
        let local_addr = tunnel.local_addr();
        database.host = local_addr.ip().to_string();
        database.port = local_addr.port();
    }
    let mut mount = match database.backend {
        database::Backend::Sqlite => Mount::new(id, SqliteSource::new(&database, privacy, mode, check)),
        database::Backend::Postgres => Mount::new(id, PostgresSource::new(&database, privacy, mode, check)),
        database::Backend::Mysql | database::Backend::Mariadb => {
            Mount::new(id, MysqlSource::new(&database, privacy, mode, check))
        }
    };
    if let Some(tunnel) = tunnel {
        let last_error = tunnel.last_error().clone();
        mount = mount.with_error_context(ErrorContext::new(move |outcome| {
            (outcome == Outcome::Connection)
                .then(|| last_error.get())
                .flatten()
                .map(|cause| format!("SSH tunnel: {cause}"))
        }));
    }
    mount
}

#[cfg(test)]
mod tests {
    use axum::body::{Body, to_bytes};
    use axum::http::{Method, Request, header};
    use dbmcp_mcp::Server;
    use dbmcp_types::{Source, database, http, privacy, ssh};
    use rmcp::model::Implementation;
    use serde_json::Value;
    use tokio_util::sync::CancellationToken;
    use tower::ServiceExt as _;

    use super::build;
    use crate::metrics::Metrics;

    /// `database`, `privacy` and `ssh` under the default id.
    fn configured(database: database::Config, privacy: Option<privacy::Config>, ssh: Option<ssh::Config>) -> Source {
        Source {
            id: Source::DEFAULT_ID.to_owned(),
            database,
            privacy,
            ssh,
        }
    }

    fn sqlite_memory() -> database::Config {
        database::Config {
            backend: database::Backend::Sqlite,
            name: Some(":memory:".into()),
            readonly: true,
            ..database::Config::default()
        }
    }

    fn http_config() -> http::Config {
        http::Config {
            host: http::Config::DEFAULT_HOST.into(),
            port: http::Config::DEFAULT_PORT,
            allowed_origins: http::Config::default_allowed_origins(),
            allowed_hosts: http::Config::default_allowed_hosts(),
            auth_token: None,
            allow_unauthenticated: false,
        }
    }

    /// Posts one JSON-RPC request to `/mcp/` and returns its `result`.
    async fn call(router: &axum::Router, method: &str, params: &str) -> Value {
        let body = format!(r#"{{"jsonrpc":"2.0","id":1,"method":"{method}","params":{params}}}"#);
        let request = Request::builder()
            .method(Method::POST)
            .uri("/mcp/")
            .header(header::HOST, "localhost")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream")
            .body(Body::from(body))
            .expect("build request");
        let response = router.clone().oneshot(request).await.expect("oneshot");
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.expect("body bytes");
        let reply: Value = serde_json::from_slice(&bytes).expect("JSON-RPC reply");
        reply["result"].clone()
    }

    #[tokio::test]
    async fn each_built_source_settles_its_own_version_check() {
        let mut replica = configured(sqlite_memory(), None, None);
        replica.id = "replica".to_owned();
        let (mounts, _, checks) = build(&[configured(sqlite_memory(), None, None), replica])
            .await
            .expect("sources build");
        assert_eq!(checks.len(), 2);
        assert!(checks.iter().all(|check| !check.settled()));

        let server = Server::new(Implementation::new("test", "0"), Metrics::new([]), mounts);
        assert!(server.ping().await);
        assert!(checks.iter().all(|check| check.observed().is_some()));
    }

    #[tokio::test]
    async fn built_source_is_served_with_its_instructions_and_mode() {
        let (mounts, _, _) = build(&[configured(sqlite_memory(), None, None)])
            .await
            .expect("source builds");
        let server = Server::new(Implementation::new("test", "0"), Metrics::new([]), mounts);
        let router = crate::http::router(move || server.clone(), &http_config(), &CancellationToken::new());

        let initialized = call(
            &router,
            "initialize",
            r#"{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"0"}}"#,
        )
        .await;
        let instructions = initialized["instructions"].as_str().expect("instructions");
        assert!(instructions.contains("This server is read-only."), "{instructions}");

        let listed = call(&router, "tools/list", "{}").await;
        let mut names: Vec<&str> = listed["tools"]
            .as_array()
            .expect("tools")
            .iter()
            .map(|tool| tool["name"].as_str().expect("tool name"))
            .collect();
        names.sort_unstable();
        assert_eq!(names, ["explain", "objects", "read"]);
    }
}
