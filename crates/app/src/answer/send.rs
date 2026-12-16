//! What a failed start writes to stderr and answers on stdio.

use std::io::Write as _;

use dbmcp_types::{Config, Transport};

use super::report::Report;
use super::respond;
use crate::error::{Error, ErrorKind};

/// What one failed start writes to stderr and answers to the client.
#[derive(Debug)]
pub(crate) struct Answer {
    /// The stderr line, the error's full text.
    line: Option<String>,
    /// The client's report, when the handshake is answered on stdio.
    report: Option<Report>,
}

impl Answer {
    /// Builds the answer to `kind`, given the config if it loaded.
    ///
    /// Without a config, a config load failure gets a report unless its
    /// sources select HTTP. With one, an SSH or privacy init failure gets a
    /// report under stdio. Every other error only gets its stderr line. An
    /// init failure without a config gets nothing: `serve` answers it with
    /// the config, so `App::run` must not again. Argument and environment
    /// failures never come here: `App::run` answers them through
    /// `report_early`.
    pub(crate) fn new(kind: &ErrorKind, config: Option<&Config>) -> Self {
        let report = match config {
            None if matches!(kind, ErrorKind::Ssh(_) | ErrorKind::Privacy(_)) => {
                return Self {
                    line: None,
                    report: None,
                };
            }
            None => Report::early(kind).filter(|_| !http_selected(kind)),
            Some(config) => Report::init(kind, config).filter(|_| config.transport == Transport::Stdio),
        };
        Self {
            line: Some(kind.to_string()),
            report,
        }
    }

    /// Writes the stderr line, then answers the handshake unless stdin is a terminal.
    ///
    /// Returns once stdin closes, the client is gone, or a deadline passes;
    /// at once when there is no report.
    pub(crate) fn send(self) {
        if let Some(line) = &self.line {
            // A panic here would skip the answer that follows.
            let _ = writeln!(std::io::stderr(), "{line}");
        }
        if let Some(report) = self.report.filter(|_| !stdin_is_terminal()) {
            respond::run(&report.render(dbmcp_config::home_dir().as_deref()));
        }
    }
}

/// Writes `error` to stderr, then answers the stdio handshake when it applies.
///
/// Call it once, with the error [`crate::App::run`] returned. It returns at once
/// when stdin is a terminal, the error is not a startup failure, or the
/// transport is HTTP; else once stdin closes, the client is gone, or a
/// deadline passes.
pub(crate) fn report(error: &Error) {
    Answer::new(&error.0, None).send();
}

/// Reports a failure from before the application ran, e.g. bad flags.
///
/// `line` goes to stderr in full. `class` and `problem` go to the waiting
/// stdio client, so the caller must keep them free of values.
pub(crate) fn report_early(class: &str, problem: String, line: &str) {
    let report = Report::stated(class, problem);
    Answer {
        line: Some(line.to_owned()),
        report: (!http_in_env()).then_some(report),
    }
    .send();
}

/// Whether stdin is a terminal, where no client waits for a reply.
fn stdin_is_terminal() -> bool {
    use std::io::IsTerminal as _;
    std::io::stdin().is_terminal()
}

/// Whether the failed start selected the HTTP transport.
///
/// A failed load names the transport its sources select, as far as it got;
/// for an earlier failure only the raw process env is known.
fn http_selected(kind: &ErrorKind) -> bool {
    match kind {
        ErrorKind::Config(error) => error.transport == Some(Transport::Http),
        _ => http_in_env(),
    }
}

/// Whether the raw process env selects the HTTP transport.
fn http_in_env() -> bool {
    std::env::var("DBMCP_TRANSPORT").is_ok_and(|value| value == Transport::Http.as_str())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use dbmcp_config::LoadOptions;
    use dbmcp_policy::RedactorInitError;
    use dbmcp_ssh::SshError;
    use dbmcp_types::{database, privacy, telemetry};

    use super::*;

    fn config(transport: Transport) -> Config {
        Config {
            transport,
            database: database::Config::default(),
            http: None,
            privacy: Some(privacy::Config::default()),
            ssh: None,
            telemetry: Err(telemetry::Off::Mode),
        }
    }

    /// A load failure whose process env selects `transport`.
    fn load_error(transport: Transport) -> ErrorKind {
        let environment = HashMap::from([
            ("DBMCP_TRANSPORT".to_owned(), transport.as_str().to_owned()),
            ("DBMCP_DB_PORT".to_owned(), "abc".to_owned()),
        ]);
        let options = LoadOptions {
            environment,
            ..LoadOptions::default()
        };
        ErrorKind::Config(dbmcp_config::load(&options).expect_err("bad port"))
    }

    fn ssh() -> ErrorKind {
        ErrorKind::Ssh(SshError::MissingCredentials)
    }

    fn privacy() -> ErrorKind {
        ErrorKind::Privacy(RedactorInitError::Ner("model".into()))
    }

    fn io() -> ErrorKind {
        ErrorKind::Io(std::io::Error::other("x"))
    }

    #[test]
    fn answers_by_phase_and_transport() {
        let stdio = config(Transport::Stdio);
        let http = config(Transport::Http);
        // (case, error, config, writes a line, answers the client)
        let cases = [
            ("load, stdio", load_error(Transport::Stdio), None, true, true),
            ("load, http", load_error(Transport::Http), None, true, false),
            ("ssh, answered by serve", ssh(), None, false, false),
            ("privacy, answered by serve", privacy(), None, false, false),
            ("ssh, stdio", ssh(), Some(&stdio), true, true),
            ("privacy, stdio", privacy(), Some(&stdio), true, true),
            ("ssh, http", ssh(), Some(&http), true, false),
            ("runtime, no config", io(), None, true, false),
            ("runtime, stdio", io(), Some(&stdio), true, false),
        ];
        for (case, kind, config, line, report) in cases {
            let answer = Answer::new(&kind, config);
            assert_eq!(answer.line.is_some(), line, "{case}: line");
            assert_eq!(answer.report.is_some(), report, "{case}: report");
        }
    }

    #[test]
    fn line_is_the_errors_full_text() {
        let kind = load_error(Transport::Stdio);
        let answer = Answer::new(&kind, None);
        assert_eq!(answer.line, Some(kind.to_string()));
    }
}
