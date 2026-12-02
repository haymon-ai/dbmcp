//! Application-level error types.
//!
//! Defines the opaque public [`Error`] returned by [`crate::run`] and the
//! internal [`ErrorKind`] used for server startup and transport failures.

use std::process::ExitCode;

use dbmcp_config::LoadError;

use crate::args::EnvironmentError;

/// Error returned when the CLI fails to start or run the server.
///
/// The underlying cause is private; render it with [`std::fmt::Display`].
#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct Error(#[from] pub(crate) ErrorKind);

impl Error {
    /// Returns the process exit code that matches this error.
    ///
    /// Invalid command-line arguments keep clap's usage exit code; every
    /// other failure maps to [`ExitCode::FAILURE`].
    #[must_use]
    pub fn exit_code(&self) -> ExitCode {
        match &self.0 {
            ErrorKind::Arguments(error) => u8::try_from(error.exit_code()).map_or(ExitCode::FAILURE, ExitCode::from),
            _ => ExitCode::FAILURE,
        }
    }
}

/// Internal causes of an [`Error`].
///
/// Only returned once to the `dbmcp` binary's `main` at exit, so variant size is irrelevant.
#[derive(Debug, thiserror::Error)]
#[allow(clippy::large_enum_variant)]
pub(crate) enum ErrorKind {
    /// Command-line arguments could not be parsed.
    ///
    /// clap's rendered message ends with a newline, which is trimmed here.
    #[error("{}", .0.to_string().trim_end())]
    Arguments(clap::Error),

    /// MCP transport failed to initialize.
    #[error("transport error: {0}")]
    Transport(rmcp::service::ServerInitializeError),

    /// The HTTP listener could not bind.
    #[error(transparent)]
    Bind(std::io::Error),

    /// Network I/O error.
    #[error(transparent)]
    Io(#[from] std::io::Error),

    /// The process environment could not be read before loading.
    #[error(transparent)]
    Environment(#[from] EnvironmentError),

    /// The configuration could not be loaded or failed validation.
    #[error(transparent)]
    Config(#[from] LoadError),

    /// The stdio server task panicked or was cancelled.
    #[error("stdio server task terminated abnormally: {0}")]
    Task(tokio::task::JoinError),

    /// The SSH tunnel failed to start.
    #[error("server initialisation failed: {0}")]
    Ssh(dbmcp_ssh::SshError),

    /// A handler failed to initialise its redactor (e.g. fail-closed NER model load).
    #[error("server initialisation failed: {0}")]
    Privacy(dbmcp_sqlite::RedactorInitError),
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbmcp_config::LoadOptions;

    fn load_error() -> LoadError {
        let options = LoadOptions {
            config_files: vec!["/nonexistent/dbmcp.yaml".into()],
            ..LoadOptions::default()
        };
        dbmcp_config::load(&options).expect_err("missing config file")
    }

    /// Asserts that no cause in `error`'s source chain repeats in its message.
    #[track_caller]
    fn assert_cause_shown_once(kind: ErrorKind) {
        use std::error::Error as _;

        let error = Error::from(kind);
        let shown = error.to_string();
        let mut cause = error.source();
        while let Some(source) = cause {
            assert!(
                !shown.contains(source.to_string().trim()),
                "{shown:?} repeats its source {source:?}"
            );
            cause = source.source();
        }
    }

    #[test]
    fn each_failure_shows_its_cause_once() {
        let io = || std::io::Error::other("disk on fire");
        assert_cause_shown_once(ErrorKind::Environment(EnvironmentError::NotUtf8(
            "DBMCP_DB_NAME".into(),
        )));
        assert_cause_shown_once(ErrorKind::Environment(EnvironmentError::WorkingDir(io())));
        assert_cause_shown_once(ErrorKind::Config(load_error()));
        assert_cause_shown_once(ErrorKind::Ssh(dbmcp_ssh::SshError::MissingCredentials));
        assert_cause_shown_once(ErrorKind::Privacy(dbmcp_sqlite::RedactorInitError::Ner("model".into())));
        assert_cause_shown_once(ErrorKind::Bind(io()));
        assert_cause_shown_once(ErrorKind::Io(io()));
    }

    #[test]
    fn a_failed_server_task_shows_its_cause_once() {
        let panicked = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime builds")
            .block_on(async { tokio::spawn(async { panic!("server task panics") }).await })
            .expect_err("the task panics");
        assert_cause_shown_once(ErrorKind::Task(panicked));
    }

    #[test]
    fn a_failed_transport_shows_its_cause_once() {
        let closed = rmcp::service::ServerInitializeError::ConnectionClosed("initialize request".into());
        assert_cause_shown_once(ErrorKind::Transport(closed));
    }

    #[test]
    fn an_argument_error_shows_its_cause_once() {
        let unknown = crate::cli::command("dbmcp", "0.0.0")
            .try_get_matches_from(["dbmcp", "--bogus"])
            .expect_err("unknown flag");
        assert_cause_shown_once(ErrorKind::Arguments(unknown));
    }

    #[test]
    fn argument_error_keeps_clap_exit_code() {
        let clap_error = clap::Error::new(clap::error::ErrorKind::UnknownArgument);
        let error = Error::from(ErrorKind::Arguments(clap_error));
        assert_eq!(error.exit_code(), ExitCode::from(2));
    }

    #[test]
    fn config_errors_exit_with_failure_and_render_verbatim() {
        let error = Error::from(ErrorKind::from(load_error()));
        assert_eq!(error.exit_code(), ExitCode::FAILURE);
        assert!(
            error
                .to_string()
                .starts_with("failed to read config file /nonexistent/dbmcp.yaml")
        );
    }
}
