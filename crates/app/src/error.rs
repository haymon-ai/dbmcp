//! Application-level error types.
//!
//! Defines the opaque [`Error`] [`crate::App`] fails to start or serve with,
//! and the internal [`ErrorKind`] used for startup and transport failures.
//! A rejected command line is `dbmcp-cli`'s error, reported before either.

use dbmcp_config::LoadError;

/// Error returned when the application fails to start or to serve.
///
/// The underlying cause is private; render it with [`std::fmt::Display`].
#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub(crate) struct Error(#[from] pub(crate) ErrorKind);

/// Internal causes of an [`Error`].
#[derive(Debug, thiserror::Error)]
pub(crate) enum ErrorKind {
    /// MCP transport failed to initialize.
    #[error("transport error: {0}")]
    Transport(Box<rmcp::service::ServerInitializeError>),

    /// The HTTP listener could not bind.
    #[error(transparent)]
    Bind(std::io::Error),

    /// Network I/O error.
    #[error(transparent)]
    Io(#[from] std::io::Error),

    /// The configuration could not be loaded or failed validation.
    #[error(transparent)]
    Config(#[from] LoadError),

    /// The stdio server task panicked or was cancelled.
    #[error("stdio server task terminated abnormally: {0}")]
    Task(tokio::task::JoinError),

    /// The SSH tunnel failed to start.
    #[error("server initialisation failed: {0}")]
    Ssh(dbmcp_ssh::SshError),

    /// The redactor failed to initialise (e.g. fail-closed NER model load).
    #[error("server initialisation failed: {0}")]
    Privacy(dbmcp_policy::RedactorInitError),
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
        let closed = rmcp::service::ServerInitializeError::ConnectionClosed("initialize request".into());
        let panicked = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime builds")
            .block_on(async { tokio::spawn(async { panic!("server task panics") }).await })
            .expect_err("the task panics");
        for kind in [
            ErrorKind::Transport(Box::new(closed)),
            ErrorKind::Bind(io()),
            ErrorKind::Io(io()),
            ErrorKind::Config(load_error()),
            ErrorKind::Task(panicked),
            ErrorKind::Ssh(dbmcp_ssh::SshError::MissingCredentials),
            ErrorKind::Privacy(dbmcp_policy::RedactorInitError::Ner("model".into())),
        ] {
            assert_cause_shown_once(kind);
        }
    }

    #[test]
    fn config_errors_render_verbatim() {
        let error = Error::from(ErrorKind::from(load_error()));
        assert!(
            error
                .to_string()
                .starts_with("failed to read config file /nonexistent/dbmcp.yaml")
        );
    }
}
