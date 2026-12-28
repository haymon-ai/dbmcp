//! What a failed start writes to stderr and answers on stdio.

use std::collections::HashMap;
use std::io::Write as _;
use std::sync::Arc;

use dbmcp_types::{Config, Transport};

use super::report::Report;
use super::respond;
use crate::error::ErrorKind;

/// How far the process got before it failed.
#[derive(Debug)]
pub(crate) enum Stage {
    /// Before the config loads; `http` when the load's environment selects it.
    Loading {
        http: bool,
    },
    /// The config loaded, with its transport.
    Loaded(Transport),
    Building(Arc<Config>),
    /// A client may be connected, so nothing is written to stdout.
    Serving,
}

impl Stage {
    /// Loading with `environment`, the load's process env: until the config
    /// loads, only its transport variable is known.
    pub(crate) fn loading(environment: &HashMap<String, String>) -> Self {
        Self::Loading {
            http: environment.get(TRANSPORT_VAR).is_some_and(|value| names_http(value)),
        }
    }
}

#[derive(Debug)]
pub(crate) struct Answer {
    /// The stderr line, the error's full text.
    line: String,
    /// The client's report, when the handshake is answered on stdio.
    report: Option<Report>,
}

impl Answer {
    pub(crate) fn new(kind: &ErrorKind, stage: &Stage) -> Self {
        let (waits, config) = match stage {
            Stage::Loading { http } => (!http_selected(kind, *http), None),
            Stage::Loaded(transport) => (*transport == Transport::Stdio, None),
            Stage::Building(config) => (config.transport == Transport::Stdio, Some(&**config)),
            Stage::Serving => (false, None),
        };
        Self {
            line: kind.to_string(),
            report: waits.then(|| Report::new(kind, config)).flatten(),
        }
    }

    /// Blocks until stdin closes, the client is gone, or a deadline passes;
    /// returns at once when there is no report or
    /// stdin is a terminal.
    pub(crate) fn send(self) {
        // A panic here would skip the answer that follows.
        let _ = writeln!(std::io::stderr(), "{}", self.line);
        if let Some(report) = self.report.filter(|_| !stdin_is_terminal()) {
            respond::run(&report.render(dbmcp_config::home_dir().as_deref()));
        }
    }
}

/// Reports a failure from before the application ran, e.g. bad flags.
///
/// `line` goes to stderr in full. `class` and `problem` go to the waiting
/// stdio client, so the caller must keep them free of values.
pub(crate) fn report_early(class: &str, problem: String, line: &str) {
    Answer {
        line: line.to_owned(),
        report: (!http_in_env()).then(|| Report::stated(class, problem)),
    }
    .send();
}

/// Whether stdin is a terminal, where no client waits for a reply.
fn stdin_is_terminal() -> bool {
    use std::io::IsTerminal as _;
    std::io::stdin().is_terminal()
}

const TRANSPORT_VAR: &str = "DBMCP_TRANSPORT";

/// A failed load names the transport selected so far; for any other failure
/// while loading only the load's environment is known, `http_in_env`.
fn http_selected(kind: &ErrorKind, http_in_env: bool) -> bool {
    match kind {
        ErrorKind::Config(error) => error.transport == Some(Transport::Http),
        _ => http_in_env,
    }
}

fn http_in_env() -> bool {
    std::env::var(TRANSPORT_VAR).is_ok_and(|value| names_http(&value))
}

fn names_http(value: &str) -> bool {
    value == Transport::Http.as_str()
}

#[cfg(test)]
mod tests {
    use dbmcp_config::LoadOptions;
    use dbmcp_policy::RedactorInitError;
    use dbmcp_ssh::SshError;
    use dbmcp_types::{Source, database, privacy, telemetry};

    use super::*;
    use crate::error::SourceError;

    fn building(transport: Transport) -> Stage {
        Stage::Building(Arc::new(Config {
            transport,
            sources: vec![Source {
                id: Source::DEFAULT_ID.to_owned(),
                database: database::Config::default(),
                privacy: Some(privacy::Config::default()),
                ssh: None,
            }],
            http: None,
            telemetry: Err(telemetry::Off::Mode),
            hotreload: false,
        }))
    }

    fn load_error(transport: Transport) -> ErrorKind {
        let environment = HashMap::from([
            ("DBMCP_TRANSPORT".to_owned(), transport.as_str().to_owned()),
            ("DBMCP_DB_PORT".to_owned(), "abc".to_owned()),
        ]);
        let mut options = LoadOptions::default();
        options.environment = environment;
        ErrorKind::Config(dbmcp_config::load(&options).expect_err("bad port"))
    }

    fn extension(transport: Transport) -> ErrorKind {
        ErrorKind::Extension {
            class: "extension",
            problems: vec!["auth: needs the http transport".to_owned()],
            transport,
            warnings: Vec::new(),
        }
    }

    fn ssh() -> ErrorKind {
        ErrorKind::from(SourceError::Ssh {
            id: None,
            error: Box::new(SshError::MissingCredentials),
        })
    }

    fn privacy() -> ErrorKind {
        ErrorKind::from(SourceError::Privacy(RedactorInitError::Ner("model".into())))
    }

    fn io() -> ErrorKind {
        ErrorKind::Io(std::io::Error::other("x"))
    }

    #[test]
    fn answers_by_phase_and_transport() {
        use Stage::{Loaded, Serving};
        use Transport::{Http, Stdio};

        const LOADING: Stage = Stage::Loading { http: false };
        const LOADING_HTTP: Stage = Stage::Loading { http: true };

        // (case, error, stage, answers the client)
        let cases = [
            ("load, stdio", load_error(Stdio), LOADING, true),
            ("load, http", load_error(Http), LOADING, false),
            ("load, http beats the env", load_error(Http), LOADING_HTTP, false),
            ("load, stdio beats the env", load_error(Stdio), LOADING_HTTP, true),
            ("load panic, stdio env", ErrorKind::Panicked, LOADING, true),
            ("load panic, http env", ErrorKind::Panicked, LOADING_HTTP, false),
            ("check panic, stdio", ErrorKind::Panicked, Loaded(Stdio), true),
            ("check panic, http", ErrorKind::Panicked, Loaded(Http), false),
            ("extension, stdio", extension(Stdio), Loaded(Stdio), true),
            ("extension, http", extension(Http), Loaded(Http), false),
            ("init panic, stdio", ErrorKind::Panicked, Loaded(Stdio), true),
            ("init panic, http", ErrorKind::Panicked, Loaded(Http), false),
            ("ssh, stdio", ssh(), building(Stdio), true),
            ("privacy, stdio", privacy(), building(Stdio), true),
            ("ssh, http", ssh(), building(Http), false),
            ("build panic, stdio", ErrorKind::Panicked, building(Stdio), true),
            ("build panic, http", ErrorKind::Panicked, building(Http), false),
            ("runtime, stdio", io(), building(Stdio), false),
            ("serving panic", ErrorKind::Panicked, Serving, false),
            ("serving task", ErrorKind::Task, Serving, false),
        ];
        for (case, kind, stage, report) in cases {
            let answer = Answer::new(&kind, &stage);
            assert_eq!(answer.report.is_some(), report, "{case}: report");
        }
    }

    #[test]
    fn loading_reads_the_transport_from_the_loads_environment() {
        let loading = |value: &str| {
            let environment = HashMap::from([(TRANSPORT_VAR.to_owned(), value.to_owned())]);
            matches!(Stage::loading(&environment), Stage::Loading { http: true })
        };
        assert!(loading("http"));
        assert!(!loading("stdio"));
        assert!(!loading(""));
        assert!(!loading("HTTP"), "a transport is matched exactly");
        assert!(matches!(
            Stage::loading(&HashMap::new()),
            Stage::Loading { http: false }
        ));
    }

    #[test]
    fn line_is_the_errors_full_text() {
        let kind = load_error(Transport::Stdio);
        let answer = Answer::new(&kind, &Stage::Loading { http: false });
        assert_eq!(answer.line, kind.to_string());
    }
}
