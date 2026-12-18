//! [`serve`]: builds the configured backend's source and runs it until shutdown.

use std::io::Write as _;
use std::time::Duration;

use dbmcp_mcp::Server;
use dbmcp_policy::Process;
use dbmcp_sql::support;
use dbmcp_telemetry::{ExitReason, Telemetry};
use dbmcp_types::{Config, Transport};
use rmcp::model::Implementation;
use tracing::{info, warn};

use crate::answer::Answer;
use crate::error::ErrorKind;
use crate::metrics::Metrics;
use crate::{App, http, sources, stdio};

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

/// Serves `config`'s source over its transport as `app`, then closes the pools.
///
/// Pools open on the first tool call, so the server starts with the database down.
pub(crate) async fn serve(app: &App, config: &Config) -> Result<(), ErrorKind> {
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

    let [source] = config.sources.as_slice() else {
        return fail(config, telemetry, ErrorKind::Sources(config.sources.len())).await;
    };
    // One state for every source: one random key, one model load.
    let process = match Process::from_configs(config.sources.iter().filter_map(|source| source.privacy.as_ref())) {
        Ok(process) => process,
        Err(error) => return fail(config, telemetry, ErrorKind::Privacy(error)).await,
    };
    let (mount, tunnel) = match sources::build(source, &process).await {
        Ok(built) => built,
        Err(error) => return fail(config, telemetry, error).await,
    };
    let info = Implementation::new(app.name, app.version)
        .with_description(app.description)
        .with_website_url(app.homepage);
    let server = Server::new(info, Metrics, vec![mount]);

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
            http::serve(&server, http_config, signal).await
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
    // Server before tunnel: the pools connect through it.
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
        Err(ErrorKind::Io(_) | ErrorKind::Task(_) | ErrorKind::Config(_) | ErrorKind::Sources(_)) => ExitReason::Other,
    }
}

#[cfg(test)]
mod tests {
    use dbmcp_mcp::Outcome;
    use dbmcp_sql::ErrorKind;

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
            (Err(ErrorKind::Sources(2)), ExitReason::Other),
        ];
        for (ended, reason) in cases {
            assert_eq!(exit_reason(&ended), reason, "{ended:?}");
        }
    }

    #[tokio::test]
    async fn serve_refuses_any_source_count_but_one() {
        use std::time::Duration;

        use dbmcp_types::{Config, Source, Transport, http, source, telemetry};

        use super::serve;
        use crate::App;
        use crate::error::ErrorKind;

        let source = Source {
            id: Source::DEFAULT_ID.to_owned(),
            source: source::Config::default(),
            privacy: None,
            ssh: None,
        };
        let app = App::builder("dbmcp", "0.0.0")
            .description("test")
            .homepage("https://example.invalid")
            .build();
        for sources in [Vec::new(), vec![source.clone(), source]] {
            let count = sources.len();
            let config = Config {
                transport: Transport::Http,
                sources,
                http: Some(http::Config {
                    host: http::Config::DEFAULT_HOST.into(),
                    port: 0,
                    allowed_origins: http::Config::default_allowed_origins(),
                    allowed_hosts: http::Config::default_allowed_hosts(),
                    auth_token: None,
                    allow_unauthenticated: true,
                }),
                telemetry: Err(telemetry::Off::Mode),
            };
            let ended = tokio::time::timeout(Duration::from_secs(5), serve(&app, &config))
                .await
                .expect("refused before serving");
            assert!(
                matches!(ended, Err(ErrorKind::Sources(n)) if n == count),
                "{count} sources: {ended:?}"
            );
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
