//! Why [`crate::App`] failed to start or serve, and why a source failed to build.

use dbmcp_config::LoadError;

/// Why [`crate::App`] failed to start or serve.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ErrorKind {
    #[error("transport error: {0}")]
    Transport(Box<rmcp::service::ServerInitializeError>),

    /// The HTTP listener could not bind.
    #[error(transparent)]
    Bind(std::io::Error),

    #[error(transparent)]
    Io(#[from] std::io::Error),

    #[error(transparent)]
    Config(#[from] LoadError),

    /// The stdio server task panicked or was cancelled; its `JoinError` is
    /// dropped, since a panic payload may quote values.
    #[error("stdio server task terminated abnormally")]
    Task,

    /// The hot reload task panicked while serving; its `JoinError` is
    /// dropped, since a panic payload may quote values.
    #[error("hot reload task terminated abnormally")]
    Reload,

    /// A source's SSH tunnel failed to start; `id` is set beside other sources.
    #[error("server initialisation failed: {}{error}", named(id.as_deref()))]
    Ssh {
        id: Option<Box<str>>,
        error: Box<dbmcp_ssh::SshError>,
    },

    /// An extension refused its sections (`invalid settings`) or its `init`
    /// (`extension`); `problems` are value-free, and `transport` and the load
    /// `warnings` feed the failed-start answer.
    #[error("{class}: {}", problems.join("; "))]
    Extension {
        class: &'static str,
        problems: Vec<String>,
        transport: dbmcp_types::Transport,
        warnings: Vec<String>,
    },

    /// The build's storage failed its first load; the reason is value-free.
    #[error("config storage failed: {0}")]
    Storage(String),

    /// Privacy failed to initialise (NER model load or random key).
    #[error("server initialisation failed: {0}")]
    Privacy(dbmcp_policy::RedactorInitError),
}

impl From<SourceError> for ErrorKind {
    fn from(error: SourceError) -> Self {
        match error {
            SourceError::Ssh { id, error } => Self::Ssh { id, error },
            SourceError::Privacy(error) => Self::Privacy(error),
        }
    }
}

/// Why a source could not be built.
#[derive(Debug, thiserror::Error)]
pub(crate) enum SourceError {
    /// Its SSH tunnel failed to start; `id` is set beside other sources.
    #[error("{}{error}", named(id.as_deref()))]
    Ssh {
        id: Option<Box<str>>,
        error: Box<dbmcp_ssh::SshError>,
    },

    /// Its privacy failed to build.
    #[error(transparent)]
    Privacy(dbmcp_policy::RedactorInitError),
}

/// How [`crate::App`] failed, and whether that was answered yet.
#[derive(Debug)]
pub(crate) struct Failure {
    pub(crate) error: ErrorKind,
    pub(crate) answered: bool,
}

impl From<ErrorKind> for Failure {
    fn from(error: ErrorKind) -> Self {
        Self { error, answered: false }
    }
}

/// The `` source `id`: `` prefix of a named source's problem; empty without one.
pub(crate) fn named(id: Option<&str>) -> String {
    id.map_or_default(|id| format!("source `{id}`: "))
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
    fn assert_cause_shown_once(error: &dyn std::error::Error) {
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
        for kind in [
            ErrorKind::Transport(Box::new(closed)),
            ErrorKind::Bind(io()),
            ErrorKind::Io(io()),
            ErrorKind::Config(load_error()),
            ErrorKind::Task,
            ErrorKind::Ssh {
                id: Some("sales".into()),
                error: Box::new(dbmcp_ssh::SshError::MissingCredentials),
            },
            ErrorKind::Privacy(dbmcp_policy::RedactorInitError::Ner("model".into())),
        ] {
            assert_cause_shown_once(&kind);
        }
        for error in [
            SourceError::Ssh {
                id: Some("sales".into()),
                error: Box::new(dbmcp_ssh::SshError::MissingCredentials),
            },
            SourceError::Privacy(dbmcp_policy::RedactorInitError::Ner("model".into())),
        ] {
            assert_cause_shown_once(&error);
        }
    }

    #[test]
    fn config_errors_render_verbatim() {
        let error = ErrorKind::from(load_error());
        assert!(
            error
                .to_string()
                .starts_with("failed to read config file /nonexistent/dbmcp.yaml")
        );
    }
}
