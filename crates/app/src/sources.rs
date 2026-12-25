//! [`build`]: builds every configured source's [`Mount`], SSH tunnel and version [`Check`].

use std::collections::BTreeMap;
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
/// The first failure stops the build. Tunnels come back keyed by source id
/// and must outlive the mounts.
///
/// # Errors
///
/// Returns [`ErrorKind::Privacy`] if privacy cannot be built, or [`ErrorKind::Ssh`] if an SSH tunnel cannot start.
pub(crate) async fn build(
    process: &Process,
    configured: &[Source],
) -> Result<(Vec<Mount>, BTreeMap<String, Arc<TunnelHandle>>, Vec<Arc<Check>>), ErrorKind> {
    let named = configured.len() > 1;
    let mut mounts = Vec::with_capacity(configured.len());
    let mut tunnels = BTreeMap::new();
    let mut checks = Vec::with_capacity(configured.len());
    for configured in configured {
        let (mount, tunnel, check) = source(process, configured, named, None).await?;
        mounts.push(mount);
        tunnels.extend(tunnel.map(|tunnel| (configured.id.clone(), tunnel)));
        checks.push(check);
    }
    Ok((mounts, tunnels, checks))
}

/// Builds one source's mount, SSH tunnel and version check.
///
/// Its privacy is built from `process` before its tunnel starts; a `running`
/// tunnel with the same settings is used instead of starting one. When
/// `named` (beside other sources), its errors, start lines and warnings
/// carry its id. While its tunnel fails, its connection errors gain a
/// `(SSH tunnel: <cause>)` suffix. The tunnel must outlive the mount.
///
/// # Errors
///
/// Returns [`ErrorKind::Privacy`] if privacy cannot be built, or [`ErrorKind::Ssh`] if the SSH tunnel cannot start.
pub(crate) async fn source(
    process: &Process,
    configured: &Source,
    named: bool,
    running: Option<Arc<TunnelHandle>>,
) -> Result<(Mount, Option<Arc<TunnelHandle>>, Arc<Check>), ErrorKind> {
    let id = named.then(|| configured.id.as_str().into());
    let privacy = Privacy::new(process, configured.privacy.as_ref()).map_err(ErrorKind::Privacy)?;
    if configured.database.readonly {
        const READ_ONLY: &str = "Server running in READ-ONLY mode. Write operations are disabled.";
        if named {
            info!(source = %configured.id, "{READ_ONLY}");
        } else {
            info!("{READ_ONLY}");
        }
    }
    let tunnel = match (&configured.ssh, running) {
        (None, _) => None,
        (Some(_), Some(running)) => Some(running),
        (Some(ssh), None) => Some(Arc::new(
            Tunnel::start(ssh, &configured.database.host, configured.database.port)
                .await
                .map_err(|error| ErrorKind::Ssh {
                    id: id.clone(),
                    error: Box::new(error),
                })?,
        )),
    };
    let check = Arc::new(Check::new(id));
    let mount = mount(configured, privacy, Arc::clone(&check), tunnel.as_deref());
    Ok((mount, tunnel, check))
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

    use super::{Process, build};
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
        let process = Process::new([]).expect("process builds");
        let (mounts, _, checks) = build(&process, &[configured(sqlite_memory(), None, None), replica])
            .await
            .expect("sources build");
        assert_eq!(checks.len(), 2);
        assert!(checks.iter().all(|check| !check.settled()));

        // One server per mount: a server's ping is ready once any source answers.
        for mount in mounts {
            let server = Server::new(Implementation::new("test", "0"), Metrics::new([]), vec![mount]);
            assert!(server.ping().await);
        }
        assert!(checks.iter().all(|check| check.observed().is_some()));
    }

    #[tokio::test]
    async fn sources_without_ssh_build_no_tunnels() {
        let mut replica = configured(sqlite_memory(), None, None);
        replica.id = "replica".to_owned();
        let process = Process::new([]).expect("process builds");
        let (_, tunnels, _) = build(&process, &[configured(sqlite_memory(), None, None), replica])
            .await
            .expect("sources build");

        assert!(tunnels.is_empty());
    }

    #[tokio::test]
    async fn built_source_is_served_with_its_instructions_and_mode() {
        let process = Process::new([]).expect("process builds");
        let (mounts, _, _) = build(&process, &[configured(sqlite_memory(), None, None)])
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
