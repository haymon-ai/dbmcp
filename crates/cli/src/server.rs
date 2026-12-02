//! Server construction and process lifecycle helpers.
//!
//! [`serve`] maps the configured [`database::Backend`] onto the matching
//! concrete adapter, tunnelling through SSH when configured, and runs it
//! over the selected transport until shutdown. [`shutdown_signal`] resolves
//! on the first shutdown signal; the same signal again exits at once.

use std::io::Write as _;
use std::time::Duration;

use dbmcp_mysql::MysqlHandler;
use dbmcp_postgres::PostgresHandler;
use dbmcp_server::{ErrorContext, Server};
use dbmcp_sql::{error_kind, support};
use dbmcp_sqlite::SqliteHandler;
use dbmcp_ssh::{Tunnel, TunnelHandle};
use dbmcp_telemetry::{ExitReason, Telemetry};
use dbmcp_types::{Config, Transport, database, privacy};
use tracing::{info, warn};

use crate::answer;
use crate::diagnostic::Report;
use crate::error::{Error, ErrorKind};
use crate::{http, stdio};

/// The time a stop request allows before a hard kill (Docker's default).
const STOP_TIMEOUT: Duration = Duration::from_secs(10);

/// How long open HTTP connections may drain after a shutdown signal.
pub(crate) const DRAIN_TIMEOUT: Duration = Duration::from_secs(4);

/// How long closing the connection pools may take at shutdown.
///
/// A connection still running a statement is waited for; cancelled tool
/// calls usually release theirs first.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(3);

/// Unbudgeted teardown after the last step: drops, runtime shutdown, exit.
const HEADROOM: Duration = Duration::from_millis(500);

// Drain, then pools beside telemetry, then teardown, all inside the stop timeout.
const _: () = assert!(
    DRAIN_TIMEOUT.as_millis() + Telemetry::SHUTDOWN_BOUND.as_millis() + HEADROOM.as_millis()
        <= STOP_TIMEOUT.as_millis()
);
const _: () =
    assert!(DRAIN_TIMEOUT.as_millis() + CLOSE_TIMEOUT.as_millis() + HEADROOM.as_millis() <= STOP_TIMEOUT.as_millis());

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
/// left alone. The pools and telemetry shut down on every exit path once
/// the transport stops, including when it fails.
///
/// # Errors
///
/// Returns [`ErrorKind::Ssh`] when the SSH tunnel cannot start,
/// [`ErrorKind::Privacy`] when a handler fails to initialise (e.g. a
/// fail-closed NER model load), [`ErrorKind::Bind`] when the HTTP listener
/// cannot bind, and the transport's error when it fails to start or serve.
///
/// # Panics
///
/// Never in practice: the HTTP config is always built alongside the
/// `http` transport.
#[allow(clippy::result_large_err)]
pub(crate) async fn serve(config: &Config) -> Result<(), Error> {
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
            let reason = exit_reason_of(&error);
            // Answer the stdio handshake while telemetry closes, so the
            // reply is not held up by its export.
            let report = (config.transport == Transport::Stdio && !answer::stdin_is_terminal())
                .then(|| Report::init(&error, config))
                .flatten();
            let answered = report.is_some();
            // stderr first: a client may end the process once it has the
            // answer, which points to the server log.
            if answered {
                answer::print(&error);
            }
            let respond = async move {
                if let Some(report) = report {
                    let message = report.render(answer::home().as_deref());
                    let _ = tokio::task::spawn_blocking(move || answer::respond_until_done(&message)).await;
                }
            };
            tokio::join!(telemetry.shutdown(reason), respond);
            return Err(Error { kind: error, answered });
        }
    };

    // Installed before the transport starts, so a signal never takes the
    // OS default once a client can talk to the server.
    let signal = shutdown_signal();
    let result = match config.transport {
        Transport::Stdio => stdio::serve(server.clone(), signal).await,
        Transport::Http => {
            let http_config = config
                .http
                .as_ref()
                .expect("http config is built when transport is http");
            http::serve(server.clone(), http_config, signal).await
        }
    };

    let close = async {
        if tokio::time::timeout(CLOSE_TIMEOUT, server.shutdown()).await.is_ok() {
            info!("All connection pools closed.");
        } else {
            warn!("connection pools still busy {CLOSE_TIMEOUT:?} after shutdown began; leaving them");
        }
    };
    tokio::join!(telemetry.shutdown(exit_reason(&result)), close);
    // Pools close through the tunnel, so the server goes first.
    drop(server);
    drop(tunnel);
    Ok(result?)
}

/// Classifies how [`serve`] ended as a closed `dbmcp.exit.reason`.
const fn exit_reason(ended: &Result<(), ErrorKind>) -> ExitReason {
    match ended {
        Ok(()) => ExitReason::Stopped,
        Err(error) => exit_reason_of(error),
    }
}

/// Classifies a failure as a closed `dbmcp.exit.reason`.
const fn exit_reason_of(error: &ErrorKind) -> ExitReason {
    match error {
        ErrorKind::Ssh(_) => ExitReason::Ssh,
        ErrorKind::Privacy(_) => ExitReason::Privacy,
        ErrorKind::Bind(_) => ExitReason::Bind,
        ErrorKind::Transport(_) => ExitReason::Transport,
        ErrorKind::Io(_)
        | ErrorKind::Environment(_)
        | ErrorKind::Task(_)
        | ErrorKind::Arguments(_)
        | ErrorKind::Config(_) => ExitReason::Other,
    }
}

/// Starts the SSH tunnel when configured and builds the backend adapter over it.
#[allow(clippy::result_large_err)]
async fn connect(config: &Config) -> Result<(Option<TunnelHandle>, Server), ErrorKind> {
    let Some(ssh) = &config.ssh else {
        return Ok((None, build_server(&config.database, config.privacy.as_ref())?));
    };
    let tunnel = Tunnel::start(ssh, &config.database.host, config.database.port)
        .await
        .map_err(ErrorKind::Ssh)?;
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
    handler.map(Into::into).map_err(|e| ErrorKind::Privacy(e.to_string()))
}

/// Installs the shutdown signal handlers and returns a future resolving on the first.
///
/// On Unix it listens for `SIGINT`, `SIGTERM`, and `SIGHUP`, each unless
/// ignored at startup (e.g. under `nohup`). Once the first signal arrives,
/// the same signal again exits the process at once with `128 + signal`,
/// skipping the rest of the shutdown; a different signal is ignored.
///
/// # Panics
///
/// Panics if a handler cannot be installed, e.g. outside a Tokio runtime.
#[cfg(unix)]
fn shutdown_signal() -> impl Future<Output = ()> + Send + 'static {
    use tokio::signal::unix::SignalKind;

    let mut listeners: Vec<Listener> = [
        (SignalKind::interrupt(), "SIGINT"),
        (SignalKind::terminate(), "SIGTERM"),
        (SignalKind::hangup(), "SIGHUP"),
    ]
    .into_iter()
    .filter_map(|(kind, name)| Listener::install(kind, name))
    .collect();
    async move {
        let first = next_signal(&mut listeners).await;
        let (name, number) = (first.name, first.number);
        info!("{name} received, shutting down...");
        tokio::spawn(async move {
            loop {
                let next = next_signal(&mut listeners).await;
                if next.number == number {
                    warn!("{name} received again, exiting at once");
                    std::process::exit(128 + number);
                }
                info!("{} received during shutdown, ignored", next.name);
            }
        });
    }
}

/// One installed Unix signal handler.
#[cfg(unix)]
struct Listener {
    signal: tokio::signal::unix::Signal,
    name: &'static str,
    number: i32,
}

#[cfg(unix)]
impl Listener {
    /// Installs a handler for `kind`, unless `kind` was ignored at startup.
    fn install(kind: tokio::signal::unix::SignalKind, name: &'static str) -> Option<Self> {
        let number = kind.as_raw_value();
        // Read before installing the handler, which would replace it.
        if ignored(number) {
            return None;
        }
        let signal = tokio::signal::unix::signal(kind)
            .unwrap_or_else(|error| panic!("failed to install {name} handler: {error}"));
        Some(Self { signal, name, number })
    }
}

/// Resolves on the next signal any of `listeners` receives; never without one.
#[cfg(unix)]
async fn next_signal(listeners: &mut [Listener]) -> &Listener {
    let index = std::future::poll_fn(|cx| {
        listeners
            .iter_mut()
            .position(|listener| listener.signal.poll_recv(cx).is_ready())
            .map_or(std::task::Poll::Pending, std::task::Poll::Ready)
    })
    .await;
    &listeners[index]
}

/// Returns whether `signal`'s inherited disposition is `SIG_IGN`.
#[cfg(unix)]
fn ignored(signal: libc::c_int) -> bool {
    let mut old = std::mem::MaybeUninit::<libc::sigaction>::zeroed();
    // SAFETY: with a null new action, `sigaction` only writes the current
    // disposition into `old`, which is valid for writes. Should the call
    // fail, `old` stays all zeroes, a valid `sigaction` reading `SIG_DFL`.
    let old = unsafe {
        libc::sigaction(signal, std::ptr::null(), old.as_mut_ptr());
        old.assume_init()
    };
    old.sa_sigaction == libc::SIG_IGN
}

/// Installs the console event handlers and returns a future resolving on the first.
///
/// It listens for Ctrl-C, Ctrl-Break,
/// a closing console window, logoff, and system shutdown; Windows ends the
/// process about 5 seconds after a close, logoff, or shutdown event. Once
/// the first event arrives, the same event again exits the process at once
/// with code 1, skipping the rest of the shutdown; a different one is ignored.
///
/// # Panics
///
/// Panics if a handler cannot be installed, e.g. outside a Tokio runtime.
#[cfg(not(unix))]
fn shutdown_signal() -> impl Future<Output = ()> + Send + 'static {
    use tokio::signal::windows;

    let mut events = ConsoleEvents {
        ctrl_c: windows::ctrl_c().expect("failed to install Ctrl-C handler"),
        ctrl_break: windows::ctrl_break().expect("failed to install Ctrl-Break handler"),
        close: windows::ctrl_close().expect("failed to install console close handler"),
        logoff: windows::ctrl_logoff().expect("failed to install logoff handler"),
        shutdown: windows::ctrl_shutdown().expect("failed to install system shutdown handler"),
    };
    async move {
        let first = events.next().await;
        info!("{first} received, shutting down...");
        tokio::spawn(async move {
            loop {
                let next = events.next().await;
                if next == first {
                    warn!("{first} received again, exiting at once");
                    std::process::exit(1);
                }
                info!("{next} received during shutdown, ignored");
            }
        });
    }
}

/// The installed Windows console event handlers.
#[cfg(not(unix))]
struct ConsoleEvents {
    ctrl_c: tokio::signal::windows::CtrlC,
    ctrl_break: tokio::signal::windows::CtrlBreak,
    close: tokio::signal::windows::CtrlClose,
    logoff: tokio::signal::windows::CtrlLogoff,
    shutdown: tokio::signal::windows::CtrlShutdown,
}

#[cfg(not(unix))]
impl ConsoleEvents {
    /// Resolves on the next console event, naming it.
    async fn next(&mut self) -> &'static str {
        std::future::poll_fn(|cx| {
            use std::task::Poll;

            if self.ctrl_c.poll_recv(cx).is_ready() {
                Poll::Ready("Ctrl-C")
            } else if self.ctrl_break.poll_recv(cx).is_ready() {
                Poll::Ready("Ctrl-Break")
            } else if self.close.poll_recv(cx).is_ready() {
                Poll::Ready("console close")
            } else if self.logoff.poll_recv(cx).is_ready() {
                Poll::Ready("logoff")
            } else if self.shutdown.poll_recv(cx).is_ready() {
                Poll::Ready("system shutdown")
            } else {
                Poll::Pending
            }
        })
        .await
    }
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
    fn each_serve_ending_maps_to_its_exit_reason() {
        use dbmcp_telemetry::ExitReason;

        use super::exit_reason;
        use crate::error::ErrorKind;

        let bind = std::io::Error::from(std::io::ErrorKind::AddrInUse);
        let transport = rmcp::service::ServerInitializeError::ConnectionClosed("initialize request".into());
        let config = dbmcp_config::load(&dbmcp_config::LoadOptions {
            config_files: vec!["/nonexistent/dbmcp.yaml".into()],
            ..dbmcp_config::LoadOptions::default()
        })
        .expect_err("missing config file");
        let panicked = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime builds")
            .block_on(async { tokio::spawn(async { panic!("server task panics") }).await })
            .expect_err("the task panics");
        let cases = [
            (Ok(()), ExitReason::Stopped),
            (Err(ErrorKind::Task(panicked)), ExitReason::Other),
            (
                Err(ErrorKind::Ssh(dbmcp_ssh::SshError::MissingCredentials)),
                ExitReason::Ssh,
            ),
            (
                Err(ErrorKind::Privacy("model failed to load".into())),
                ExitReason::Privacy,
            ),
            (Err(ErrorKind::Bind(bind)), ExitReason::Bind),
            (Err(ErrorKind::Transport(transport)), ExitReason::Transport),
            (Err(ErrorKind::Config(config)), ExitReason::Other),
        ];
        for (ended, reason) in cases {
            assert_eq!(exit_reason(&ended), reason, "{ended:?}");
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
