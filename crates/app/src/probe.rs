//! Health probes for the HTTP transport, and [`probe_source`].
//!
//! `/healthz` and `/readyz` are unauthenticated, so readiness bounds how
//! often and how long it reaches the database, and its bodies never carry a
//! failure cause.

use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use dbmcp_mcp::Mount;
use dbmcp_mysql::MysqlSource;
use dbmcp_policy::Privacy;
use dbmcp_postgres::PostgresSource;
use dbmcp_sql::support::Check;
use dbmcp_sqlite::SqliteSource;
use dbmcp_ssh::{Tunnel, TunnelHandle};
use dbmcp_types::Source;
use dbmcp_types::database::Backend;
use tokio::sync::{Mutex, oneshot, watch};
use tokio::time::Instant;
use tracing::warn;

use crate::phase::Status;
use crate::sources::{mode, ping_limit};

/// Boxed future resolving to whether the database is reachable.
pub(crate) type PingFuture = Pin<Box<dyn Future<Output = bool> + Send>>;

/// Readiness fails in every phase of `status` but serving, so orchestrators
/// stop routing before the pools drain.
pub(crate) fn router<F>(ping: F, status: watch::Receiver<Status>) -> axum::Router
where
    F: Fn() -> PingFuture + Send + Sync + 'static,
{
    axum::Router::new()
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .with_state(Readiness {
            ping: Arc::new(ping),
            status,
            last: Arc::new(Mutex::new(None)),
        })
}

async fn healthz() -> &'static str {
    "ok"
}

async fn readyz(State(readiness): State<Readiness>) -> (StatusCode, &'static str) {
    let phase = readiness.status.borrow().phase();
    if !phase.serves() {
        return (StatusCode::SERVICE_UNAVAILABLE, phase.as_str());
    }
    if readiness.check().await {
        (StatusCode::OK, "ok")
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, "unavailable")
    }
}

/// A flood of probes costs at most one ping per [`Readiness::CACHE_TTL`].
#[derive(Clone)]
struct Readiness {
    ping: Arc<dyn Fn() -> PingFuture + Send + Sync>,
    status: watch::Receiver<Status>,
    last: Arc<Mutex<Option<(Instant, bool)>>>,
}

impl Readiness {
    /// How long a ping result answers later probes.
    const CACHE_TTL: Duration = Duration::from_secs(1);

    /// Upper bound on a single ping, independent of database timeouts.
    const DEADLINE: Duration = Duration::from_secs(2);

    async fn check(&self) -> bool {
        // Holding the lock across the ping makes concurrent probes wait
        // for it and then read its cached result.
        let mut last = self.last.lock().await;
        if let Some((at, ready)) = *last
            && at.elapsed() < Self::CACHE_TTL
        {
            return ready;
        }
        let ready = tokio::time::timeout(Self::DEADLINE, (self.ping)())
            .await
            .unwrap_or(false);
        *last = Some((Instant::now(), ready));
        ready
    }
}

/// Why [`probe_source`] failed; value-free, so it may be shown to the caller.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ProbeError {
    /// No credentials or an unusable key; the log says which.
    #[error("the SSH tunnel could not start")]
    Ssh,
    /// No answer in time, or a refused login; an unreachable bastion counts too.
    #[error("the database did not answer")]
    Unreachable,
}

impl ProbeError {
    /// The kind, for a log or an API.
    #[must_use]
    pub const fn kind(self) -> &'static str {
        match self {
            Self::Ssh => "ssh",
            Self::Unreachable => "unreachable",
        }
    }
}

/// Connects to `source` as its first call would, without serving it.
///
/// Opens its own SSH tunnel and connection, runs `SELECT 1` within
/// `database.connection_timeout` (10 seconds when unset), and closes both in
/// the background, also when the returned future is dropped.
///
/// Only the connection is tested: `privacy` is ignored, and so is
/// `ssh.local_port`, which the running source may hold. Under
/// `ssh.strict_host_key_checking: accept-new` an unknown bastion's key is
/// added to `known_hosts`, as when serving.
///
/// It connects wherever `source` points and sends the credentials there. A
/// caller that takes drafts from users must allow only those who may edit
/// sources, limit how many probes run at once, and never fill a stored secret
/// into a draft whose host, port or tunnel changed. Load drafts through
/// [`Drafts`](crate::Drafts): it refuses a PostgreSQL host name that the
/// `PGHOSTADDR` environment variable would override, which this does not check.
///
/// # Errors
///
/// [`ProbeError::Ssh`] if the tunnel cannot start, [`ProbeError::Unreachable`]
/// if the database does not answer.
///
/// # Panics
///
/// Panics outside a Tokio runtime, or if the key-loading task panics.
pub async fn probe_source(source: &Source) -> Result<(), ProbeError> {
    probe(source, dbmcp_sql::GRACE).await
}

async fn probe(source: &Source, grace: Duration) -> Result<(), ProbeError> {
    let limit = ping_limit(source);
    let mut draft = source.clone();
    if let Some(ssh) = &mut draft.ssh {
        ssh.local_port = None;
    }
    // End a probe nobody waits for any more, whether it hangs in the connect or after it.
    draft.database.connection_timeout = Some(limit.as_secs());
    draft.database.query_timeout = limit.as_secs();

    // Outside the limit: only local work; the ping reaches the bastion.
    let tunnel = match &draft.ssh {
        None => None,
        Some(ssh) => match Tunnel::start(ssh, &draft.database.host, draft.database.port).await {
            Ok(tunnel) => Some(tunnel),
            Err(error) => {
                warn!(source = %draft.id, "source probe failed: {error}");
                return Err(ProbeError::Ssh);
            }
        },
    };
    let (sender, answer) = oneshot::channel();
    // Own task, so a timeout or a dropped caller neither cuts the connect nor skips the close.
    tokio::spawn(async move {
        let check = Arc::new(Check::new(Some(draft.id.as_str().into())));
        draft.database.tunnel = tunnel.as_ref().map(TunnelHandle::local_addr);
        let mount = mount(&draft, check, grace);
        sender.send(mount.ping().await).ok();
        // Pool before tunnel: it connects through it.
        mount.shutdown().await;
        drop(tunnel);
    });
    match tokio::time::timeout(limit, answer).await {
        Ok(Ok(true)) => Ok(()),
        _ => Err(ProbeError::Unreachable),
    }
}

fn mount(draft: &Source, check: Arc<Check>, grace: Duration) -> Mount {
    let (id, database, mode) = (draft.id.clone(), &draft.database, mode(draft));
    let privacy = Privacy::default();
    match database.backend {
        Backend::Sqlite => Mount::new(id, SqliteSource::new(database, privacy, mode, check).with_grace(grace)),
        Backend::Postgres => Mount::new(
            id,
            PostgresSource::new(database, privacy, mode, check).with_grace(grace),
        ),
        Backend::Mysql | Backend::Mariadb => {
            Mount::new(id, MysqlSource::new(database, privacy, mode, check).with_grace(grace))
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use dbmcp_types::{database, ssh};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::time::timeout;
    use tower::ServiceExt;

    use crate::phase::{self, Phase};
    use crate::sources::tests::{configured, sqlite_memory};

    /// The router's status starts at serving.
    fn scripted(ready: bool, delay: Duration) -> (axum::Router, Arc<AtomicUsize>, watch::Sender<Status>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let status = watch::Sender::new(Status::STARTING);
        phase::enter(&status, Phase::Serving);
        let counter = calls.clone();
        let ping = move || -> PingFuture {
            counter.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                tokio::time::sleep(delay).await;
                ready
            })
        };
        (router(ping, status.subscribe()), calls, status)
    }

    async fn get(router: &axum::Router, uri: &str) -> (StatusCode, String) {
        let request = Request::builder().uri(uri).body(Body::empty()).expect("build request");
        let response = router.clone().oneshot(request).await.expect("oneshot");
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1024).await.expect("body bytes");
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    #[tokio::test(start_paused = true)]
    async fn healthz_answers_ok() {
        let (router, calls, _status) = scripted(false, Duration::ZERO);
        assert_eq!(get(&router, "/healthz").await, (StatusCode::OK, "ok".into()));
        assert_eq!(calls.load(Ordering::SeqCst), 0, "liveness never pings");
    }

    #[tokio::test(start_paused = true)]
    async fn readyz_mirrors_ping() {
        let (ready, _, _status) = scripted(true, Duration::ZERO);
        assert_eq!(get(&ready, "/readyz").await, (StatusCode::OK, "ok".into()));
        let (down, _, _status) = scripted(false, Duration::ZERO);
        assert_eq!(
            get(&down, "/readyz").await,
            (StatusCode::SERVICE_UNAVAILABLE, "unavailable".into())
        );
    }

    #[tokio::test(start_paused = true)]
    async fn readyz_fails_when_ping_exceeds_deadline() {
        let (router, _, _status) = scripted(true, Duration::from_secs(5));
        let start = Instant::now();
        assert_eq!(get(&router, "/readyz").await.0, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(start.elapsed(), Readiness::DEADLINE);
    }

    #[tokio::test(start_paused = true)]
    async fn concurrent_probes_share_one_ping() {
        let (router, calls, _status) = scripted(true, Duration::from_millis(100));
        let mut probes = tokio::task::JoinSet::new();
        for _ in 0..10 {
            let router = router.clone();
            probes.spawn(async move { get(&router, "/readyz").await.0 });
        }
        while let Some(status) = probes.join_next().await {
            assert_eq!(status.expect("probe task"), StatusCode::OK);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn result_is_reused_until_ttl_expires() {
        let (router, calls, _status) = scripted(true, Duration::ZERO);
        get(&router, "/readyz").await;
        get(&router, "/readyz").await;
        assert_eq!(calls.load(Ordering::SeqCst), 1, "fresh result answers without a ping");
        tokio::time::advance(Readiness::CACHE_TTL).await;
        get(&router, "/readyz").await;
        assert_eq!(calls.load(Ordering::SeqCst), 2, "expired result triggers a new ping");
    }

    /// Answers `/readyz` once `status` is in `phase`; returns the ping count beside the answer.
    async fn readyz_in(phase: Phase) -> ((StatusCode, String), usize) {
        let (router, calls, status) = scripted(true, Duration::ZERO);
        phase::enter(&status, phase);
        (get(&router, "/readyz").await, calls.load(Ordering::SeqCst))
    }

    #[tokio::test(start_paused = true)]
    async fn readyz_while_starting_answers_starting_without_a_ping() {
        assert_eq!(
            readyz_in(Phase::Starting).await,
            ((StatusCode::SERVICE_UNAVAILABLE, "starting".into()), 0)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn readyz_while_stopping_answers_stopping_without_a_ping() {
        assert_eq!(
            readyz_in(Phase::Stopping).await,
            ((StatusCode::SERVICE_UNAVAILABLE, "stopping".into()), 0)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn readyz_once_stopped_answers_stopped_without_a_ping() {
        assert_eq!(
            readyz_in(Phase::Stopped).await,
            ((StatusCode::SERVICE_UNAVAILABLE, "stopped".into()), 0)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn readyz_once_failed_answers_failed_without_a_ping() {
        assert_eq!(
            readyz_in(Phase::Failed).await,
            ((StatusCode::SERVICE_UNAVAILABLE, "failed".into()), 0)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_shutdown_answers_stopping_before_the_cached_ping_expires() {
        let (router, calls, status) = scripted(true, Duration::ZERO);
        assert_eq!(get(&router, "/readyz").await, (StatusCode::OK, "ok".into()));

        phase::enter(&status, Phase::Stopping);

        assert_eq!(
            get(&router, "/readyz").await,
            (StatusCode::SERVICE_UNAVAILABLE, "stopping".into())
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    fn sqlite(name: &str) -> Source {
        let database = database::Config {
            name: Some(name.to_owned()),
            ..sqlite_memory()
        };
        configured("sales", database, None, None)
    }

    #[tokio::test]
    async fn a_database_that_answers_passes() {
        assert_eq!(probe_source(&sqlite(":memory:")).await, Ok(()));
    }

    #[tokio::test]
    async fn a_database_that_does_not_open_is_unreachable() {
        let source = sqlite("/nonexistent-dbmcp-dir/sales.db");
        assert_eq!(probe_source(&source).await, Err(ProbeError::Unreachable));
    }

    fn postgres(port: u16) -> Source {
        let database = database::Config {
            backend: database::Backend::Postgres,
            host: "127.0.0.1".to_owned(),
            port,
            connection_timeout: Some(1),
            ..database::Config::default()
        };
        configured("sales", database, None, None)
    }

    pub(crate) fn bastion(password: Option<&str>, local_port: Option<u16>) -> ssh::Config {
        ssh::Config {
            host: "bastion.invalid".to_owned(),
            port: ssh::Config::DEFAULT_PORT,
            user: "ops".to_owned(),
            password: password.map(Into::into),
            key: None,
            key_passphrase: None,
            known_hosts: None,
            strict_host_key_checking: ssh::StrictHostKeyChecking::Yes,
            keepalive_interval: Duration::from_secs(ssh::Config::DEFAULT_KEEPALIVE_INTERVAL_SECS),
            local_port,
        }
    }

    /// Accepts connections and never answers, as a firewalled or wrong service does.
    async fn silent() -> (TcpListener, u16) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("local address").port();
        (listener, port)
    }

    async fn closed(mut stream: TcpStream) {
        let mut sink = Vec::new();
        timeout(Duration::from_secs(10), stream.read_to_end(&mut sink))
            .await
            .expect("the probe closes its connection")
            .ok();
    }

    #[tokio::test]
    async fn a_silent_database_is_unreachable_and_its_connection_closes() {
        let (listener, port) = silent().await;
        let source = postgres(port);

        let (probed, accepted) = tokio::join!(
            timeout(Duration::from_secs(5), probe_source(&source)),
            listener.accept()
        );

        assert_eq!(probed.expect("the probe is bounded"), Err(ProbeError::Unreachable));
        closed(accepted.expect("a connection").0).await;
    }

    #[tokio::test]
    async fn a_database_silent_after_the_login_closes_without_a_query_timeout() {
        // The close comes at the probe's limit plus the backstop grace.
        let (listener, port) = silent().await;
        let mut source = postgres(port);
        source.database.readonly = false;
        source.database.query_timeout = 0;

        let login = async {
            let mut stream = listener.accept().await.expect("a connection").0;
            // Refuses TLS, then lets anyone in: AuthenticationOk, ReadyForQuery.
            let length = stream.read_u32().await.expect("a message");
            let mut message = vec![0; length as usize - 4];
            stream.read_exact(&mut message).await.expect("its body");
            if length == 8 {
                stream.write_all(b"N").await.expect("refuse TLS");
                let length = stream.read_u32().await.expect("a startup message");
                message.resize(length as usize - 4, 0);
                stream.read_exact(&mut message).await.expect("its body");
            }
            stream
                .write_all(b"R\0\0\0\x08\0\0\0\0Z\0\0\0\x05I")
                .await
                .expect("accept the login");
            stream
        };
        let (probed, stream) = tokio::join!(probe(&source, Duration::from_millis(200)), login);

        assert_eq!(probed, Err(ProbeError::Unreachable));
        closed(stream).await;
    }

    #[tokio::test]
    async fn a_caller_that_stops_waiting_does_not_cut_the_connect() {
        let (listener, port) = silent().await;
        let source = postgres(port);

        let mut stream = tokio::select! {
            accepted = listener.accept() => accepted.expect("a connection").0,
            probed = probe_source(&source) => panic!("answered: {probed:?}"),
        };

        // The connect goes on: its first message arrives, and the end only at its own timeout.
        let mut message = [0; 8];
        stream.read_exact(&mut message).await.expect("the connect goes on");
        let early = timeout(Duration::from_millis(300), stream.read_u8()).await;
        assert!(early.is_err(), "the connect was cut: {early:?}");
        closed(stream).await;
    }

    #[tokio::test]
    async fn a_tunnel_without_credentials_fails_as_ssh() {
        let mut source = postgres(5432);
        source.ssh = Some(bastion(None, None));
        assert_eq!(probe_source(&source).await, Err(ProbeError::Ssh));
    }

    #[tokio::test]
    async fn a_tunnel_port_held_by_the_running_source_does_not_fail_the_probe() {
        let (_running, port) = silent().await;
        let mut source = postgres(5432);
        source.ssh = Some(bastion(Some("secret"), Some(port)));
        // Past the tunnel's bind: only the bastion does not answer.
        assert_eq!(probe_source(&source).await, Err(ProbeError::Unreachable));
    }
}
