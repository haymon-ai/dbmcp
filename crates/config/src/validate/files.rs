//! The rules on the files a source reads; [`files`] reads the file system, [`unnamed`] does not.

use std::path::Path;

use dbmcp_types::Source;

use crate::error::{ConfigError, Diagnostic};
use crate::registry::{self, Setting};

/// Checks that each file `source` reads exists.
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
    let mut read = Vec::new();
    let database = &source.database;
    if database.ssl {
        for (setting, path) in [
            (registry::DB_SSL_CA, &database.ssl_ca),
            (registry::DB_SSL_CERT, &database.ssl_cert),
            (registry::DB_SSL_KEY, &database.ssl_key),
        ] {
            read.extend(path.as_ref().map(|path| (setting, Path::new(path))));
        }
    }
    let key = source.ssh.as_ref().and_then(|ssh| ssh.key.as_ref());
    read.extend(key.map(|key| (registry::SSH_KEY, key.as_path())));
    read.into_iter()
        .filter(|(setting, path)| !exists(*setting, path))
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
