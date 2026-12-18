//! Why [`crate::App`] failed to start or serve.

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

    #[error("stdio server task terminated abnormally: {0}")]
    Task(tokio::task::JoinError),

    /// A source's SSH tunnel could not start; `id` names it beside other sources.
    #[error("server initialisation failed: {}{error}", named(id.as_deref()))]
    Ssh {
        id: Option<Box<str>>,
        error: Box<dbmcp_ssh::SshError>,
    },

    /// The privacy state failed to initialise (e.g. fail-closed NER model load).
    ///
    /// `id` names a source's own failure beside other sources; a shared key or model failure has none.
    #[error("server initialisation failed: {}{error}", named(id.as_deref()))]
    Privacy {
        id: Option<Box<str>>,
        error: dbmcp_policy::RedactorInitError,
    },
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
    fn assert_cause_shown_once(error: &ErrorKind) {
        use std::error::Error as _;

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
            ErrorKind::Ssh {
                id: Some("sales".into()),
                error: Box::new(dbmcp_ssh::SshError::MissingCredentials),
            },
            ErrorKind::Privacy {
                id: None,
                error: dbmcp_policy::RedactorInitError::Ner("model".into()),
            },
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
