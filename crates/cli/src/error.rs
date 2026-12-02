//! Application-level error types.
//!
//! Defines the opaque public [`Error`] returned by [`crate::run`] and the
//! internal [`ErrorKind`] used for server startup and transport failures.

use std::process::ExitCode;

use dbmcp_config::LoadError;

/// Error returned when the CLI fails to start or run the server.
///
/// The underlying cause is private; render it with [`std::fmt::Display`].
#[derive(Debug, thiserror::Error)]
#[error("{kind}")]
pub struct Error {
    #[source]
    pub(crate) kind: ErrorKind,
    /// Whether the stdio handshake was already answered with this error.
    pub(crate) answered: bool,
}

impl From<ErrorKind> for Error {
    fn from(kind: ErrorKind) -> Self {
        Self { kind, answered: false }
    }
}

impl Error {
    /// Returns the process exit code that matches this error.
    ///
    /// Invalid command-line arguments keep clap's usage exit code; every
    /// other failure maps to [`ExitCode::FAILURE`].
    #[must_use]
    pub fn exit_code(&self) -> ExitCode {
        match &self.kind {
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
    Arguments(#[from] clap::Error),

    /// MCP transport failed to initialize.
    #[error("transport error: {0}")]
    Transport(#[from] rmcp::service::ServerInitializeError),

    /// The HTTP listener could not bind.
    #[error(transparent)]
    Bind(std::io::Error),

    /// Network I/O error.
    #[error(transparent)]
    Io(#[from] std::io::Error),

    /// The process environment could not be read before loading.
    ///
    /// A `DBMCP_*` value is not UTF-8, or the working directory is unreadable.
    #[error(transparent)]
    Environment(std::io::Error),

    /// The configuration could not be loaded or failed validation.
    #[error(transparent)]
    Config(#[from] LoadError),

    /// The stdio server task panicked or was cancelled.
    #[error("stdio server task terminated abnormally: {0}")]
    Task(#[from] tokio::task::JoinError),

    /// The SSH tunnel failed to start.
    #[error("server initialisation failed: {0}")]
    Ssh(dbmcp_ssh::SshError),

    /// A handler failed to initialise its redactor (e.g. fail-closed NER model load).
    #[error("server initialisation failed: {0}")]
    Privacy(String),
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

    #[test]
    fn source_keeps_the_cause_chain() {
        use std::error::Error as _;

        let error = Error::from(ErrorKind::from(load_error()));
        let kind = error.source().expect("the kind is the source");
        assert_eq!(kind.to_string(), error.to_string());
    }

    #[test]
    fn argument_error_keeps_clap_exit_code() {
        let clap_error = clap::Error::new(clap::error::ErrorKind::UnknownArgument);
        let error = Error::from(ErrorKind::from(clap_error));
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
