//! Validation rules for the `database` section.

use dbmcp_types::database;

use crate::error::{ConfigError, Diagnostic, into_result};
use crate::registry;

/// Validates the `database` section.
///
/// Rules enforced:
/// - `backend == Sqlite` requires `name` to be `Some(non-empty)`.
/// - `ssl == true` requires every set `ssl_ca` / `ssl_cert` / `ssl_key` path to exist.
///
/// # Errors
///
/// Returns one [`Diagnostic`] per failing rule.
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
            errors.push(
                Diagnostic::new(ConfigError::MaxQueryTimeoutBelowTimeout(
                    config.max_query_timeout,
                    config.query_timeout,
                ))
                .involving(involving),
            );
        }
    }

    if config.ssl {
        for (setting, path) in [
            (registry::DB_SSL_CA, &config.ssl_ca),
            (registry::DB_SSL_CERT, &config.ssl_cert),
            (registry::DB_SSL_KEY, &config.ssl_key),
        ] {
            if let Some(path) = path
                && !std::path::Path::new(path).exists()
            {
                errors
                    .push(Diagnostic::new(ConfigError::FileNotFound(setting.path, path.clone())).involving(&[setting]));
            }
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
        assert_matches!(errors[0].error, ConfigError::MaxQueryTimeoutBelowTimeout(10, 30));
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

    #[test]
    fn validate_rejects_missing_ssl_ca_path() {
        let config = database::Config {
            ssl: true,
            ssl_ca: Some("/nonexistent/ca.pem".into()),
            ..database::Config::default()
        };
        let errors = super::database(&config).expect_err("missing ssl ca must fail");
        assert!(errors.iter().any(|e| matches!(
            &e.error,
            ConfigError::FileNotFound(name, path)
                if *name == "database.ssl_ca" && path == "/nonexistent/ca.pem"
        )));
    }

    #[test]
    fn validate_collects_all_three_missing_ssl_paths_in_ca_cert_key_order() {
        let config = database::Config {
            ssl: true,
            ssl_ca: Some("/nope/ca.pem".into()),
            ssl_cert: Some("/nope/cert.pem".into()),
            ssl_key: Some("/nope/key.pem".into()),
            ..database::Config::default()
        };
        let errors = super::database(&config).expect_err("three missing files must fail");
        assert_eq!(errors.len(), 3);
        assert_matches!(&errors[0].error, ConfigError::FileNotFound(name, _) if *name == "database.ssl_ca");
        assert_matches!(&errors[1].error, ConfigError::FileNotFound(name, _) if *name == "database.ssl_cert");
        assert_matches!(&errors[2].error, ConfigError::FileNotFound(name, _) if *name == "database.ssl_key");
    }

    #[test]
    fn validate_skips_ssl_checks_when_ssl_disabled() {
        let config = database::Config {
            ssl: false,
            ssl_ca: Some("/nonexistent/ca.pem".into()),
            ..database::Config::default()
        };
        super::database(&config).expect("ssl off must skip cert checks");
    }

    #[test]
    fn validate_accumulates_sqlite_name_and_ssl_errors() {
        let config = database::Config {
            backend: database::Backend::Sqlite,
            name: None,
            ssl: true,
            ssl_ca: Some("/nope/ca.pem".into()),
            ..database::Config::default()
        };
        let errors = super::database(&config).expect_err("must fail");
        assert!(
            errors
                .iter()
                .any(|e| matches!(&e.error, ConfigError::MissingSqliteDatabase))
        );
        assert!(errors.iter().any(|e| matches!(
            &e.error,
            ConfigError::FileNotFound(name, _) if *name == "database.ssl_ca"
        )));
    }
}
