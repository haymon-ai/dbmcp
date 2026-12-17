//! [`Sources`]: builds source servers and tracks the live ones.

use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use dbmcp_mcp::{ErrorContext, Features, Outcome, Server};
use dbmcp_mysql::MysqlSource;
use dbmcp_policy::Privacy;
use dbmcp_postgres::PostgresSource;
use dbmcp_source::{Mode, Timeout};
use dbmcp_sqlite::SqliteSource;
use dbmcp_ssh::{Tunnel, TunnelHandle};
use dbmcp_types::{database, http, privacy, ssh};
use rmcp::model::Implementation;
use tokio_util::sync::CancellationToken;
use tracing::info;

use crate::error::ErrorKind;
use crate::metrics::Metrics;
use crate::stdio;

type Boxed<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Builds source servers and tracks live ones for `/readyz` and shutdown.
#[derive(Clone)]
pub(crate) struct Sources {
    info: Arc<Implementation>,
    built: Arc<Mutex<Vec<Weak<dyn Serve>>>>,
}

impl Sources {
    /// `info` is the handshake's `serverInfo` for every source built here.
    pub(crate) fn new(info: Implementation) -> Self {
        Self {
            info: Arc::new(info),
            built: Arc::default(),
        }
    }

    /// Builds one source's server: privacy, mode, SSH tunnel and metrics.
    ///
    /// Privacy is built before the tunnel, so a failed model load stops first.
    /// While the tunnel fails, connection errors gain a `(SSH tunnel: <cause>)` suffix.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::Privacy`] if the redactor cannot be built, or
    /// [`ErrorKind::Ssh`] if the SSH tunnel cannot start.
    pub(crate) async fn build(
        &self,
        database: &database::Config,
        privacy: Option<&privacy::Config>,
        ssh: Option<&ssh::Config>,
    ) -> Result<AnyServer, ErrorKind> {
        if database.readonly {
            info!("Server running in READ-ONLY mode. Write operations are disabled.");
        }
        let privacy = Privacy::from_config(privacy).map_err(ErrorKind::Privacy)?;
        let mode = Mode {
            readonly: database.readonly,
            pinned: database.name.is_some(),
            rules: privacy.ruled().is_some(),
            masking: privacy.masks(),
            timeout: Timeout::offered(database.query_timeout, database.max_query_timeout),
        };
        let mut database = database.clone();
        let tunnel = match ssh {
            None => None,
            Some(ssh) => {
                let tunnel = Tunnel::start(ssh, &database.host, database.port)
                    .await
                    .map_err(ErrorKind::Ssh)?;
                let local_addr = tunnel.local_addr();
                database.host = local_addr.ip().to_string();
                database.port = local_addr.port();
                Some(tunnel)
            }
        };
        let server = match database.backend {
            database::Backend::Sqlite => self.serve(SqliteSource::new(&database, privacy, mode), tunnel),
            database::Backend::Postgres => self.serve(PostgresSource::new(&database, privacy, mode), tunnel),
            database::Backend::Mysql | database::Backend::Mariadb => {
                self.serve(MysqlSource::new(&database, privacy, mode), tunnel)
            }
        };
        self.built
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Arc::downgrade(&server.0));
        Ok(server)
    }

    fn serve<S: Features>(&self, source: S, tunnel: Option<TunnelHandle>) -> AnyServer {
        let mut server = Server::new(Implementation::clone(&self.info), source).with_observer(Metrics);
        if let Some(tunnel) = &tunnel {
            let last_error = tunnel.last_error().clone();
            server = server.with_error_context(ErrorContext::new(move |outcome| {
                (outcome == Outcome::Connection)
                    .then(|| last_error.get())
                    .flatten()
                    .map(|cause| format!("SSH tunnel: {cause}"))
            }));
        }
        AnyServer(Arc::new(Built { server, tunnel }))
    }

    /// The built servers still served somewhere.
    fn alive(&self) -> Vec<Arc<dyn Serve>> {
        let mut built = self.built.lock().unwrap_or_else(PoisonError::into_inner);
        built.retain(|server| server.strong_count() > 0);
        built.iter().filter_map(Weak::upgrade).collect()
    }

    /// Returns `true` when every built source still served answers a trivial query.
    pub(crate) async fn ping(&self) -> bool {
        for server in self.alive() {
            if !server.ping().await {
                return false;
            }
        }
        true
    }

    /// Closes the connection pools of every built source still served. Idempotent.
    pub(crate) async fn shutdown(&self) {
        for server in self.alive() {
            server.shutdown().await;
        }
    }
}

/// Type-erased [`Built`]; transports hold the [`Arc`], keeping source and tunnel alive.
trait Serve: Send + Sync + 'static {
    fn stdio(self: Arc<Self>, signal: Boxed<'static, ()>) -> Boxed<'static, Result<(), ErrorKind>>;
    fn http(self: Arc<Self>, http_config: &http::Config, cancel_token: &CancellationToken) -> axum::Router;
    fn ping(&self) -> Boxed<'_, bool>;
    fn shutdown(&self) -> Boxed<'_, ()>;
}

/// A built source's server and the SSH tunnel its pools connect through.
struct Built<S> {
    server: Server<S>,
    /// Dropped after `server`: pools close through the tunnel.
    #[expect(dead_code, reason = "held to keep the SSH tunnel open")]
    tunnel: Option<TunnelHandle>,
}

impl<S: Features> Serve for Built<S> {
    fn stdio(self: Arc<Self>, signal: Boxed<'static, ()>) -> Boxed<'static, Result<(), ErrorKind>> {
        Box::pin(async move { stdio::serve(self.server.clone(), signal).await })
    }

    fn http(self: Arc<Self>, http_config: &http::Config, cancel_token: &CancellationToken) -> axum::Router {
        crate::http::router(move || self.server.clone(), http_config, cancel_token)
    }

    fn ping(&self) -> Boxed<'_, bool> {
        Box::pin(self.server.ping())
    }

    fn shutdown(&self) -> Boxed<'_, ()> {
        Box::pin(self.server.shutdown())
    }
}

/// One built source, served by either transport.
#[derive(Clone)]
pub(crate) struct AnyServer(Arc<dyn Serve>);

impl AnyServer {
    /// Serves this source over stdio until the client leaves or `signal` resolves.
    ///
    /// # Errors
    ///
    /// As [`stdio::serve`].
    pub(crate) async fn stdio(&self, signal: Boxed<'static, ()>) -> Result<(), ErrorKind> {
        Arc::clone(&self.0).stdio(signal).await
    }

    /// The `/mcp` route serving this source.
    pub(crate) fn http(&self, http_config: &http::Config, cancel_token: &CancellationToken) -> axum::Router {
        Arc::clone(&self.0).http(http_config, cancel_token)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use axum::body::{Body, to_bytes};
    use axum::http::{Method, Request, header};
    use dbmcp_types::{database, http, privacy, ssh};
    use rmcp::model::Implementation;
    use serde_json::Value;
    use tokio_util::sync::CancellationToken;
    use tower::ServiceExt as _;

    use super::Sources;
    use crate::error::ErrorKind;

    fn sqlite_memory() -> database::Config {
        database::Config {
            backend: database::Backend::Sqlite,
            name: Some(":memory:".into()),
            readonly: true,
            ..database::Config::default()
        }
    }

    /// Nothing listens on port 1, so this source cannot answer.
    fn postgres_down() -> database::Config {
        database::Config {
            backend: database::Backend::Postgres,
            host: "127.0.0.1".into(),
            port: 1,
            name: Some("app".into()),
            connection_timeout: Some(1),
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
    async fn built_source_is_served_with_its_instructions_and_mode() {
        let sources = Sources::new(Implementation::new("test", "0"));
        let server = sources
            .build(&sqlite_memory(), None, None)
            .await
            .expect("source builds");
        let router = server.http(&http_config(), &CancellationToken::new());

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

    #[tokio::test]
    async fn privacy_fails_before_the_tunnel_starts() {
        let privacy = privacy::Config {
            model: Some(PathBuf::from("/nonexistent/ner")),
            ..privacy::Config::default()
        };
        // No credentials: starting this tunnel would fail as SSH.
        let ssh = ssh::Config {
            host: "bastion.invalid".into(),
            port: ssh::Config::DEFAULT_PORT,
            user: "ops".into(),
            password: None,
            key: None,
            key_passphrase: None,
            known_hosts: None,
            strict_host_key_checking: ssh::StrictHostKeyChecking::Yes,
            keepalive_interval: Duration::from_secs(ssh::Config::DEFAULT_KEEPALIVE_INTERVAL_SECS),
            local_port: None,
        };
        let sources = Sources::new(Implementation::new("test", "0"));

        let built = sources.build(&sqlite_memory(), Some(&privacy), Some(&ssh)).await;

        assert!(matches!(built, Err(ErrorKind::Privacy(_))), "{:?}", built.err());
    }

    #[tokio::test]
    async fn ping_answers_for_every_source_still_served() {
        let sources = Sources::new(Implementation::new("test", "0"));
        let up = sources
            .build(&sqlite_memory(), None, None)
            .await
            .expect("source builds");
        let down = sources
            .build(&postgres_down(), None, None)
            .await
            .expect("source builds");

        assert!(!sources.ping().await, "a served source is down");
        drop(down);
        assert!(sources.ping().await, "the dropped source no longer counts");
        drop(up);
    }

    #[tokio::test]
    async fn router_keeps_its_source_served() {
        let sources = Sources::new(Implementation::new("test", "0"));
        let server = sources
            .build(&postgres_down(), None, None)
            .await
            .expect("source builds");
        let router = server.http(&http_config(), &CancellationToken::new());
        drop(server);

        assert!(!sources.ping().await, "the router still serves the source");
        drop(router);
    }
}
