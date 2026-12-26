//! Health probes for the HTTP transport, and [`probe_source`].
//!
//! Serves `GET /healthz` (liveness) and `GET /readyz` (readiness) for
//! Kubernetes probes, load balancers, and gateways. The probes are
//! unauthenticated, so readiness bounds how often and how long it reaches
//! the database, and its bodies never carry a failure cause.
//!
//! [`probe_source`] tells whether one source would answer, without serving it.

use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use dbmcp_policy::Privacy;
use dbmcp_sql::support::Check;
use dbmcp_ssh::Tunnel;
use dbmcp_types::Source;
use tokio::sync::{Mutex, oneshot};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tracing::warn;

use crate::sources;

/// Boxed future resolving to whether the database is reachable.
pub(crate) type PingFuture = Pin<Box<dyn Future<Output = bool> + Send>>;

/// Builds the router serving `/healthz` and `/readyz`.
///
/// `ping` checks the database; it is called at most once a second and
/// cut off after two seconds, whatever the database timeouts.
/// Readiness fails once `shutdown` is cancelled, so orchestrators stop
/// routing before the pools drain.
pub(crate) fn router<F>(ping: F, shutdown: CancellationToken) -> axum::Router
where
    F: Fn() -> PingFuture + Send + Sync + 'static,
{
    axum::Router::new()
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .with_state(Readiness {
            ping: Arc::new(ping),
            shutdown,
            last: Arc::new(Mutex::new(None)),
        })
}

/// Liveness probe: answers `200 ok` while the process serves requests.
async fn healthz() -> &'static str {
    "ok"
}

/// Readiness probe: `200 ok` when the database answers, else `503`.
async fn readyz(State(readiness): State<Readiness>) -> (StatusCode, &'static str) {
    if readiness.check().await {
        (StatusCode::OK, "ok")
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, "unavailable")
    }
}

/// Shared, rate-limited readiness check behind [`readyz`].
///
/// Concurrent requests share one in-flight ping and reuse its result
/// for [`Readiness::CACHE_TTL`], so a flood costs at most one database
/// query per window.
#[derive(Clone)]
struct Readiness {
    ping: Arc<dyn Fn() -> PingFuture + Send + Sync>,
    shutdown: CancellationToken,
    last: Arc<Mutex<Option<(Instant, bool)>>>,
}

impl Readiness {
    /// How long a ping result answers later probes.
    const CACHE_TTL: Duration = Duration::from_secs(1);

    /// Upper bound on a single ping, independent of database timeouts.
    const DEADLINE: Duration = Duration::from_secs(2);

    async fn check(&self) -> bool {
        if self.shutdown.is_cancelled() {
            return false;
        }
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
    /// The SSH tunnel could not start: no credentials or an unusable key; the log says which.
    #[error("the SSH tunnel could not start")]
    Ssh,
    /// The database did not answer in time, or refused the login; a bastion
    /// that cannot be reached counts too.
    #[error("the database did not answer")]
    Unreachable,
}

impl ProbeError {
    /// The kind, spelled as in [`ReloadOutcome::Refused`](crate::ReloadOutcome::Refused).
    #[must_use]
    pub const fn kind(self) -> &'static str {
        match self {
            Self::Ssh => "ssh",
            Self::Unreachable => "unreachable",
        }
    }
}

/// Connects to `source` as a hotreload would, without serving it.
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
/// into a draft whose host, port or tunnel changed.
///
/// # Errors
///
/// [`ProbeError::Ssh`] if the tunnel cannot start, [`ProbeError::Unreachable`]
/// if the database does not answer.
///
/// # Panics
///
/// Panics outside a Tokio runtime.
pub async fn probe_source(source: &Source) -> Result<(), ProbeError> {
    let limit = sources::ping_limit(source);
    let mut draft = source.clone();
    if let Some(ssh) = &mut draft.ssh {
        ssh.local_port = None;
    }
    // End a probe nobody waits for any more, whether it hangs in the connect or after it.
    draft.database.connection_timeout = Some(limit.as_secs());
    draft.database.query_timeout = limit.as_secs();

    let (started, start) = oneshot::channel();
    let (sender, answer) = oneshot::channel();
    // Own task, so a timeout or a dropped caller neither cuts the connect nor skips the close.
    tokio::spawn(async move {
        let tunnel = match &draft.ssh {
            None => None,
            Some(ssh) => match Tunnel::start(ssh, &draft.database.host, draft.database.port).await {
                Ok(tunnel) => Some(tunnel),
                Err(error) => {
                    warn!(source = %draft.id, "source probe failed: {error}");
                    started.send(Err(ProbeError::Ssh)).ok();
                    return;
                }
            },
        };
        started.send(Ok(())).ok();
        let check = Arc::new(Check::new(Some(draft.id.as_str().into())));
        let mount = sources::mount(&draft, Privacy::default(), check, tunnel.as_ref());
        let answered = mount.ping().await;
        sender.send(answered.then_some(()).ok_or(ProbeError::Unreachable)).ok();
        // Pool before tunnel: it connects through it.
        mount.shutdown().await;
        drop(tunnel);
    });
    // The limit covers the ping alone, as in a hotreload: reading the key is not the database's time.
    match start.await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => return Err(error),
        // The tunnel's start panicked.
        Err(_) => return Err(ProbeError::Ssh),
    }
    match tokio::time::timeout(limit, answer).await {
        Ok(Ok(probed)) => probed,
        // Too late, or the ping panicked.
        Ok(Err(_)) | Err(_) => Err(ProbeError::Unreachable),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use dbmcp_types::{database, ssh};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::time::timeout;
    use tower::ServiceExt;

    /// Returns a probe router whose ping sleeps `delay`, answers `ready`, and counts calls.
    fn scripted(ready: bool, delay: Duration) -> (axum::Router, Arc<AtomicUsize>, CancellationToken) {
        let calls = Arc::new(AtomicUsize::new(0));
        let shutdown = CancellationToken::new();
        let counter = calls.clone();
        let ping = move || -> PingFuture {
            counter.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                tokio::time::sleep(delay).await;
                ready
            })
        };
        (router(ping, shutdown.clone()), calls, shutdown)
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
        let (router, calls, _shutdown) = scripted(false, Duration::ZERO);
        assert_eq!(get(&router, "/healthz").await, (StatusCode::OK, "ok".into()));
        assert_eq!(calls.load(Ordering::SeqCst), 0, "liveness never pings");
    }

    #[tokio::test(start_paused = true)]
    async fn readyz_mirrors_ping() {
        let (ready, _, _shutdown) = scripted(true, Duration::ZERO);
        assert_eq!(get(&ready, "/readyz").await, (StatusCode::OK, "ok".into()));
        let (down, _, _shutdown) = scripted(false, Duration::ZERO);
        assert_eq!(
            get(&down, "/readyz").await,
            (StatusCode::SERVICE_UNAVAILABLE, "unavailable".into())
        );
    }

    #[tokio::test(start_paused = true)]
    async fn readyz_fails_when_ping_exceeds_deadline() {
        let (router, _, _shutdown) = scripted(true, Duration::from_secs(5));
        let start = Instant::now();
        assert_eq!(get(&router, "/readyz").await.0, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(start.elapsed(), Readiness::DEADLINE);
    }

    #[tokio::test(start_paused = true)]
    async fn concurrent_probes_share_one_ping() {
        let (router, calls, _shutdown) = scripted(true, Duration::from_millis(100));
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
        let (router, calls, _shutdown) = scripted(true, Duration::ZERO);
        get(&router, "/readyz").await;
        get(&router, "/readyz").await;
        assert_eq!(calls.load(Ordering::SeqCst), 1, "fresh result answers without a ping");
        tokio::time::advance(Readiness::CACHE_TTL).await;
        get(&router, "/readyz").await;
        assert_eq!(calls.load(Ordering::SeqCst), 2, "expired result triggers a new ping");
    }

    #[tokio::test(start_paused = true)]
    async fn readyz_fails_once_shutdown_starts() {
        let (router, calls, shutdown) = scripted(true, Duration::ZERO);
        shutdown.cancel();
        assert_eq!(get(&router, "/readyz").await.0, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(calls.load(Ordering::SeqCst), 0, "shutdown answers without a ping");
    }

    fn draft(database: database::Config) -> Source {
        Source {
            id: "sales".to_owned(),
            database,
            privacy: None,
            ssh: None,
        }
    }

    fn sqlite(name: &str) -> Source {
        draft(database::Config {
            backend: database::Backend::Sqlite,
            name: Some(name.to_owned()),
            ..database::Config::default()
        })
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

    /// PostgreSQL on `port`, giving up after a second.
    fn postgres(port: u16) -> Source {
        draft(database::Config {
            backend: database::Backend::Postgres,
            host: "127.0.0.1".to_owned(),
            port,
            connection_timeout: Some(1),
            ..database::Config::default()
        })
    }

    fn bastion(password: Option<&str>, local_port: Option<u16>) -> ssh::Config {
        ssh::Config {
            host: "bastion.invalid".to_owned(),
            port: 22,
            user: "ops".to_owned(),
            password: password.map(Into::into),
            key: None,
            key_passphrase: None,
            known_hosts: None,
            strict_host_key_checking: ssh::StrictHostKeyChecking::Yes,
            keepalive_interval: Duration::from_secs(30),
            local_port,
        }
    }

    /// Accepts connections and never answers, as a firewalled or wrong service does.
    async fn silent() -> (TcpListener, u16) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("local address").port();
        (listener, port)
    }

    /// Reads until the peer closes its end.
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
        let (probed, stream) = tokio::join!(probe_source(&source), login);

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
