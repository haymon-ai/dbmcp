//! [`Late`]: a configured source that opens at its first call or through its [`Opener`].

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use dbmcp_mcp::{ErrorContext, Features, Mount, Outcome, Provider, Unopened};
use dbmcp_mysql::MysqlSource;
use dbmcp_policy::{Privacy, Process};
use dbmcp_postgres::PostgresSource;
use dbmcp_source::Mode;
use dbmcp_sql::support::Check;
use dbmcp_sqlite::SqliteSource;
use dbmcp_ssh::{Tunnel, TunnelHandle};
use dbmcp_types::{Source, database};
use tokio::sync::OnceCell;
use tracing::{info, warn};

use crate::error::SourceError;
use crate::reload::blocking;
use crate::sources::{mode, ping_limit};
use crate::storage::BoxFuture;

pub(crate) trait Opener: Send + Sync {
    /// Connects to nothing and logs no failure.
    fn set_up(&self) -> BoxFuture<'_, Result<(), SourceError>>;

    /// Pings once; a failure is logged unless the source was closed meanwhile.
    fn probe(&self) -> BoxFuture<'_, ()>;
}

/// Closes with the last mount that shares it.
pub(crate) type SharedTunnel = Arc<OnceCell<TunnelHandle>>;

/// `tunnel` may be shared only between sources with the same tunnel settings.
pub(crate) fn mount(
    configured: Source,
    process: Arc<Process>,
    check: Arc<Check>,
    tunnel: SharedTunnel,
) -> (Mount, Arc<dyn Opener>) {
    match configured.database.backend {
        database::Backend::Sqlite => Late::new(configured, process, check, tunnel, SqliteSource::new).mount(),
        database::Backend::Postgres => Late::new(configured, process, check, tunnel, PostgresSource::new).mount(),
        database::Backend::Mysql | database::Backend::Mariadb => {
            Late::new(configured, process, check, tunnel, MysqlSource::new).mount()
        }
    }
}

/// Logs why a source could not be opened, unless it was closed meanwhile.
pub(crate) fn unopened(id: &str, error: &SourceError) {
    if !matches!(error, SourceError::Closed) {
        warn!(source = %id, "a source could not be opened: {error}");
    }
}

type Build<S> = fn(&database::Config, Privacy, Mode, Arc<Check>) -> S;

/// Fields drop in order: the pools before the tunnel they connect through.
struct Late<S> {
    configured: Source,
    process: Arc<Process>,
    check: Arc<Check>,
    build: Build<S>,
    closed: AtomicBool,
    opened: OnceCell<Arc<S>>,
    tunnel: SharedTunnel,
}

impl<S: Features> Late<S> {
    fn new(
        configured: Source,
        process: Arc<Process>,
        check: Arc<Check>,
        tunnel: SharedTunnel,
        build: Build<S>,
    ) -> Self {
        Self {
            configured,
            process,
            check,
            build,
            closed: AtomicBool::new(false),
            opened: OnceCell::new(),
            tunnel,
        }
    }

    fn mount(self) -> (Mount, Arc<dyn Opener>) {
        let late = Arc::new(self);
        let opener = Arc::clone(&late);
        let mount = Mount::late(late.configured.id.clone(), Arc::clone(&late));
        let mount = mount.with_error_context(ErrorContext::new(move |outcome| {
            if outcome != Outcome::Connection {
                return None;
            }
            let cause = late.tunnel.get()?.last_error().get()?;
            Some(format!("SSH tunnel: {cause}"))
        }));
        (mount, opener)
    }

    async fn start(&self) -> Result<Arc<S>, SourceError> {
        let (process, section) = (Arc::clone(&self.process), self.configured.privacy.clone());
        let privacy = blocking(move || Privacy::new(&process, section.as_ref()))
            .await
            .map_err(SourceError::Privacy)?;
        let mut database = self.configured.database.clone();
        if let Some(ssh) = &self.configured.ssh {
            let start = || Tunnel::start(ssh, &database.host, database.port);
            let tunnel = self
                .tunnel
                .get_or_try_init(start)
                .await
                .map_err(|error| SourceError::Ssh(Box::new(error)))?;
            database.tunnel = Some(tunnel.local_addr());
        }
        if database.readonly {
            info!(source = %self.configured.id, "Server running in READ-ONLY mode. Write operations are disabled.");
        }
        let source = (self.build)(&database, privacy, self.mode(), Arc::clone(&self.check));
        Ok(Arc::new(source))
    }

    /// Nothing opens once closed.
    async fn try_open(&self) -> Result<Arc<S>, SourceError> {
        let open = async || {
            if self.is_closed() {
                return Err(SourceError::Closed);
            }
            self.start().await
        };
        self.opened.get_or_try_init(open).await.cloned()
    }

    async fn open_logged(&self) -> Option<Arc<S>> {
        let opened = self.try_open().await;
        opened.inspect_err(|error| unopened(&self.configured.id, error)).ok()
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }
}

impl<S: Features> Opener for Late<S> {
    fn set_up(&self) -> BoxFuture<'_, Result<(), SourceError>> {
        Box::pin(async { self.try_open().await.map(drop) })
    }

    fn probe(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {
            let Some(source) = self.open_logged().await else {
                return;
            };
            let limit = ping_limit(&self.configured);
            // Its own task, so the limit does not cut its connect.
            let ping = tokio::spawn(async move { source.ping().await });
            let answered = matches!(tokio::time::timeout(limit, ping).await, Ok(Ok(true)));
            if !answered && !self.is_closed() {
                warn!(
                    source = %self.configured.id,
                    "the database of a new or changed source did not answer; its calls try again"
                );
            }
        })
    }
}

impl<S: Features> Provider for Late<S> {
    type Source = S;

    fn mode(&self) -> Mode {
        mode(&self.configured)
    }

    async fn open(&self) -> Result<Arc<S>, Unopened> {
        self.open_logged().await.ok_or(Unopened)
    }

    fn opened(&self) -> Option<Arc<S>> {
        self.opened.get().cloned()
    }

    async fn shutdown(&self) {
        self.closed.store(true, Ordering::SeqCst);
        // Waits for an open that already runs; any later one sees `closed`.
        if let Ok(source) = self.open().await {
            source.shutdown().await;
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::net::{Ipv4Addr, TcpListener};
    use std::path::PathBuf;
    use std::time::Duration;

    use dbmcp_mcp::Server;
    use dbmcp_types::{SourceId, privacy, ssh};
    use futures_util::FutureExt as _;
    use rmcp::model::Implementation;
    use serde_json::Value;
    use tokio_util::sync::CancellationToken;

    use super::*;
    use crate::metrics::Metrics;
    use crate::probe::tests::bastion;
    use crate::reload::tests::free_port;
    use crate::sources::tests::{call, configured, http_config, sqlite, sqlite_memory, tools};

    fn process() -> Arc<Process> {
        Arc::new(Process::new([]).expect("process builds"))
    }

    fn check() -> Arc<Check> {
        Arc::new(Check::new(None))
    }

    fn serve(mounts: Vec<Mount>) -> (Server, axum::Router) {
        let server = Server::new(Implementation::new("test", "0"), Metrics::default(), mounts);
        let mounted = server.clone();
        let router = crate::http::router(move || mounted.clone(), &http_config(0), &CancellationToken::new());
        (server, router)
    }

    async fn read(router: &axum::Router, query: &str) -> Value {
        let params = serde_json::json!({ "name": "read", "arguments": { "query": query } });
        call(router, "tools/call", &params.to_string()).await
    }

    pub(crate) fn free(port: u16) -> bool {
        TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok()
    }

    pub(crate) fn fixture_key() -> PathBuf {
        concat!(env!("CARGO_MANIFEST_DIR"), "/../ssh/testdata/openssh_ed25519").into()
    }

    /// In-memory, so it ignores its tunnel.
    pub(crate) fn tunnelled(key: PathBuf, local_port: u16) -> Source {
        let ssh = ssh::Config {
            key: Some(key),
            ..bastion(None, Some(local_port))
        };
        configured(Source::DEFAULT_ID, sqlite_memory(), None, Some(ssh))
    }

    fn late(configured: Source) -> Late<SqliteSource> {
        Late::new(
            configured,
            process(),
            check(),
            SharedTunnel::default(),
            SqliteSource::new,
        )
    }

    #[tokio::test]
    async fn a_key_that_does_not_load_fails_the_call_until_it_is_fixed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (key, port) = (dir.path().join("key"), free_port());
        let (_, router) = serve(vec![
            mount(
                tunnelled(key.clone(), port),
                process(),
                check(),
                SharedTunnel::default(),
            )
            .0,
        ]);

        let failed = read(&router, "SELECT 1 AS one").await;
        std::fs::copy(fixture_key(), &key).expect("copy the key");
        let answered = read(&router, "SELECT 1 AS one").await;

        assert_eq!(failed["isError"], true, "{failed}");
        let text = failed["content"][0]["text"].as_str().expect("text");
        assert!(text.contains("could not be opened"), "{text}");
        assert!(!text.contains("key"), "{text}");
        assert_eq!(answered["structuredContent"]["rows"][0]["one"], 1, "{answered}");
        assert!(!free(port), "the tunnel listens");
    }

    #[tokio::test]
    async fn a_shutdown_during_an_open_closes_what_it_opens() {
        let port = free_port();
        let late = late(tunnelled(fixture_key(), port));
        {
            let mut open = Box::pin(late.open());
            assert!((&mut open).now_or_never().is_none(), "still opening");
            let (opened, ()) = tokio::join!(open, late.shutdown());
            let source = opened.expect("the open that ran ends");
            assert!(!dbmcp_source::Source::ping(&*source).await, "its pool is closed");
        }

        drop(late);
        tokio::time::timeout(Duration::from_secs(5), async {
            while !free(port) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the tunnel ends");
    }

    #[tokio::test]
    async fn nothing_opens_after_a_shutdown() {
        let port = free_port();
        let late = late(tunnelled(fixture_key(), port));

        late.shutdown().await;

        assert!(late.open().await.is_err());
        assert!(free(port), "no tunnel started");
    }

    #[tokio::test]
    async fn a_host_that_never_answers_fails_its_call_in_time_and_not_the_ping() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        let silent = || {
            let database = database::Config {
                backend: database::Backend::Postgres,
                host: "127.0.0.1".to_owned(),
                port: listener.local_addr().expect("local address").port(),
                connection_timeout: Some(1),
                ..database::Config::default()
            };
            mount(
                configured(Source::DEFAULT_ID, database, None, None),
                process(),
                check(),
                SharedTunnel::default(),
            )
            .0
        };
        let mut answering = sqlite(Source::DEFAULT_ID);
        answering.id = SourceId::parse("local").expect("valid id");
        let (_, stalled) = serve(vec![silent()]);
        let (both, _) = serve(vec![
            silent(),
            mount(answering, process(), check(), SharedTunnel::default()).0,
        ]);
        let limit = Duration::from_secs(10);

        let failed = tokio::time::timeout(limit, read(&stalled, "SELECT 1")).await;
        let ready = tokio::time::timeout(Duration::from_secs(1), both.ping()).await;

        let failed = failed.expect("the call is bounded");
        assert_eq!(failed["isError"], true, "{failed}");
        assert_eq!(ready, Ok(true), "the other source answers");
    }

    mod db {
        use super::*;

        /// Against the seeded database, through sshd when `DBMCP_SSH_HOST` is set.
        #[tokio::test]
        #[ignore = "needs a seeded container: ./tests/run.sh --filter postgres (or mysql, mariadb)"]
        async fn a_real_database_opens_at_the_first_calls_and_only_once() {
            let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} must be set"));
            let port_of = |name: &str| var(name).parse::<u16>().expect("a port");
            let backend = match var("DBMCP_DB_BACKEND").as_str() {
                "postgres" => database::Backend::Postgres,
                "mysql" => database::Backend::Mysql,
                "mariadb" => database::Backend::Mariadb,
                other => panic!("no seeded {other}"),
            };
            let database = database::Config {
                backend,
                host: var("DBMCP_DB_HOST"),
                port: port_of("DBMCP_DB_PORT"),
                user: backend.default_user().to_owned(),
                name: Some("app".to_owned()),
                ..database::Config::default()
            };
            let local_port = free_port();
            let ssh = std::env::var("DBMCP_SSH_HOST").ok().map(|host| ssh::Config {
                host,
                port: port_of("DBMCP_SSH_PORT"),
                user: var("DBMCP_SSH_USER"),
                password: Some(var("DBMCP_SSH_PASSWORD").into()),
                strict_host_key_checking: ssh::StrictHostKeyChecking::No,
                ..bastion(None, Some(local_port))
            });
            let tunnels = ssh.is_some();
            let check = check();
            let (server, router) = serve(vec![
                mount(
                    configured(Source::DEFAULT_ID, database, Some(privacy::Config::default()), ssh),
                    process(),
                    Arc::clone(&check),
                    SharedTunnel::default(),
                )
                .0,
            ]);

            let listed = tools(&server).await;
            assert_eq!(listed.len(), 3, "{listed:?}");
            assert!(free(local_port), "a listing starts no tunnel");
            assert!(!check.settled(), "a listing connects to nothing");

            // A second open would fail on the tunnel's fixed port.
            let query = "SELECT id FROM users WHERE id = 1";
            let answers = tokio::join!(read(&router, query), read(&router, query));
            for answer in [answers.0, answers.1] {
                assert_eq!(answer["structuredContent"]["rows"][0]["id"], 1, "{answer}");
            }
            assert_eq!(free(local_port), !tunnels);
            assert!(check.settled(), "it connected");
            server.shutdown().await;
        }
    }
}
