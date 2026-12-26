//! [`serve`]: builds every configured source and serves them until shutdown.

use std::io::Write as _;
use std::sync::Arc;
use std::time::Duration;

use dbmcp_mcp::Server;
use dbmcp_policy::Process;
use dbmcp_telemetry::{ExitReason, Telemetry};
use dbmcp_types::{Config, Transport};
use rmcp::model::Implementation;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::answer::Answer;
use crate::contributions::Contributions;
use crate::error::{ErrorKind, Failure, SourceError};
use crate::observers::Observers;
use crate::outcome::ReloadOutcome;
use crate::phase::{self, Phase};
use crate::reload::{Reloader, Start, blocking};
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

/// Pools open on the first tool call, so the server starts with the database down.
pub(crate) async fn serve(app: &App, start: Start, contributions: Contributions) -> Result<(), Failure> {
    let config = start.live.borrow().clone();
    let telemetry = dbmcp_telemetry::start(&config);
    // Bypass the subscriber so no log level hides the notice.
    if let Some(notice) = telemetry.notice() {
        let _ = writeln!(std::io::stderr().lock(), "{notice}");
    }

    let configured = Arc::clone(&config);
    let process =
        match blocking(move || Process::new(configured.sources.iter().filter_map(|source| source.privacy.as_ref())))
            .await
        {
            Ok(process) => Arc::new(process),
            Err(error) => return fail(&config, telemetry, SourceError::Privacy(error).into()).await,
        };
    let (mounts, tunnels, metrics) = match sources::build(&process, &config.sources).await {
        Ok(built) => sources::split(built),
        Err(error) => return fail(&config, telemetry, error.into()).await,
    };
    if let Some(storage) = &start.storage {
        storage.settled(&ReloadOutcome::Applied {
            pending_restart: Vec::new(),
        });
    }
    let mut info = Implementation::new(app.name, app.version);
    info.description = app.description.map(Into::into);
    info.website_url = app.homepage.map(Into::into);
    let watching = config.hotreload && (!start.watched.is_empty() || start.storage.is_some());
    let server = Server::new(info, Observers::new(metrics.clone(), &contributions), mounts);
    let mut server = contributions.guards(server);
    if watching {
        server = server.enable_tool_list_changed();
    }
    let reloader = Reloader::new(start, process, server.clone(), metrics, tunnels);
    let stop = CancellationToken::new();
    // Cancelled when the reloader task dies early: its tunnels went with it.
    let died = CancellationToken::new();
    let watch = tokio::spawn({
        let (stop, died) = (stop.clone(), died.clone().drop_guard());
        async move {
            let reloader = if watching { reloader.watch(stop).await } else { reloader };
            died.disarm();
            reloader
        }
    });

    // Installed before the transport starts, so a signal never takes the
    // OS default once a client can talk to the server.
    let signal = dbmcp_shutdown::signal();
    let stopping = app.status.clone();
    let signal = async move {
        tokio::select! {
            () = signal => {}
            () = died.cancelled() => {}
        }
        phase::enter(&stopping, Phase::Stopping);
    };
    let serving = || phase::enter(&app.status, Phase::Serving);
    let mut result = match config.transport {
        Transport::Stdio => {
            serving();
            stdio::serve(server.clone(), signal).await
        }
        Transport::Http => {
            let http_config = config
                .http
                .as_ref()
                .expect("http config is built when transport is http");
            http::serve(
                &server.clone().stateless(),
                http_config,
                &contributions,
                serving,
                signal,
                app.status.subscribe(),
            )
            .await
        }
    };

    phase::enter(&app.status, Phase::Stopping);
    stop.cancel();
    let mut reloader = watch.await.ok();
    if reloader.is_none() {
        result = result.and(Err(ErrorKind::Reload));
    }
    let close = async {
        // Sources a reload replaced may still be closing.
        let replaced = async {
            if let Some(reloader) = &mut reloader {
                reloader.closed().await;
            }
        };
        let closed = async { tokio::join!(server.shutdown(), replaced) };
        if tokio::time::timeout(CLOSE_TIMEOUT, closed).await.is_ok() {
            info!("All connection pools closed.");
        } else {
            warn!("connection pools still busy {CLOSE_TIMEOUT:?} after shutdown began; leaving them");
        }
    };
    tokio::join!(telemetry.shutdown(exit_reason(result.as_ref().err())), close);
    // Server before tunnels: the pools connect through them.
    drop(server);
    drop(reloader);
    result.map_err(Failure::from)
}

/// Answers the handshake beside the telemetry close, so the client does not
/// wait for the export. A panicked answer counts as answered too: the stderr
/// line comes first, and a second try from [`App::run_with`] could only write
/// it again.
async fn fail(config: &Config, telemetry: Telemetry, error: ErrorKind) -> Result<(), Failure> {
    let answer = Answer::new(&error, Some(config));
    let respond = async move {
        let _ = tokio::task::spawn_blocking(move || answer.send()).await;
    };
    tokio::join!(telemetry.shutdown(exit_reason(Some(&error))), respond);
    Err(Failure { error, answered: true })
}

const fn exit_reason(error: Option<&ErrorKind>) -> ExitReason {
    match error {
        None => ExitReason::Stopped,
        Some(ErrorKind::Source(SourceError::Ssh { .. })) => ExitReason::Ssh,
        Some(ErrorKind::Source(SourceError::Privacy(_))) => ExitReason::Privacy,
        Some(ErrorKind::Bind(_)) => ExitReason::Bind,
        Some(ErrorKind::Transport(_)) => ExitReason::Transport,
        Some(
            ErrorKind::Io(_)
            | ErrorKind::Task
            | ErrorKind::Reload
            | ErrorKind::Config(_)
            | ErrorKind::Extension { .. }
            | ErrorKind::Storage(_),
        ) => ExitReason::Other,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use dbmcp_config::Document;
    use dbmcp_mcp::Outcome;
    use dbmcp_sql::ErrorKind;

    use crate::ReloadOutcome;
    use crate::contributions::Contributions;
    use crate::storage::{BoxFuture, Storage};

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
        use crate::error::{ErrorKind, SourceError};

        let bind = std::io::Error::from(std::io::ErrorKind::AddrInUse);
        let transport = rmcp::service::ServerInitializeError::ConnectionClosed("initialize request".into());
        let mut options = dbmcp_config::LoadOptions::default();
        options.config_files = vec!["/nonexistent/dbmcp.yaml".into()];
        let config = dbmcp_config::load(&options).expect_err("missing config file");
        let cases = [
            (Ok(()), ExitReason::Stopped),
            (Err(ErrorKind::Task), ExitReason::Other),
            (
                Err(ErrorKind::from(SourceError::Ssh {
                    id: None,
                    error: Box::new(dbmcp_ssh::SshError::MissingCredentials),
                })),
                ExitReason::Ssh,
            ),
            (
                Err(ErrorKind::from(SourceError::Privacy(
                    dbmcp_policy::RedactorInitError::Ner("model failed to load".into()),
                ))),
                ExitReason::Privacy,
            ),
            (Err(ErrorKind::Bind(bind)), ExitReason::Bind),
            (Err(ErrorKind::Transport(Box::new(transport))), ExitReason::Transport),
            (Err(ErrorKind::Config(config)), ExitReason::Other),
        ];
        for (ended, reason) in cases {
            assert_eq!(exit_reason(ended.as_ref().err()), reason, "{ended:?}");
        }
    }

    async fn start_failure(
        sources: Vec<dbmcp_types::Source>,
        storage: Option<Box<dyn crate::storage::Storage>>,
    ) -> crate::error::ErrorKind {
        let app = crate::App::new("dbmcp", "0.0.0")
            .description("test")
            .homepage("https://example.invalid");
        failed_start(&app, sources, storage).await
    }

    async fn failed_start(
        app: &crate::App,
        sources: Vec<dbmcp_types::Source>,
        storage: Option<Box<dyn crate::storage::Storage>>,
    ) -> crate::error::ErrorKind {
        tokio::time::timeout(
            Duration::from_secs(5),
            super::serve(app, http_start(sources, storage), Contributions::default()),
        )
        .await
        .expect("fails before serving")
        .expect_err("the start fails")
        .error
    }

    fn http_start(
        sources: Vec<dbmcp_types::Source>,
        storage: Option<Box<dyn crate::storage::Storage>>,
    ) -> crate::reload::Start {
        use dbmcp_config::{LoadOptions, Sections};
        use dbmcp_types::{Config, LogLevel, Transport, http, telemetry};
        use tokio::sync::watch;

        use crate::check::Drafts;
        use crate::reload::{Start, Watched};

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
            hotreload: storage.is_some(),
        };
        Start {
            drafts: Drafts::new(LoadOptions::default(), Vec::new(), Vec::new()),
            documents: Vec::new(),
            live: watch::Sender::new(Arc::new(config)),
            reloads: watch::Sender::new(None),
            log_level: LogLevel::default(),
            sections: Sections::default(),
            extensions: Vec::new(),
            watched: Watched::new(&[]),
            storage,
        }
    }

    #[derive(Debug)]
    struct Panicking;

    impl crate::storage::Storage for Panicking {
        fn load(&self) -> crate::storage::BoxFuture<'_, Result<Vec<dbmcp_config::Document>, String>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn changed(&mut self) -> crate::storage::BoxFuture<'_, bool> {
            Box::pin(async { panic!("the storage broke") })
        }
    }

    #[tokio::test]
    async fn a_dead_hot_reload_task_ends_serving() {
        use std::time::Duration;

        use crate::error::ErrorKind;

        let app = crate::App::new("dbmcp", "0.0.0");
        let start = http_start(vec![sqlite("default", None, None)], Some(Box::new(Panicking)));
        let ended = tokio::time::timeout(
            Duration::from_secs(5),
            super::serve(&app, start, Contributions::default()),
        )
        .await
        .expect("serving ends once the hot reload task died")
        .expect_err("serving fails");

        assert!(matches!(ended.error, ErrorKind::Reload), "{:?}", ended.error);
        assert_eq!(app.status.borrow().phase(), crate::Phase::Stopping);
    }

    #[tokio::test]
    async fn built_sources_serve() {
        let app = crate::App::new("dbmcp", "0.0.0");
        let mut status = app.status.subscribe();
        let start = http_start(vec![sqlite("default", None, None)], None);
        let serving = tokio::spawn(async move { super::serve(&app, start, Contributions::default()).await });

        let served = tokio::time::timeout(Duration::from_secs(5), status.wait_for(|now| now.phase().serves())).await;
        serving.abort();

        served.expect("serves in time").expect("the app lives");
    }

    #[tokio::test]
    async fn a_failed_build_never_serves() {
        let app = crate::App::new("dbmcp", "0.0.0");

        failed_start(&app, vec![sqlite("default", None, Some(no_credentials()))], None).await;

        assert_eq!(app.status.borrow().phase(), crate::Phase::Starting);
    }

    #[derive(Debug, Default)]
    struct Recording(Arc<Mutex<Vec<ReloadOutcome>>>);

    impl Storage for Recording {
        fn load(&self) -> BoxFuture<'_, Result<Vec<Document>, String>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn changed(&mut self) -> BoxFuture<'_, bool> {
            Box::pin(std::future::pending())
        }

        fn settled(&self, outcome: &ReloadOutcome) {
            self.0.lock().expect("settled lock").push(outcome.clone());
        }
    }

    #[tokio::test]
    async fn a_start_that_built_its_sources_settles_the_storage_as_applied() {
        let storage = Recording::default();
        let settled = Arc::clone(&storage.0);
        let start = http_start(vec![sqlite("default", None, None)], Some(Box::new(storage)));
        let serving = tokio::spawn(async move {
            super::serve(&crate::App::new("dbmcp", "0.0.0"), start, Contributions::default()).await
        });

        for _ in 0..50 {
            if !settled.lock().expect("settled lock").is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        serving.abort();

        let applied = ReloadOutcome::Applied {
            pending_restart: Vec::new(),
        };
        assert_eq!(*settled.lock().expect("settled lock"), [applied]);
    }

    #[tokio::test]
    async fn a_start_whose_sources_fail_leaves_the_storage_unsettled() {
        let storage = Recording::default();
        let settled = Arc::clone(&storage.0);

        start_failure(
            vec![sqlite("default", None, Some(no_credentials()))],
            Some(Box::new(storage)),
        )
        .await;

        assert!(settled.lock().expect("settled lock").is_empty());
    }

    fn sqlite(
        id: &str,
        privacy: Option<dbmcp_types::privacy::Config>,
        ssh: Option<dbmcp_types::ssh::Config>,
    ) -> dbmcp_types::Source {
        use dbmcp_types::{Source, database};

        Source {
            id: id.to_owned(),
            database: database::Config {
                backend: database::Backend::Sqlite,
                name: Some(":memory:".into()),
                ..database::Config::default()
            },
            privacy,
            ssh,
        }
    }

    /// A bastion without credentials: starting its tunnel fails as SSH.
    fn no_credentials() -> dbmcp_types::ssh::Config {
        use dbmcp_types::ssh;

        ssh::Config {
            host: "bastion.invalid".into(),
            port: ssh::Config::DEFAULT_PORT,
            user: "ops".into(),
            password: None,
            key: None,
            key_passphrase: None,
            known_hosts: None,
            strict_host_key_checking: ssh::StrictHostKeyChecking::Yes,
            keepalive_interval: std::time::Duration::from_secs(ssh::Config::DEFAULT_KEEPALIVE_INTERVAL_SECS),
            local_port: None,
        }
    }

    #[tokio::test]
    async fn every_privacy_builds_before_any_tunnel_starts() {
        use dbmcp_types::privacy;

        use crate::error::{ErrorKind, SourceError};

        let bad_model = privacy::Config {
            model: Some("/nonexistent/ner".into()),
            ..privacy::Config::default()
        };
        let failed = start_failure(
            vec![
                sqlite("sales", None, Some(no_credentials())),
                sqlite("crm", Some(bad_model), None),
            ],
            None,
        )
        .await;

        assert!(
            matches!(failed, ErrorKind::Source(SourceError::Privacy(_))),
            "{failed:?}"
        );
        assert!(
            failed.to_string().starts_with("server initialisation failed: NER"),
            "a shared model failure names no source: {failed}"
        );
    }

    #[tokio::test]
    async fn a_failing_source_is_named_only_beside_others() {
        let two = start_failure(
            vec![sqlite("sales", None, None), sqlite("crm", None, Some(no_credentials()))],
            None,
        )
        .await;
        let one = start_failure(vec![sqlite("default", None, Some(no_credentials()))], None).await;

        assert_eq!(
            two.to_string(),
            format!(
                "server initialisation failed: source `crm`: {}",
                dbmcp_ssh::SshError::MissingCredentials
            )
        );
        assert_eq!(
            one.to_string(),
            format!(
                "server initialisation failed: {}",
                dbmcp_ssh::SshError::MissingCredentials
            )
        );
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
