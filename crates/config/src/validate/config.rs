//! Validation of the composed config.

use crate::error::{ConfigError, Diagnostic, into_result};
use crate::registry;
use dbmcp_types::{Config, source};

/// Validates every section and the rules spanning sections.
///
/// Also rejects an SSH tunnel with the `SQLite` backend and a set
/// `ssh.local_port` an earlier source pins too. Each source's
/// problems name its id (see [`Diagnostic::entry`]).
///
/// # Errors
///
/// Returns one [`Diagnostic`] per failing rule.
pub(crate) fn config(config: &Config) -> Result<(), Vec<Diagnostic>> {
    let mut errors = Vec::new();
    for entry in &config.sources {
        let mut own = super::source(&entry.source).err().unwrap_or_default();
        if let Some(section) = &entry.ssh {
            if entry.source.backend == source::Backend::Sqlite {
                own.push(
                    Diagnostic::new(ConfigError::SshSqliteUnsupported)
                        .involving(&[registry::SSH_HOST, registry::SOURCE_BACKEND]),
                );
            }
            own.extend(super::ssh(section).err().into_iter().flatten());
        }
        // An unset local port is ephemeral; a set one binds one listener.
        let port = entry.ssh.as_ref().and_then(|ssh| ssh.local_port);
        if let Some(first) = config
            .sources
            .iter()
            .take_while(|other| other.id != entry.id)
            .find(|other| port.is_some() && other.ssh.as_ref().and_then(|ssh| ssh.local_port) == port)
        {
            own.push(
                Diagnostic::new(ConfigError::SharedSshLocalPort(first.id.clone()))
                    .involving(&[registry::SSH_LOCAL_PORT]),
            );
        }
        errors.extend(own.into_iter().map(|diagnostic| diagnostic.entry(&entry.id)));
    }
    if let Some(section) = &config.http {
        errors.extend(super::http(section).err().into_iter().flatten());
    }
    into_result(errors)
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::time::Duration;

    use super::*;
    use crate::validate::http::tests::config_with_host;
    use crate::validate::source::tests::source_config;
    use crate::validate::ssh::tests::ssh_config;
    use dbmcp_types::{Source, Transport, http, ssh, telemetry};

    fn mysql() -> source::Config {
        source::Config {
            port: 3306,
            user: "root".into(),
            password: Some("secret".into()),
            ..source::Config::default()
        }
    }

    /// A stdio config serving one source.
    fn serving(source: source::Config, ssh: Option<ssh::Config>) -> Config {
        Config {
            transport: Transport::Stdio,
            sources: vec![Source {
                id: Source::DEFAULT_ID.into(),
                source,
                privacy: None,
                ssh,
            }],
            http: None,
            telemetry: Err(telemetry::Off::Mode),
        }
    }

    fn sqlite() -> source::Config {
        source::Config {
            database: Some("x.db".into()),
            ..source_config(source::Backend::Sqlite)
        }
    }

    #[test]
    fn valid_config_passes() {
        let config = serving(mysql(), Some(ssh_config()));
        super::config(&config).expect("valid config");
    }

    #[test]
    fn ssh_on_sqlite_is_rejected() {
        let config = serving(sqlite(), Some(ssh_config()));
        let errors = super::config(&config).expect_err("ssh on sqlite must fail");
        let [diagnostic] = errors.as_slice() else {
            panic!("expected one diagnostic: {errors:?}");
        };
        assert_matches!(diagnostic.error, ConfigError::SshSqliteUnsupported);
        let involved: Vec<&str> = diagnostic.involved.iter().map(|(setting, _)| setting.path).collect();
        assert_eq!(involved, ["ssh.host", "source.backend"]);
    }

    #[test]
    fn sqlite_without_ssh_passes() {
        let config = serving(sqlite(), None);
        super::config(&config).expect("sqlite without ssh");
    }

    #[test]
    fn source_rules_run() {
        let config = serving(
            source::Config {
                database: None,
                ..sqlite()
            },
            None,
        );
        let errors = super::config(&config).expect_err("sqlite without name must fail");
        assert_matches!(errors[0].error, ConfigError::MissingSqliteDatabase, "{errors:?}");
    }

    #[test]
    fn http_rules_run_when_present() {
        let config = Config {
            transport: Transport::Http,
            http: Some(config_with_host(" ")),
            ..serving(mysql(), None)
        };
        let errors = super::config(&config).expect_err("empty http host must fail");
        assert_matches!(errors[0].error, ConfigError::EmptyHttpHost, "{errors:?}");
    }

    #[test]
    fn ssh_rules_run_when_present() {
        let config = serving(
            mysql(),
            Some(ssh::Config {
                user: String::new(),
                ..ssh_config()
            }),
        );
        let errors = super::config(&config).expect_err("ssh without user must fail");
        assert_matches!(errors[0].error, ConfigError::MissingSshUser, "{errors:?}");
    }

    #[test]
    fn sources_share_no_ssh_local_port() {
        let tunnel = |local_port| {
            Some(ssh::Config {
                local_port,
                ..ssh_config()
            })
        };
        let entry = |id: &str, ssh| Source {
            id: id.into(),
            source: mysql(),
            privacy: None,
            ssh,
        };
        let config = |ports: [Option<u16>; 3]| Config {
            sources: vec![
                entry("sales", tunnel(ports[0])),
                entry("hr", tunnel(ports[1])),
                entry("ops", tunnel(ports[2])),
            ],
            ..serving(mysql(), None)
        };
        super::config(&config([None, None, None])).expect("ephemeral ports");
        super::config(&config([Some(4000), Some(4001), None])).expect("distinct ports");
        let errors = super::config(&config([Some(4000), None, Some(4000)])).expect_err("shared port");
        let [diagnostic] = errors.as_slice() else {
            panic!("expected one diagnostic: {errors:?}");
        };
        assert_eq!(diagnostic.entry.as_deref(), Some("ops"));
        assert_eq!(
            diagnostic.to_string(),
            "sources.ops.ssh.local_port repeats the port of source sales"
        );
    }

    #[test]
    fn config_debug_redacts_every_secret() {
        let ssh = ssh::Config {
            host: "bastion".into(),
            port: ssh::Config::DEFAULT_PORT,
            user: "deploy".into(),
            password: Some("hunter2-ssh-password".into()),
            key: None,
            key_passphrase: Some("hunter2-passphrase".into()),
            known_hosts: None,
            strict_host_key_checking: ssh::StrictHostKeyChecking::Yes,
            keepalive_interval: Duration::ZERO,
            local_port: None,
        };
        let source = source::Config {
            password: Some("hunter2-db-password".into()),
            ..source::Config::default()
        };
        let config = Config {
            transport: Transport::Http,
            http: Some(http::Config {
                host: http::Config::DEFAULT_HOST.into(),
                port: http::Config::DEFAULT_PORT,
                allowed_origins: http::Config::default_allowed_origins(),
                allowed_hosts: http::Config::default_allowed_hosts(),
                auth_token: Some("hunter2-token".into()),
                allow_unauthenticated: false,
            }),
            ..serving(source, Some(ssh))
        };
        let debug = format!("{config:?}");
        assert!(!debug.contains("hunter2"), "secret leaked: {debug}");
        assert_eq!(debug.matches("[REDACTED]").count(), 4, "{debug}");
    }
}
