//! [`build`] builds each source; [`split`] hands its [`Mount`], tunnel and [`Check`] onward.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use dbmcp_mcp::{ErrorContext, Facts, Mount, Outcome};
use dbmcp_mysql::MysqlSource;
use dbmcp_policy::{Privacy, Process};
use dbmcp_postgres::PostgresSource;
use dbmcp_source::{Mode, Timeout};
use dbmcp_sql::support::Check;
use dbmcp_sqlite::SqliteSource;
use dbmcp_ssh::{Tunnel, TunnelHandle};
use dbmcp_types::{Source, database, privacy};
use tracing::info;

use crate::error::SourceError;
use crate::metrics::Metrics;

/// How long a pinged database may take to answer without `database.connection_timeout`.
const PING_TIMEOUT: Duration = Duration::from_secs(10);

/// Its tunnel must outlive its mount.
pub(crate) struct Built {
    pub(crate) id: String,
    pub(crate) backend: database::Backend,
    pub(crate) mount: Mount,
    pub(crate) tunnel: Option<Arc<TunnelHandle>>,
    pub(crate) check: Arc<Check>,
}

pub(crate) async fn build(process: &Process, configured: &[Source]) -> Result<Vec<Built>, SourceError> {
    let named = configured.len() > 1;
    let mut built = Vec::with_capacity(configured.len());
    for configured in configured {
        built.push(source(process, configured, named, None, None).await?);
    }
    Ok(built)
}

pub(crate) fn split(built: Vec<Built>) -> (Vec<Mount>, BTreeMap<String, Arc<TunnelHandle>>, Metrics) {
    let metrics = Metrics::new(
        built
            .iter()
            .map(|source| (source.id.clone(), (source.backend, Arc::clone(&source.check)))),
    );
    let mut tunnels = BTreeMap::new();
    let mounts = built
        .into_iter()
        .map(|source| {
            tunnels.extend(source.tunnel.map(|tunnel| (source.id, tunnel)));
            source.mount
        })
        .collect();
    (mounts, tunnels, metrics)
}

/// Its privacy is built from `process` before its tunnel starts; a `running`
/// tunnel with the same settings is used instead of starting one. When
/// `named` (beside other sources), its errors, start lines and warnings
/// carry its id. While its tunnel fails, its connection errors gain a
/// `(SSH tunnel: <cause>)` suffix. A `settled` version check of a running
/// source on the same connection is shared, not run again.
pub(crate) async fn source(
    process: &Process,
    configured: &Source,
    named: bool,
    running: Option<Arc<TunnelHandle>>,
    settled: Option<Arc<Check>>,
) -> Result<Built, SourceError> {
    let id = named.then(|| configured.id.as_str().into());
    let privacy = Privacy::new(process, configured.privacy.as_ref()).map_err(SourceError::Privacy)?;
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
                .map_err(|error| SourceError::Ssh {
                    id: id.clone(),
                    error: Box::new(error),
                })?,
        )),
    };
    let check = settled.unwrap_or_else(|| Arc::new(Check::new(id)));
    Ok(Built {
        id: configured.id.clone(),
        backend: configured.database.backend,
        mount: mount(configured, privacy, Arc::clone(&check), tunnel.as_deref()),
        tunnel,
        check,
    })
}

pub(crate) fn ping_limit(configured: &Source) -> Duration {
    configured
        .database
        .connection_timeout
        .map_or(PING_TIMEOUT, Duration::from_secs)
}

pub(crate) fn mount(configured: &Source, privacy: Privacy, check: Arc<Check>, tunnel: Option<&TunnelHandle>) -> Mount {
    let id = configured.id.as_str();
    let mut database = configured.database.clone();
    let mode = mode(configured);
    database.tunnel = tunnel.map(TunnelHandle::local_addr);
    let mut mount = match database.backend {
        database::Backend::Sqlite => Mount::new(id, SqliteSource::new(&database, privacy, mode, check)),
        database::Backend::Postgres => Mount::new(id, PostgresSource::new(&database, privacy, mode, check)),
        database::Backend::Mysql | database::Backend::Mariadb => {
            Mount::new(id, MysqlSource::new(&database, privacy, mode, check))
        }
    };
    mount = mount.with_facts(Facts {
        key: id.to_owned(),
        backend: Some(database.backend.as_str()),
        ..Facts::default()
    });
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

/// Told from the settings alone, so a source can be listed before its [`Privacy`] is built.
pub(crate) fn mode(configured: &Source) -> Mode {
    let database = &configured.database;
    let privacy = configured.privacy.as_ref();
    let rules = privacy.is_some_and(|privacy| !privacy.rules.is_empty());
    Mode {
        readonly: database.readonly,
        pinned: database.name.is_some(),
        rules,
        masking: rules || privacy.is_some_and(|privacy| privacy.mode == privacy::Mode::Full),
        timeout: Timeout::offered(database.query_timeout, database.max_query_timeout),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use axum::body::{Body, to_bytes};
    use axum::http::{Method, Request, header};
    use dbmcp_config::{Document, LoadOptions};
    use dbmcp_mcp::Server;
    use dbmcp_types::{Source, database, http, privacy, ssh};
    use rmcp::model::Implementation;
    use serde_json::Value;
    use tokio_util::sync::CancellationToken;
    use tower::ServiceExt as _;

    use super::{Privacy, Process, build, mode, split};
    use crate::metrics::Metrics;

    pub(crate) fn configured(
        database: database::Config,
        privacy: Option<privacy::Config>,
        ssh: Option<ssh::Config>,
    ) -> Source {
        Source {
            id: Source::DEFAULT_ID.to_owned(),
            database,
            privacy,
            ssh,
        }
    }

    pub(crate) fn sqlite_memory() -> database::Config {
        database::Config {
            backend: database::Backend::Sqlite,
            name: Some(":memory:".into()),
            readonly: true,
            ..database::Config::default()
        }
    }

    pub(crate) fn http_config() -> http::Config {
        http::Config {
            host: http::Config::DEFAULT_HOST.into(),
            port: http::Config::DEFAULT_PORT,
            allowed_origins: http::Config::default_allowed_origins(),
            allowed_hosts: http::Config::default_allowed_hosts(),
            auth_token: None,
            allow_unauthenticated: false,
        }
    }

    pub(crate) async fn call(router: &axum::Router, method: &str, params: &str) -> Value {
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

    #[test]
    fn the_mode_matches_the_built_privacy() {
        let process = Process::new([]).expect("process builds");
        let rules = "  rules:\n    ssn: { columns: [users.ssn], entity: US_SSN }\n";
        for privacy_mode in ["none", "rules", "full"] {
            for rest in ["", rules, "  categories: [financial]\n"] {
                let yaml = format!(
                    "database:\n  backend: sqlite\n  name: ':memory:'\nprivacy:\n  mode: {privacy_mode}\n{rest}"
                );
                let mut options = LoadOptions::default();
                options.documents = vec![Document::new("test", yaml.as_str())];
                let config = dbmcp_config::load(&options).expect("loads").config;
                let section = config.sources[0].privacy.as_ref();

                let privacy = Privacy::new(&process, section).expect("privacy builds");
                let told = mode(&config.sources[0]);

                assert_eq!(
                    (told.rules, told.masking),
                    (privacy.ruled().is_some(), privacy.masks()),
                    "{yaml}"
                );
            }
        }
    }

    #[tokio::test]
    async fn each_built_source_settles_its_own_version_check() {
        let mut replica = configured(sqlite_memory(), None, None);
        replica.id = "replica".to_owned();
        let process = Process::new([]).expect("process builds");
        let built = build(&process, &[configured(sqlite_memory(), None, None), replica])
            .await
            .expect("sources build");
        assert_eq!(built.len(), 2);
        assert!(built.iter().all(|source| !source.check.settled()));

        for source in built {
            let server = Server::new(Implementation::new("test", "0"), Metrics::new([]), vec![source.mount]);
            assert!(server.ping().await);
            assert!(source.check.observed().is_some());
        }
    }

    #[tokio::test]
    async fn sources_without_ssh_build_no_tunnels() {
        let mut replica = configured(sqlite_memory(), None, None);
        replica.id = "replica".to_owned();
        let process = Process::new([]).expect("process builds");
        let built = build(&process, &[configured(sqlite_memory(), None, None), replica])
            .await
            .expect("sources build");

        assert!(built.iter().all(|source| source.tunnel.is_none()));
    }

    #[tokio::test]
    async fn built_source_is_served_with_its_instructions_and_mode() {
        let process = Process::new([]).expect("process builds");
        let (mounts, _, _) = split(
            build(&process, &[configured(sqlite_memory(), None, None)])
                .await
                .expect("source builds"),
        );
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
