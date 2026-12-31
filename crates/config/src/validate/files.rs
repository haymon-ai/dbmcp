//! The rules that read the file system, apart so that a portable check leaves them out.

use std::path::Path;

use dbmcp_types::Source;

use crate::error::{ConfigError, Diagnostic};
use crate::registry;

/// Checks that each file `source` reads exists.
pub(crate) fn files(source: &Source) -> Vec<Diagnostic> {
    let mut missing = Vec::new();
    let database = &source.database;
    if database.ssl {
        for (setting, path) in [
            (registry::DB_SSL_CA, &database.ssl_ca),
            (registry::DB_SSL_CERT, &database.ssl_cert),
            (registry::DB_SSL_KEY, &database.ssl_key),
        ] {
            if path.as_ref().is_some_and(|path| !Path::new(path).exists()) {
                missing.push(setting);
            }
        }
    }
    let key = source.ssh.as_ref().and_then(|ssh| ssh.key.as_ref());
    if key.is_some_and(|key| !key.is_file()) {
        missing.push(registry::SSH_KEY);
    }
    let missing = missing.into_iter();
    missing
        .map(|setting| Diagnostic::new(ConfigError::FileNotFound(setting.path)).involving(&[setting]))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use dbmcp_types::{SourceId, database, ssh};

    use super::*;
    use crate::validate::ssh::tests::ssh_config;

    #[track_caller]
    fn missing(database: database::Config, key: Option<PathBuf>) -> Vec<String> {
        let source = Source {
            id: SourceId::default(),
            database,
            privacy: None,
            ssh: Some(ssh::Config { key, ..ssh_config() }),
        };
        files(&source).iter().map(ToString::to_string).collect()
    }

    fn tls(ssl: bool) -> database::Config {
        database::Config {
            ssl,
            ssl_ca: Some("/nope/ca.pem".into()),
            ssl_cert: Some("/nope/cert.pem".into()),
            ssl_key: Some("/nope/key.pem".into()),
            ..database::Config::default()
        }
    }

    #[test]
    fn every_missing_file_is_reported_in_setting_order() {
        assert_eq!(
            missing(tls(true), Some("/nope/id_ed25519".into())),
            [
                "database.ssl_ca: file not found",
                "database.ssl_cert: file not found",
                "database.ssl_key: file not found",
                "ssh.key: file not found",
            ]
        );
    }

    #[test]
    fn tls_files_count_only_with_ssl_on() {
        assert_eq!(missing(tls(false), None), [""; 0]);
    }

    #[test]
    fn an_ssh_key_that_is_a_directory_is_missing() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            missing(database::Config::default(), Some(dir.path().to_path_buf())),
            ["ssh.key: file not found"]
        );
    }
}
