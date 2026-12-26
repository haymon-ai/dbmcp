//! What a failed start writes to stderr and answers on stdio.

use std::io::Write as _;

use dbmcp_types::{Config, Transport};

use super::report::Report;
use super::respond;
use crate::error::ErrorKind;

#[derive(Debug)]
pub(crate) struct Answer {
    /// The stderr line, the error's full text.
    line: String,
    /// The client's report, when the handshake is answered on stdio.
    report: Option<Report>,
}

impl Answer {
    /// `config` is `Some` once loaded.
    pub(crate) fn new(kind: &ErrorKind, config: Option<&Config>) -> Self {
        let report = match config {
            None => Report::early(kind).filter(|_| !http_selected(kind)),
            Some(config) => Report::init(kind, config).filter(|_| config.transport == Transport::Stdio),
        };
        Self {
            line: kind.to_string(),
            report,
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

/// A failed load or an extension's refusal names the transport selected so
/// far; for an earlier failure only the raw process env is known.
fn http_selected(kind: &ErrorKind) -> bool {
    match kind {
        ErrorKind::Config(error) => error.transport == Some(Transport::Http),
        ErrorKind::Extension { transport, .. } => *transport == Transport::Http,
        _ => http_in_env(),
    }
}

fn http_in_env() -> bool {
    std::env::var("DBMCP_TRANSPORT").is_ok_and(|value| value == Transport::Http.as_str())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use dbmcp_config::LoadOptions;
    use dbmcp_policy::RedactorInitError;
    use dbmcp_ssh::SshError;
    use dbmcp_types::{Source, database, privacy, telemetry};

    use super::*;
    use crate::error::SourceError;

    fn config(transport: Transport) -> Config {
        Config {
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
        }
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
        let stdio = config(Transport::Stdio);
        let http = config(Transport::Http);
        // (case, error, config, answers the client)
        let cases = [
            ("load, stdio", load_error(Transport::Stdio), None, true),
            ("load, http", load_error(Transport::Http), None, false),
            ("extension, stdio", extension(Transport::Stdio), None, true),
            ("extension, http", extension(Transport::Http), None, false),
            ("ssh, no config", ssh(), None, false),
            ("privacy, no config", privacy(), None, false),
            ("ssh, stdio", ssh(), Some(&stdio), true),
            ("privacy, stdio", privacy(), Some(&stdio), true),
            ("ssh, http", ssh(), Some(&http), false),
            ("runtime, no config", io(), None, false),
            ("runtime, stdio", io(), Some(&stdio), false),
        ];
        for (case, kind, config, report) in cases {
            let answer = Answer::new(&kind, config);
            assert_eq!(answer.report.is_some(), report, "{case}: report");
        }
    }

    #[test]
    fn line_is_the_errors_full_text() {
        let kind = load_error(Transport::Stdio);
        let answer = Answer::new(&kind, None);
        assert_eq!(answer.line, kind.to_string());
    }
}
