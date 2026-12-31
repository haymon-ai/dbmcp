//! What a failed start writes to stderr and answers on stdio.

use std::collections::HashMap;
use std::io::Write as _;
use std::process::ExitCode;
use std::sync::Arc;

use dbmcp_config::LoadOptions;
use dbmcp_types::{Config, Transport};

use super::report::Report;
use super::respond;
use crate::error::ErrorKind;

const TRANSPORT_VAR: &str = "DBMCP_TRANSPORT";

/// How far the process got before it failed.
#[derive(Debug)]
pub(crate) enum Stage {
    /// Only the load's environment is known; `http` when it selects that transport.
    Loading {
        http: bool,
    },
    Loaded(Transport),
    Building(Arc<Config>),
    /// A client may be connected, so nothing is written to stdout.
    Serving,
}

impl Stage {
    pub(crate) fn loading(environment: &HashMap<String, String>) -> Self {
        Self::Loading {
            http: selects_http(environment),
        }
    }
}

fn selects_http(environment: &HashMap<String, String>) -> bool {
    environment
        .get(TRANSPORT_VAR)
        .is_some_and(|value| value == Transport::Http.as_str())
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
            Stage::Loading { http } => {
                let http = match kind {
                    // A failed load names the transport selected so far.
                    ErrorKind::Config(error) => error.transport == Some(Transport::Http),
                    _ => *http,
                };
                (!http, None)
            }
            Stage::Loaded(transport) => (*transport == Transport::Stdio, None),
            Stage::Building(config) => (config.transport == Transport::Stdio, Some(&**config)),
            Stage::Serving => (false, None),
        };
        Self {
            line: kind.to_string(),
            report: waits.then(|| Report::new(kind, config)).flatten(),
        }
    }

    fn refused(reason: &str, environment: &HashMap<String, String>) -> Self {
        Self {
            line: reason.to_owned(),
            report: (!selects_http(environment)).then(|| Report::stated("refused", reason.to_owned())),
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
    let http = std::env::var(TRANSPORT_VAR).is_ok_and(|value| value == Transport::Http.as_str());
    Answer {
        line: line.to_owned(),
        report: (!http).then(|| Report::stated(class, problem)),
    }
    .send();
}

/// Refuses a start for `reason`, on stderr and to a waiting stdio client.
///
/// For a build that cannot start before it has an [`App`](crate::App) to run. The client
/// shows `reason`, so keep it free of values. Nothing goes to stdout when the environment of
/// `options` selects the `http` transport.
///
/// It blocks while a client reads the answer, so call it from a synchronous `main` or a
/// blocking task.
pub fn refuse(reason: &str, options: &LoadOptions) -> ExitCode {
    Answer::refused(reason, &options.environment).send();
    ExitCode::FAILURE
}

/// Whether stdin is a terminal, where no client waits for a reply.
fn stdin_is_terminal() -> bool {
    use std::io::IsTerminal as _;
    std::io::stdin().is_terminal()
}

#[cfg(test)]
mod tests {
    use dbmcp_policy::RedactorInitError;
    use dbmcp_ssh::SshError;
    use dbmcp_types::{Source, SourceId, database, privacy, telemetry};

    use super::*;
    use crate::error::SourceError;

    fn building(transport: Transport) -> Stage {
        Stage::Building(Arc::new(Config {
            transport,
            sources: vec![Source {
                id: SourceId::default(),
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

    fn extension() -> ErrorKind {
        ErrorKind::Refused {
            class: "extension",
            problems: vec!["auth: needs the http transport".to_owned()],
            warnings: Vec::new(),
        }
    }

    fn ssh() -> ErrorKind {
        ErrorKind::from(SourceError::Ssh(Box::new(SshError::MissingCredentials)))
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
            ("check or init panic, stdio", ErrorKind::Panicked, Loaded(Stdio), true),
            ("check or init panic, http", ErrorKind::Panicked, Loaded(Http), false),
            ("extension, stdio", extension(), Loaded(Stdio), true),
            ("extension, http", extension(), Loaded(Http), false),
            ("ssh, stdio", ssh(), building(Stdio), true),
            ("privacy, stdio", privacy(), building(Stdio), true),
            ("ssh, http", ssh(), building(Http), false),
            ("build panic, stdio", ErrorKind::Panicked, building(Stdio), true),
            ("build panic, http", ErrorKind::Panicked, building(Http), false),
            ("runtime, stdio", io(), building(Stdio), false),
            ("serving panic", ErrorKind::Panicked, Serving, false),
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
        assert!(!loading("HTTP"), "a transport is matched exactly");
        assert!(matches!(
            Stage::loading(&HashMap::new()),
            Stage::Loading { http: false }
        ));
    }

    #[test]
    fn a_refusal_answers_unless_the_options_select_http() {
        let refused = |transport: Option<&str>| {
            let environment = transport
                .map(|value| (TRANSPORT_VAR.to_owned(), value.to_owned()))
                .into_iter()
                .collect();
            Answer::refused("the store cannot be opened", &environment)
        };

        let answer = refused(None);
        assert_eq!(answer.line, "the store cannot be opened");
        let message = answer.report.expect("a client may wait").render(None);
        assert!(
            message.starts_with("dbmcp could not start: refused: the store cannot be opened\n"),
            "{message}"
        );
        assert!(refused(Some("stdio")).report.is_some());
        assert!(refused(Some("http")).report.is_none());
    }

    /// Set for the child that runs [`refuse_answers_a_waiting_client_and_fails`].
    const REFUSE_CHILD: &str = "DBMCP_APP_REFUSE_CHILD";

    /// The answer goes to the real stdout, so the test runs again as a child with a piped stdin.
    #[test]
    fn refuse_answers_a_waiting_client_and_fails() {
        use std::io::Write as _;
        use std::process::{ExitCode, Stdio};

        if std::env::var_os(REFUSE_CHILD).is_some() {
            let code = refuse("the store cannot be opened", &LoadOptions::default());
            assert_eq!(code, ExitCode::FAILURE);
            return;
        }
        let mut child = dbmcp_testing::process::rerun("answer::send::tests::refuse_answers_a_waiting_client_and_fails")
            .env(REFUSE_CHILD, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("child runs");
        let mut stdin = child.stdin.take().expect("piped stdin");
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":0,"method":"initialize","params":{{}}}}"#
        )
        .expect("request is sent");
        drop(stdin);

        let output = child.wait_with_output().expect("child ends");

        dbmcp_testing::process::assert_one_passed(&output);
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains("dbmcp could not start: refused: the store cannot be opened"),
            "{stdout}"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("the store cannot be opened"), "{stderr}");
    }

    #[test]
    fn line_is_the_errors_full_text() {
        let kind = load_error(Transport::Stdio);
        let answer = Answer::new(&kind, &Stage::Loading { http: false });
        assert_eq!(answer.line, kind.to_string());
    }
}
