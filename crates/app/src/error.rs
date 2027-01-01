//! Why [`crate::App`] failed to start or serve, and why the sources failed to build.

use dbmcp_config::{LoadError, Problem};

use crate::check::CheckError;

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

    /// Every source is invalid, or an extension refused its sections or its `init`.
    ///
    /// `problems` are value-free; `warnings` feed the failed-start answer.
    #[error("{class}: {}", problems.join("; "))]
    Refused {
        class: &'static str,
        problems: Vec<String>,
        warnings: Vec<Problem>,
    },

    /// The reason is value-free.
    #[error("config storage failed: {0}")]
    Storage(String),

    /// The reason is value-free.
    #[error("the source catalog cannot be read: {0}")]
    Catalog(String),

    #[error("no source can be set up:{}", bullets(.reasons))]
    Unserved {
        /// The reasons of a catalog's sources are never shown to a client.
        catalog: bool,
        reasons: Vec<Unserved>,
    },
}

impl ErrorKind {
    /// Why a start left the stored documents, as logged and settled: value-free.
    pub(crate) fn left(&self) -> &'static str {
        match self {
            Self::Storage(_) => "storage",
            Self::Refused { class: "extension", .. } => "extension",
            Self::Panicked => "panicked",
            Self::Config(_) | Self::Refused { .. } | Self::Source(_) | Self::Unserved { .. } => "load",
            Self::Transport(_) | Self::Bind(_) | Self::Io(_) | Self::Task | Self::Catalog(_) => "start",
        }
    }
}

fn bullets(reasons: &[Unserved]) -> String {
    let bullets: Vec<String> = reasons.iter().map(|reason| format!("\n  - {reason}")).collect();
    bullets.concat()
}

/// Why one source does not serve.
#[derive(Debug, thiserror::Error)]
#[error("source `{id}`: {cause}")]
pub(crate) struct Unserved {
    pub(crate) id: Box<str>,
    pub(crate) cause: Cause,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum Cause {
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    SetUp(SourceError),
}

impl From<CheckError> for ErrorKind {
    fn from(error: CheckError) -> Self {
        match error {
            CheckError::Storage(reason) => Self::Storage(reason),
            CheckError::Load(error) => Self::Config(error),
            CheckError::Sections { problems, warnings } => Self::Refused {
                class: "invalid settings",
                problems,
                warnings,
            },
            CheckError::Model { reason, .. } => {
                Self::Source(SourceError::Privacy(dbmcp_policy::RedactorInitError::Ner(reason)))
            }
        }
    }
}

impl From<SourceError> for ErrorKind {
    fn from(error: SourceError) -> Self {
        Self::Source(error)
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum SourceError {
    #[error("{0}")]
    Ssh(Box<dbmcp_ssh::SshError>),

    #[error(transparent)]
    Privacy(dbmcp_policy::RedactorInitError),

    #[error("it was closed")]
    Closed,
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
            ErrorKind::Unserved {
                catalog: false,
                reasons: vec![Unserved {
                    id: "crm".into(),
                    cause: Cause::SetUp(SourceError::Closed),
                }],
            },
            ErrorKind::from(SourceError::Ssh(Box::new(dbmcp_ssh::SshError::MissingCredentials))),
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
