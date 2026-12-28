//! Why [`crate::App`] failed to start or serve, and why the sources failed to build.

use dbmcp_config::LoadError;

#[derive(Debug, thiserror::Error)]
pub(crate) enum ErrorKind {
    #[error("transport error: {0}")]
    Transport(Box<rmcp::service::ServerInitializeError>),

    #[error(transparent)]
    Bind(std::io::Error),

    #[error(transparent)]
    Io(#[from] std::io::Error),

    #[error(transparent)]
    Config(#[from] LoadError),

    /// The transport task panicked or was cancelled, or the stdio service
    /// task did; its `JoinError` is dropped, since a panic payload may quote values.
    #[error("server transport task terminated abnormally")]
    Task,

    /// A lifecycle step panicked; the payload is dropped, as [`Self::Task`]'s is.
    #[error("a lifecycle step panicked")]
    Panicked,

    /// A source failed to build; its cause shows in the message, not `source()`.
    #[error("server initialisation failed: {0}")]
    Source(SourceError),

    /// An extension refused its sections (`invalid settings`) or its `init`
    /// (`extension`); `problems` are value-free, and the load `warnings` feed
    /// the failed-start answer.
    #[error("{class}: {}", problems.join("; "))]
    Extension {
        class: &'static str,
        problems: Vec<String>,
        warnings: Vec<String>,
    },

    /// The reason is value-free.
    #[error("config storage failed: {0}")]
    Storage(String),

    /// The reason is value-free.
    #[error("the source catalog cannot be read: {0}")]
    Catalog(String),

    /// One reason per source.
    #[error("no source of the catalog can be set up: {}", .0.join("; "))]
    Unserved(Vec<String>),
}

impl From<SourceError> for ErrorKind {
    fn from(error: SourceError) -> Self {
        Self::Source(error)
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum SourceError {
    /// `id` is set beside other sources.
    #[error("{}{error}", named(id.as_deref()))]
    Ssh {
        id: Option<Box<str>>,
        error: Box<dbmcp_ssh::SshError>,
    },

    #[error(transparent)]
    Privacy(dbmcp_policy::RedactorInitError),
}

pub(crate) fn named(id: Option<&str>) -> String {
    id.map_or_default(|id| format!("source `{id}`: "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbmcp_config::LoadOptions;

    fn load_error() -> LoadError {
        let mut options = LoadOptions::default();
        options.config_files = vec!["/nonexistent/dbmcp.yaml".into()];
        dbmcp_config::load(&options).expect_err("missing config file")
    }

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
            ErrorKind::Panicked,
            ErrorKind::Catalog("store unreachable".into()),
            ErrorKind::Unserved(vec!["source `crm`: bad key".into()]),
            ErrorKind::from(SourceError::Ssh {
                id: Some("sales".into()),
                error: Box::new(dbmcp_ssh::SshError::MissingCredentials),
            }),
            ErrorKind::from(SourceError::Privacy(dbmcp_policy::RedactorInitError::Ner(
                "model".into(),
            ))),
        ] {
            assert_cause_shown_once(&kind);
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
