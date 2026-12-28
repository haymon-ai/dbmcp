//! [`Late`]: a configured source that opens at its first call.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use dbmcp_mcp::{ErrorContext, Features, Mount, Outcome, Provider, Unopened};
use dbmcp_mysql::MysqlSource;
use dbmcp_policy::{Privacy, Process};
use dbmcp_postgres::PostgresSource;
use dbmcp_source::{Mode, Timeout};
use dbmcp_sql::support::Check;
use dbmcp_sqlite::SqliteSource;
use dbmcp_ssh::{Tunnel, TunnelHandle};
use dbmcp_types::{Source, database, privacy};
use tokio::sync::OnceCell;
use tracing::warn;

use crate::error::SourceError;
use crate::reload::blocking;

/// Mounts `configured` unopened; its SSH tunnel and privacy are set up at its first call.
pub(crate) fn mount(configured: Source, process: Arc<Process>, check: Arc<Check>) -> Mount {
    match configured.database.backend {
        database::Backend::Sqlite => Late::mount(configured, process, check, SqliteSource::new),
        database::Backend::Postgres => Late::mount(configured, process, check, PostgresSource::new),
        database::Backend::Mysql | database::Backend::Mariadb => {
            Late::mount(configured, process, check, MysqlSource::new)
        }
    }
}

type Build<S> = fn(&database::Config, Privacy, Mode, Arc<Check>) -> S;

struct Late<S> {
    configured: Source,
    mode: Mode,
    process: Arc<Process>,
    check: Arc<Check>,
    build: Build<S>,
    closed: AtomicBool,
    opened: OnceCell<Opened<S>>,
}

/// Fields drop in order: the pools before the tunnel they connect through.
struct Opened<S> {
    source: Arc<S>,
    tunnel: Option<TunnelHandle>,
}

impl<S: Features> Late<S> {
    fn new(configured: Source, process: Arc<Process>, check: Arc<Check>, build: Build<S>) -> Self {
        Self {
            mode: mode(&configured),
            configured,
            process,
            check,
            build,
            closed: AtomicBool::new(false),
            opened: OnceCell::new(),
        }
    }

    fn mount(configured: Source, process: Arc<Process>, check: Arc<Check>, build: Build<S>) -> Mount {
        let late = Arc::new(Self::new(configured, process, check, build));
        let mount = Mount::late(&late.configured.id, Arc::clone(&late));
        mount.with_error_context(ErrorContext::new(move |outcome| {
            let tunnel = late.opened.get()?.tunnel.as_ref()?;
            (outcome == Outcome::Connection)
                .then(|| tunnel.last_error().get())
                .flatten()
                .map(|cause| format!("SSH tunnel: {cause}"))
        }))
    }

    async fn start(&self) -> Result<Opened<S>, SourceError> {
        let (process, section) = (Arc::clone(&self.process), self.configured.privacy.clone());
        let privacy = blocking(move || Privacy::new(&process, section.as_ref()))
            .await
            .map_err(SourceError::Privacy)?;
        let mut database = self.configured.database.clone();
        let tunnel = match &self.configured.ssh {
            None => None,
            Some(ssh) => Some(
                Tunnel::start(ssh, &database.host, database.port)
                    .await
                    .map_err(|error| SourceError::Ssh {
                        id: None,
                        error: Box::new(error),
                    })?,
            ),
        };
        database.tunnel = tunnel.as_ref().map(TunnelHandle::local_addr);
        let source = (self.build)(&database, privacy, self.mode, Arc::clone(&self.check));
        Ok(Opened {
            source: Arc::new(source),
            tunnel,
        })
    }
}

impl<S: Features> Provider for Late<S> {
    type Source = S;

    fn mode(&self) -> Mode {
        self.mode
    }

    async fn open(&self) -> Result<Arc<S>, Unopened> {
        let open = async || {
            if self.closed.load(Ordering::SeqCst) {
                return Err(Unopened);
            }
            self.start().await.map_err(|error| {
                warn!(source = %self.configured.id, "a source could not be opened: {error}");
                Unopened
            })
        };
        let opened = self.opened.get_or_try_init(open).await?;
        Ok(Arc::clone(&opened.source))
    }

    fn opened(&self) -> Option<Arc<S>> {
        Some(Arc::clone(&self.opened.get()?.source))
    }

    async fn shutdown(&self) {
        self.closed.store(true, Ordering::SeqCst);
        // Waits for an open that already runs; any later one sees `closed`.
        if let Ok(source) = self.open().await {
            source.shutdown().await;
        }
    }
}

/// The mode `configured` has once open, told without building its [`Privacy`].
fn mode(configured: &Source) -> Mode {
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
mod tests {
    use std::net::{Ipv4Addr, TcpListener};
    use std::path::PathBuf;
    use std::time::Duration;

    use dbmcp_config::{Document, LoadOptions};
    use dbmcp_mcp::Server;
    use dbmcp_types::ssh;
    use futures_util::FutureExt as _;
    use rmcp::model::Implementation;
    use serde_json::Value;
    use tokio_util::sync::CancellationToken;

    use super::*;
    use crate::metrics::Metrics;
    use crate::sources::tests::{call, configured, http_config, sqlite_memory};

    fn process() -> Arc<Process> {
        Arc::new(Process::new([]).expect("process builds"))
    }

    fn check() -> Arc<Check> {
        Arc::new(Check::new(None))
    }

    fn serve(mounts: Vec<Mount>) -> (Server, axum::Router) {
        let server = Server::new(Implementation::new("test", "0"), Metrics::new([]), mounts);
        let mounted = server.clone();
        let router = crate::http::router(move || mounted.clone(), &http_config(), &CancellationToken::new());
        (server, router)
    }

    async fn read(router: &axum::Router, query: &str) -> Value {
        let params = serde_json::json!({ "name": "read", "arguments": { "query": query } });
        call(router, "tools/call", &params.to_string()).await
    }

    fn free_port() -> u16 {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        listener.local_addr().expect("local address").port()
    }

    fn free(port: u16) -> bool {
        TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok()
    }

    fn bastion(key: Option<PathBuf>, local_port: u16) -> ssh::Config {
        ssh::Config {
            host: "bastion.invalid".to_owned(),
            port: ssh::Config::DEFAULT_PORT,
            user: "ops".to_owned(),
            password: None,
            key,
            key_passphrase: None,
            known_hosts: None,
            strict_host_key_checking: ssh::StrictHostKeyChecking::Yes,
            keepalive_interval: Duration::from_secs(ssh::Config::DEFAULT_KEEPALIVE_INTERVAL_SECS),
            local_port: Some(local_port),
        }
    }

    fn fixture_key() -> PathBuf {
        concat!(env!("CARGO_MANIFEST_DIR"), "/../ssh/testdata/openssh_ed25519").into()
    }

    /// An in-memory database, which ignores the tunnel started beside it.
    fn tunnelled(key: PathBuf, local_port: u16) -> Source {
        configured(sqlite_memory(), None, Some(bastion(Some(key), local_port)))
    }

    fn late(configured: Source) -> Late<SqliteSource> {
        Late::new(configured, process(), check(), SqliteSource::new)
    }

    #[test]
    fn the_mode_told_unopened_is_the_one_its_privacy_has() {
        let rules = "  rules:\n    ssn: { columns: [users.ssn], entity: US_SSN }\n";
        for mode in ["none", "rules", "full"] {
            for rest in ["", rules, "  categories: [financial]\n"] {
                let yaml =
                    format!("database:\n  backend: sqlite\n  name: ':memory:'\nprivacy:\n  mode: {mode}\n{rest}");
                let mut options = LoadOptions::default();
                options.documents = vec![Document::new("test", yaml.as_str())];
                let config = dbmcp_config::load(&options).expect("loads").config;
                let section = config.sources[0].privacy.as_ref();

                let privacy = Privacy::new(&process(), section).expect("privacy builds");
                let told = super::mode(&config.sources[0]);

                assert_eq!(
                    (told.rules, told.masking),
                    (privacy.ruled().is_some(), privacy.masks()),
                    "{yaml}"
                );
            }
        }
    }

    #[tokio::test]
    async fn a_key_that_does_not_load_fails_the_call_until_it_is_fixed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (key, port) = (dir.path().join("key"), free_port());
        let (_, router) = serve(vec![mount(tunnelled(key.clone(), port), process(), check())]);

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
        // The listener goes with its aborted task.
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
            mount(configured(database, None, None), process(), check())
        };
        let mut answering = configured(sqlite_memory(), None, None);
        answering.id = "local".to_owned();
        let (_, stalled) = serve(vec![silent()]);
        let (both, _) = serve(vec![silent(), mount(answering, process(), check())]);
        let limit = Duration::from_secs(10);

        let failed = tokio::time::timeout(limit, read(&stalled, "SELECT 1")).await;
        let ready = tokio::time::timeout(Duration::from_secs(1), both.ping()).await;

        let failed = failed.expect("the call is bounded");
        assert_eq!(failed["isError"], true, "{failed}");
        assert_eq!(ready, Ok(true), "the other source answers");
    }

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
            ..bastion(None, local_port)
        });
        let tunnels = ssh.is_some();
        let check = check();
        let (server, router) = serve(vec![mount(
            configured(database, Some(privacy::Config::default()), ssh),
            process(),
            Arc::clone(&check),
        )]);

        let listed = call(&router, "tools/list", "{}").await;
        assert_eq!(listed["tools"].as_array().map(Vec::len), Some(3), "{listed}");
        assert!(free(local_port), "a listing starts no tunnel");
        assert!(check.observed().is_none(), "a listing connects to nothing");

        // A second open would fail on the tunnel's fixed port.
        let query = "SELECT id FROM users WHERE id = 1";
        let answers = tokio::join!(read(&router, query), read(&router, query));
        for answer in [answers.0, answers.1] {
            assert_eq!(answer["structuredContent"]["rows"][0]["id"], 1, "{answer}");
        }
        assert_eq!(free(local_port), !tunnels);
        assert!(check.observed().is_some(), "it connected");
        server.shutdown().await;
    }
}
