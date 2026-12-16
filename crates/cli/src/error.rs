//! Command-line error types.
//!
//! Defines the opaque public [`Error`] returned by [`crate::parse`], the
//! internal [`ErrorKind`], and [`EnvironmentError`].

use std::process::ExitCode;

use crate::report::arguments;

/// Error returned when the command line or the process environment is unusable.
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
    pub fn exit_code(&self) -> ExitCode {
        match &self.0 {
            ErrorKind::Arguments(error) => u8::try_from(error.exit_code()).map_or(ExitCode::FAILURE, ExitCode::from),
            ErrorKind::Environment(_) => ExitCode::FAILURE,
        }
    }

    /// Returns a value-free class and problem for the waiting MCP client.
    ///
    /// The full [`std::fmt::Display`] line may quote values; it belongs on
    /// stderr only.
    #[must_use]
    pub fn client_report(&self) -> (&'static str, String) {
        match &self.0 {
            ErrorKind::Arguments(clap) => ("invalid arguments", arguments(clap)),
            ErrorKind::Environment(environment) => {
                let class = match environment {
                    EnvironmentError::NotUtf8(_) => "invalid environment",
                    EnvironmentError::WorkingDir(_) => "cannot read the working directory",
                };
                (class, self.to_string())
            }
        }
    }
}

/// Why the process environment could not be read before loading.
#[derive(Debug, thiserror::Error)]
pub(crate) enum EnvironmentError {
    #[error("{0} is not valid UTF-8")]
    NotUtf8(String),

    #[error(transparent)]
    WorkingDir(std::io::Error),
}

/// Internal causes of an [`Error`].
#[derive(Debug, thiserror::Error)]
pub(crate) enum ErrorKind {
    /// Command-line arguments could not be parsed.
    ///
    /// clap's rendered message ends with a newline, which is trimmed here.
    #[error("{}", .0.to_string().trim_end())]
    Arguments(clap::Error),

    /// The process environment could not be read before loading.
    #[error(transparent)]
    Environment(#[from] EnvironmentError),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argument_error_keeps_clap_exit_code() {
        let clap_error = clap::Error::new(clap::error::ErrorKind::UnknownArgument);
        let error = Error::from(ErrorKind::Arguments(clap_error));
        assert_eq!(error.exit_code(), ExitCode::from(2));
    }

    #[test]
    fn client_report_classes_each_failure() {
        let class = |kind: ErrorKind| Error::from(kind).client_report().0;
        let unknown = crate::cli::command("dbmcp", "0.0.0", "")
            .try_get_matches_from(["dbmcp", "--bogus"])
            .expect_err("unknown flag");
        assert_eq!(class(ErrorKind::Arguments(unknown)), "invalid arguments");
        assert_eq!(
            class(ErrorKind::Environment(EnvironmentError::WorkingDir(
                std::io::Error::other("x")
            ))),
            "cannot read the working directory"
        );
        assert_eq!(
            class(ErrorKind::Environment(EnvironmentError::NotUtf8(
                "DBMCP_DB_NAME".into()
            ))),
            "invalid environment"
        );
    }

    #[test]
    fn environment_errors_exit_with_failure() {
        let error = Error::from(ErrorKind::Environment(EnvironmentError::NotUtf8(
            "DBMCP_DB_NAME".into(),
        )));
        assert_eq!(error.exit_code(), ExitCode::FAILURE);
        assert_eq!(error.to_string(), "DBMCP_DB_NAME is not valid UTF-8");
    }
}
