//! Validation rules for the `database` section.

use dbmcp_types::database;

use crate::error::{ConfigError, Diagnostic, into_result};
use crate::registry;

pub(crate) fn database(config: &database::Config) -> Result<(), Vec<Diagnostic>> {
    let mut errors = Vec::new();

    if config.backend == database::Backend::Sqlite && config.name.as_deref().unwrap_or_default().is_empty() {
        errors.push(
            Diagnostic::new(ConfigError::MissingSqliteDatabase)
                .involving(&[registry::DB_BACKEND])
                .missing(&[registry::DB_NAME]),
        );
    }

    if config.max_query_timeout > 0 {
        let involving = &[registry::DB_QUERY_TIMEOUT, registry::DB_MAX_QUERY_TIMEOUT];
        if config.query_timeout == 0 {
            errors.push(Diagnostic::new(ConfigError::MaxQueryTimeoutWithoutTimeout).involving(involving));
        } else if config.max_query_timeout < config.query_timeout {
            errors.push(Diagnostic::new(ConfigError::MaxQueryTimeoutBelowTimeout).involving(involving));
        }
    }

    into_result(errors)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::assert_matches;

    pub(crate) fn database_config(backend: database::Backend) -> database::Config {
        database::Config {
            backend,
            port: backend.default_port(),
            user: backend.default_user().into(),
            ..database::Config::default()
        }
    }

    #[test]
    fn validate_checks_max_query_timeout_against_query_timeout() {
        let config = |query_timeout, max_query_timeout| database::Config {
            query_timeout,
            max_query_timeout,
            ..database::Config::default()
        };
        for (timeout, max) in [(30, 30), (30, 120), (30, 0), (0, 0)] {
            assert!(super::database(&config(timeout, max)).is_ok(), "{timeout}/{max}");
        }

        let errors = super::database(&config(0, 60)).expect_err("cap without a timeout");
        assert_matches!(errors[0].error, ConfigError::MaxQueryTimeoutWithoutTimeout);
        let errors = super::database(&config(30, 10)).expect_err("cap below the timeout");
        assert_matches!(errors[0].error, ConfigError::MaxQueryTimeoutBelowTimeout);
    }

    #[test]
    fn validate_rejects_sqlite_with_none_name() {
        let config = database::Config {
            backend: database::Backend::Sqlite,
            name: None,
            ..database::Config::default()
        };
        let errors = super::database(&config).expect_err("sqlite without name must fail");
        assert!(
            errors
                .iter()
                .any(|e| matches!(&e.error, ConfigError::MissingSqliteDatabase))
        );
    }

    #[test]
    fn validate_rejects_sqlite_with_empty_name() {
        let config = database::Config {
            backend: database::Backend::Sqlite,
            name: Some(String::new()),
            ..database::Config::default()
        };
        let errors = super::database(&config).expect_err("empty sqlite name must fail");
        assert!(
            errors
                .iter()
                .any(|e| matches!(&e.error, ConfigError::MissingSqliteDatabase))
        );
    }
}
