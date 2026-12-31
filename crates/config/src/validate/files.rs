//! The rules on the files a source reads.

use std::path::Path;

use dbmcp_types::Source;

use crate::error::{ConfigError, Diagnostic};
use crate::registry::{self, Setting};

pub(crate) fn files(source: &Source) -> Vec<Diagnostic> {
    missing(source, |setting, path| {
        if setting == registry::SSH_KEY {
            path.is_file()
        } else {
            path.exists()
        }
    })
}

/// The problems of [`files`] that every machine finds: an empty path names no file.
pub(crate) fn unnamed(source: &Source) -> Vec<Diagnostic> {
    missing(source, |_, path| !path.is_empty())
}

fn missing(source: &Source, exists: impl Fn(Setting, &Path) -> bool) -> Vec<Diagnostic> {
    let tls = source.database.ssl.then_some(&source.database);
    [
        (
            registry::DB_SSL_CA,
            tls.and_then(|tls| tls.ssl_ca.as_deref()).map(Path::new),
        ),
        (
            registry::DB_SSL_CERT,
            tls.and_then(|tls| tls.ssl_cert.as_deref()).map(Path::new),
        ),
        (
            registry::DB_SSL_KEY,
            tls.and_then(|tls| tls.ssl_key.as_deref()).map(Path::new),
        ),
        (
            registry::SSH_KEY,
            source.ssh.as_ref().and_then(|ssh| ssh.key.as_deref()),
        ),
    ]
    .into_iter()
    .filter(|(setting, path)| path.is_some_and(|path| !exists(*setting, path)))
    .map(|(setting, _)| Diagnostic::new(ConfigError::FileNotFound(setting.path)).involving(&[setting]))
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
