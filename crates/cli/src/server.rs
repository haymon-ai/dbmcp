//! Server construction and process lifecycle helpers.
//!
//! [`serve`] builds the [`Privacy`] state and the server [`Mode`], starts the SSH tunnel when
//! configured, maps the configured [`database::Backend`] onto its
//! `MysqlBackend`, `PostgresBackend` or `SqliteBackend`, and serves it over
//! the selected transport until the first shutdown signal from
//! [`dbmcp_shutdown::signal`].

use std::io::Write as _;
use std::time::Duration;

use dbmcp_mysql::MysqlBackend;
use dbmcp_policy::Privacy;
use dbmcp_postgres::PostgresBackend;
use dbmcp_server::{Backend, ErrorContext, Mode, Server, Timeout};
use dbmcp_sql::support;
use dbmcp_sqlite::SqliteBackend;
use dbmcp_ssh::{Tunnel, TunnelHandle};
use dbmcp_telemetry::{ExitReason, Outcome, Telemetry};
use dbmcp_types::{Config, Transport, database};
use tracing::{info, warn};

use crate::answer::Answer;
use crate::error::ErrorKind;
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

/// Serves `config`'s backend over its transport, then closes the pools.
///
/// Does **not** establish a database connection up front. Each adapter
/// defers pool creation until the first tool invocation, allowing the MCP
/// server to start and respond to protocol messages even when the
/// database is unreachable. The caller is expected to pass a fully
/// validated [`Config`].
///
/// Builds the [`Privacy`] state before the SSH tunnel, so a model that
/// does not load stops startup before any connection. The server
/// [`Mode`], which picks the tools and renders their texts, follows from
/// the database config and that state. When `config.ssh` is
/// set, it then starts the SSH tunnel and points the adapter at its
/// loopback address. While the tunnel reports a failure, tool errors
/// caused by an unreachable database gain a `(SSH tunnel: <cause>)` suffix
/// before PII redaction; other errors are left alone. The pools and
/// telemetry shut down on every exit path once the transport stops,
/// including when it fails.
///
/// # Errors
///
/// Returns [`ErrorKind::Privacy`] when the redactor cannot be built (e.g. a
/// fail-closed NER model load),
/// [`ErrorKind::Ssh`] when the SSH tunnel cannot start,
/// [`ErrorKind::Bind`] when the HTTP listener cannot bind, and the
/// transport's error when it fails to start or serve.
///
/// # Panics
///
/// Never in practice: the HTTP config is always built alongside the
/// `http` transport.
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
    if let Some(notice) = telemetry.notice() {
        let _ = writeln!(std::io::stderr().lock(), "{notice}");
    }

    let privacy = match Privacy::from_config(config.privacy.as_ref()) {
        Ok(privacy) => privacy,
        Err(error) => return fail(config, telemetry, ErrorKind::Privacy(error)).await,
    };
    let mode = Mode {
        readonly: config.database.read_only,
        pinned: config.database.name.is_some(),
        rules: privacy.ruled().is_some(),
        masking: privacy.masks(),
        timeout: Timeout::offered(config.database.query_timeout, config.database.max_query_timeout),
    };
    let tunnel = match &config.ssh {
        None => None,
        Some(ssh) => match Tunnel::start(ssh, &config.database.host, config.database.port).await {
            Ok(tunnel) => Some(tunnel),
            Err(error) => return fail(config, telemetry, ErrorKind::Ssh(error)).await,
        },
    };
    match config.database.backend {
        database::Backend::Sqlite => run(config, telemetry, privacy, mode, tunnel, SqliteBackend::new).await,
        database::Backend::Postgres => run(config, telemetry, privacy, mode, tunnel, PostgresBackend::new).await,
        database::Backend::Mysql | database::Backend::Mariadb => {
            run(config, telemetry, privacy, mode, tunnel, MysqlBackend::new).await
        }
    }
}

/// Builds one backend with `factory`, serves its transport, then closes its pools.
async fn run<B: Backend>(
    config: &Config,
    telemetry: Telemetry,
    privacy: Privacy,
    mode: Mode,
    tunnel: Option<TunnelHandle>,
    factory: fn(&database::Config, Privacy, Mode) -> B,
) -> Result<(), ErrorKind> {
    let backend = {
        let mut database = config.database.clone();
        if let Some(tunnel) = &tunnel {
            let local_addr = tunnel.local_addr();
            database.host = local_addr.ip().to_string();
            database.port = local_addr.port();
        }
        factory(&database, privacy, mode)
    };
    let mut server = Server::new(backend);
    if let Some(tunnel) = &tunnel {
        let last_error = tunnel.last_error().clone();
        server = server.with_error_context(ErrorContext::new(move |outcome| {
            (outcome == Outcome::Connection)
                .then(|| last_error.get())
                .flatten()
                .map(|cause| format!("SSH tunnel: {cause}"))
        }));
    }

    // Installed before the transport starts, so a signal never takes the
    // OS default once a client can talk to the server.
    let signal = dbmcp_shutdown::signal();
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
    result
}

/// Answers the handshake with a failed start beside the telemetry close.
///
/// The client gets the error without waiting for the export.
async fn fail(config: &Config, telemetry: Telemetry, error: ErrorKind) -> Result<(), ErrorKind> {
    let answer = Answer::new(&error, Some(config));
    let respond = async move {
        let _ = tokio::task::spawn_blocking(move || answer.send()).await;
    };
    let ended = Err(error);
    tokio::join!(telemetry.shutdown(exit_reason(&ended)), respond);
    ended
}

/// Classifies how [`serve`] ended as a closed `dbmcp.exit.reason`.
const fn exit_reason(ended: &Result<(), ErrorKind>) -> ExitReason {
    match ended {
        Ok(()) => ExitReason::Stopped,
        Err(ErrorKind::Ssh(_)) => ExitReason::Ssh,
        Err(ErrorKind::Privacy(_)) => ExitReason::Privacy,
        Err(ErrorKind::Bind(_)) => ExitReason::Bind,
        Err(ErrorKind::Transport(_)) => ExitReason::Transport,
        Err(
            ErrorKind::Io(_)
            | ErrorKind::Environment(_)
            | ErrorKind::Task(_)
            | ErrorKind::Arguments(_)
            | ErrorKind::Config(_),
        ) => ExitReason::Other,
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
                Err(ErrorKind::Privacy(dbmcp_policy::RedactorInitError::Ner(
                    "model failed to load".into(),
                ))),
                ExitReason::Privacy,
            ),
            (Err(ErrorKind::Bind(bind)), ExitReason::Bind),
            (Err(ErrorKind::Transport(Box::new(transport))), ExitReason::Transport),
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
