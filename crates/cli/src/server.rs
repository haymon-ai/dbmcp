//! Server construction and process lifecycle helpers.
//!
//! [`serve`] maps the configured [`database::Backend`] onto the matching
//! concrete adapter, tunnelling through SSH when configured, and runs it
//! over the selected transport until shutdown.
//! [`shutdown_signal`] installs the signal handlers and resolves on
//! `SIGINT`, `SIGTERM`, or `SIGHUP` (unless inherited ignored, as under
//! `nohup`) on Unix, Ctrl-C on Windows; a second signal is ignored.

use std::io::Write as _;

use dbmcp_mysql::MysqlHandler;
use dbmcp_postgres::PostgresHandler;
use dbmcp_server::{ErrorContext, Server};
use dbmcp_sql::{error_kind, support};
use dbmcp_sqlite::SqliteHandler;
use dbmcp_ssh::{Tunnel, TunnelHandle};
use dbmcp_types::{Config, Transport, database, privacy};
use tracing::info;

use crate::error::ErrorKind;
use crate::{http, stdio};

/// Builds the [`Server`] for `config`, serves its transport, then closes the pools.
///
/// Does **not** establish a database connection up front. Each adapter
/// defers pool creation until the first tool invocation, allowing the MCP
/// server to start and respond to protocol messages even when the
/// database is unreachable. The caller is expected to pass a fully
/// validated [`Config`].
///
/// When `config.ssh` is set, starts the SSH tunnel first and points the
/// adapter at its loopback address. While the tunnel reports a failure,
/// tool errors caused by an unreachable database gain a
/// `(SSH tunnel: <cause>)` suffix before PII redaction; other errors are
/// left alone. The pools are shut down on every exit path once the
/// transport stops, including when it fails.
///
/// Telemetry's [`notice`](dbmcp_telemetry::Telemetry::notice) goes to stderr
/// at every log level; telemetry shuts down on every exit path.
///
/// # Errors
///
/// Returns [`ErrorKind::Init`] when the SSH tunnel cannot start or a
/// handler fails to initialise (e.g. a fail-closed NER model load), and
/// the transport's error when it fails to start or serve.
///
/// # Panics
///
/// Never in practice: the HTTP config is always built alongside the
/// `http` transport.
#[allow(clippy::result_large_err)]
pub(crate) async fn serve(config: &Config) -> Result<(), ErrorKind> {
    if config.database.read_only {
        info!("Server running in READ-ONLY mode. Write operations are disabled.");
    }

    let telemetry = dbmcp_telemetry::start(config, || {
        support::observed().map(|observed| dbmcp_telemetry::Server {
            line: observed.line.as_deref(),
            tier: observed.tier,
        })
    });
    // Bypass the subscriber so no log level hides the notice.
    let _ = writeln!(std::io::stderr().lock(), "{}", telemetry.notice());

    let (tunnel, server) = match connect(config).await {
        Ok(connected) => connected,
        Err(error) => {
            // A dropped provider would export without the shutdown bound.
            telemetry.shutdown().await;
            return Err(error);
        }
    };

    let result = match config.transport {
        Transport::Stdio => stdio::serve(server.clone()).await,
        Transport::Http => {
            let http_config = config
                .http
                .as_ref()
                .expect("http config is built when transport is http");
            http::serve(server.clone(), http_config).await
        }
    };

    tokio::join!(telemetry.shutdown(), server.shutdown());
    info!("All connection pools closed.");
    // Pools close through the tunnel, so the server goes first.
    drop(server);
    drop(tunnel);
    result
}

/// Starts the SSH tunnel when configured and builds the backend adapter over it.
#[allow(clippy::result_large_err)]
async fn connect(config: &Config) -> Result<(Option<TunnelHandle>, Server), ErrorKind> {
    let Some(ssh) = &config.ssh else {
        return Ok((None, build_server(&config.database, config.privacy.as_ref())?));
    };
    let tunnel = Tunnel::start(ssh, &config.database.host, config.database.port)
        .await
        .map_err(|e| ErrorKind::Init(e.to_string()))?;
    let local_addr = tunnel.local_addr();
    let mut tunnelled = config.database.clone();
    tunnelled.host = local_addr.ip().to_string();
    tunnelled.port = local_addr.port();
    let last_error = tunnel.last_error().clone();
    let context = ErrorContext::new(move |error| {
        (error_kind(error) == Some(dbmcp_sql::ErrorKind::Connection))
            .then(|| last_error.get())
            .flatten()
            .map(|cause| format!("SSH tunnel: {cause}"))
    });
    let server = build_server(&tunnelled, config.privacy.as_ref())?.with_error_context(context);
    Ok((Some(tunnel), server))
}

/// Builds the backend adapter selected by `database.backend`.
#[allow(clippy::result_large_err)]
pub(crate) fn build_server(
    database: &database::Config,
    privacy: Option<&privacy::Config>,
) -> Result<Server, ErrorKind> {
    match database.backend {
        database::Backend::Sqlite => init(SqliteHandler::new(database, privacy)),
        database::Backend::Postgres => init(PostgresHandler::new(database, privacy)),
        database::Backend::Mysql | database::Backend::Mariadb => init(MysqlHandler::new(database, privacy)),
    }
}

/// Maps a handler constructor result into a [`Server`], failing closed.
#[allow(clippy::result_large_err)]
fn init<H, E>(handler: Result<H, E>) -> Result<Server, ErrorKind>
where
    H: Into<Server>,
    E: std::fmt::Display,
{
    handler.map(Into::into).map_err(|e| ErrorKind::Init(e.to_string()))
}

/// Installs the shutdown signal handlers and returns a future resolving on the first.
///
/// Call it before the transport starts, so a signal never takes the OS
/// default once a client can talk to the server. On Unix it listens for
/// `SIGINT`, `SIGTERM` (sent by `docker stop`, `systemctl stop`, and
/// Kubernetes), and `SIGHUP` (sent when the terminal or host closes)
/// unless `SIGHUP` was ignored at startup, as `nohup` leaves it; on
/// Windows for Ctrl-C. The handlers stay installed after the first
/// signal, so a second one is ignored. Shared by both transports.
///
/// # Panics
///
/// Panics if a handler cannot be installed, e.g. outside a Tokio runtime.
#[cfg(unix)]
pub(crate) fn shutdown_signal() -> impl Future<Output = ()> + Send + 'static {
    use tokio::signal::unix::{SignalKind, signal};

    // Read before installing any handler, which would replace it.
    let hangup_ignored = hangup_ignored();
    let mut interrupt = signal(SignalKind::interrupt()).expect("failed to install SIGINT handler");
    let mut terminate = signal(SignalKind::terminate()).expect("failed to install SIGTERM handler");
    let mut hangup = (!hangup_ignored).then(|| signal(SignalKind::hangup()).expect("failed to install SIGHUP handler"));
    async move {
        let hangup = async {
            match &mut hangup {
                Some(hangup) => {
                    hangup.recv().await;
                }
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            _ = interrupt.recv() => info!("SIGINT received, shutting down..."),
            _ = terminate.recv() => info!("SIGTERM received, shutting down..."),
            () = hangup => info!("SIGHUP received, shutting down..."),
        }
    }
}

/// Installs the Ctrl-C handler and returns a future resolving on Ctrl-C.
///
/// Call it before the transport starts. The handler stays installed
/// after the first Ctrl-C, so a second one is ignored.
///
/// # Panics
///
/// Panics if the handler cannot be installed, e.g. outside a Tokio runtime.
#[cfg(not(unix))]
pub(crate) fn shutdown_signal() -> impl Future<Output = ()> + Send + 'static {
    let mut ctrl_c = tokio::signal::windows::ctrl_c().expect("failed to install Ctrl-C handler");
    async move {
        ctrl_c.recv().await;
        info!("Ctrl-C received, shutting down...");
    }
}

/// Returns whether `SIGHUP` is ignored, as `nohup` leaves it for its child.
#[cfg(unix)]
fn hangup_ignored() -> bool {
    let mut old = std::mem::MaybeUninit::<libc::sigaction>::zeroed();
    // SAFETY: with a null new action, `sigaction` only writes the current
    // disposition into `old`, which is valid for writes. Should the call
    // fail, `old` stays all zeroes, a valid `sigaction` reading `SIG_DFL`.
    let old = unsafe {
        libc::sigaction(libc::SIGHUP, std::ptr::null(), old.as_mut_ptr());
        old.assume_init()
    };
    old.sa_sigaction == libc::SIG_IGN
}

#[cfg(test)]
mod tests {
    use dbmcp_sql::ErrorKind;
    use dbmcp_telemetry::Outcome;

    /// The outcome each error kind must count as; a new kind fails to compile here.
    const fn counted(kind: ErrorKind) -> Outcome {
        match kind {
            ErrorKind::Refused => Outcome::Refused,
            ErrorKind::DbError => Outcome::DbError,
            ErrorKind::Timeout => Outcome::Timeout,
            ErrorKind::Connection => Outcome::Connection,
        }
    }

    #[test]
    fn every_error_kind_counts_as_its_outcome() {
        for kind in [
            ErrorKind::Refused,
            ErrorKind::DbError,
            ErrorKind::Timeout,
            ErrorKind::Connection,
        ] {
            assert_eq!(Outcome::from_kind(kind.as_str()), Some(counted(kind)), "{kind:?}");
        }
    }
}
