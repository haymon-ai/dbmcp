//! Validation rules for the `source` section.

use dbmcp_types::source;

use crate::error::{ConfigError, Diagnostic, into_result};
use crate::registry;

/// Validates the `source` section.
///
/// Rules enforced:
/// - `backend == Sqlite` requires `database` to be `Some(non-empty)`.
/// - `ssl == true` requires every set `ssl_ca` / `ssl_cert` / `ssl_key` path to exist.
///
/// # Errors
///
/// Returns one [`Diagnostic`] per failing rule.
pub(crate) fn source(config: &source::Config) -> Result<(), Vec<Diagnostic>> {
    let mut errors = Vec::new();

    if config.backend == source::Backend::Sqlite && config.database.as_deref().unwrap_or_default().is_empty() {
        errors.push(
            Diagnostic::new(ConfigError::MissingSqliteDatabase)
                .involving(&[registry::SOURCE_BACKEND])
                .missing(&[registry::SOURCE_DATABASE]),
        );
    }

    if config.max_query_timeout > 0 {
        let involving = &[registry::SOURCE_QUERY_TIMEOUT, registry::SOURCE_MAX_QUERY_TIMEOUT];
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
            (registry::SOURCE_SSL_CA, &config.ssl_ca),
            (registry::SOURCE_SSL_CERT, &config.ssl_cert),
            (registry::SOURCE_SSL_KEY, &config.ssl_key),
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

    pub(crate) fn source_config(backend: source::Backend) -> source::Config {
        source::Config {
            backend,
            port: backend.default_port(),
            user: backend.default_user().into(),
            ..source::Config::default()
        }
    }

    #[test]
    fn validate_checks_max_query_timeout_against_query_timeout() {
        let config = |query_timeout, max_query_timeout| source::Config {
            query_timeout,
            max_query_timeout,
            ..source::Config::default()
        };
        for (timeout, max) in [(30, 30), (30, 120), (30, 0), (0, 0)] {
            assert!(super::source(&config(timeout, max)).is_ok(), "{timeout}/{max}");
        }

        let errors = super::source(&config(0, 60)).expect_err("cap without a timeout");
        assert_matches!(errors[0].error, ConfigError::MaxQueryTimeoutWithoutTimeout);
        let errors = super::source(&config(30, 10)).expect_err("cap below the timeout");
        assert_matches!(errors[0].error, ConfigError::MaxQueryTimeoutBelowTimeout(10, 30));
    }

    #[test]
    fn validate_rejects_sqlite_with_none_name() {
        let config = source::Config {
            backend: source::Backend::Sqlite,
            database: None,
            ..source::Config::default()
        };
        let errors = super::source(&config).expect_err("sqlite without name must fail");
        assert!(
            errors
                .iter()
                .any(|e| matches!(&e.error, ConfigError::MissingSqliteDatabase))
        );
    }

    #[test]
    fn validate_rejects_sqlite_with_empty_name() {
        let config = source::Config {
            backend: source::Backend::Sqlite,
            database: Some(String::new()),
            ..source::Config::default()
        };
        let errors = super::source(&config).expect_err("empty sqlite name must fail");
        assert!(
            errors
                .iter()
                .any(|e| matches!(&e.error, ConfigError::MissingSqliteDatabase))
        );
    }

    #[test]
    fn validate_rejects_missing_ssl_ca_path() {
        let config = source::Config {
            ssl: true,
            ssl_ca: Some("/nonexistent/ca.pem".into()),
            ..source::Config::default()
        };
        let errors = super::source(&config).expect_err("missing ssl ca must fail");
        assert!(errors.iter().any(|e| matches!(
            &e.error,
            ConfigError::FileNotFound(name, path)
                if *name == "source.ssl_ca" && path == "/nonexistent/ca.pem"
        )));
    }

    #[test]
    fn validate_collects_all_three_missing_ssl_paths_in_ca_cert_key_order() {
        let config = source::Config {
            ssl: true,
            ssl_ca: Some("/nope/ca.pem".into()),
            ssl_cert: Some("/nope/cert.pem".into()),
            ssl_key: Some("/nope/key.pem".into()),
            ..source::Config::default()
        };
        let errors = super::source(&config).expect_err("three missing files must fail");
        assert_eq!(errors.len(), 3);
        assert_matches!(&errors[0].error, ConfigError::FileNotFound(name, _) if *name == "source.ssl_ca");
        assert_matches!(&errors[1].error, ConfigError::FileNotFound(name, _) if *name == "source.ssl_cert");
        assert_matches!(&errors[2].error, ConfigError::FileNotFound(name, _) if *name == "source.ssl_key");
    }

    #[test]
    fn validate_skips_ssl_checks_when_ssl_disabled() {
        let config = source::Config {
            ssl: false,
            ssl_ca: Some("/nonexistent/ca.pem".into()),
            ..source::Config::default()
        };
        super::source(&config).expect("ssl off must skip cert checks");
    }

    #[test]
    fn validate_accumulates_sqlite_name_and_ssl_errors() {
        let config = source::Config {
            backend: source::Backend::Sqlite,
            database: None,
            ssl: true,
            ssl_ca: Some("/nope/ca.pem".into()),
            ..source::Config::default()
        };
        let errors = super::source(&config).expect_err("must fail");
        assert!(
            errors
                .iter()
                .any(|e| matches!(&e.error, ConfigError::MissingSqliteDatabase))
        );
        assert!(errors.iter().any(|e| matches!(
            &e.error,
            ConfigError::FileNotFound(name, _) if *name == "source.ssl_ca"
        )));
    }
}
