//! One config setting per start, picked at random, as a closed key and state.
//!
//! Each start sends one [`Key`] and its effective state, never a value the
//! user typed; across many processes the shares estimate every setting's.

use dbmcp_types::Config;
use dbmcp_types::database::Backend;
use dbmcp_types::privacy::Mode;
use opentelemetry::KeyValue;

/// A sampled setting; its spelling is the `dbmcp.config.key` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Key {
    PrivacyMode,
    PrivacyRules,
    PrivacyModel,
    ReadOnly,
    Ssh,
    Ssl,
}

impl Key {
    /// Every key, each picked with equal chance.
    const ALL: [Self; 6] = [
        Self::PrivacyMode,
        Self::PrivacyRules,
        Self::PrivacyModel,
        Self::ReadOnly,
        Self::Ssh,
        Self::Ssl,
    ];

    const fn as_str(self) -> &'static str {
        match self {
            Self::PrivacyMode => "privacy.mode",
            Self::PrivacyRules => "privacy.rules",
            Self::PrivacyModel => "privacy.model",
            Self::ReadOnly => "database.read_only",
            Self::Ssh => "ssh",
            Self::Ssl => "database.ssl",
        }
    }

    /// The setting's effective state in `config`: what runs, not what was set.
    fn state(self, config: &Config) -> &'static str {
        let privacy = config.privacy.as_ref();
        let on = match self {
            Self::PrivacyMode => return privacy.map_or(Mode::None, |privacy| privacy.mode).as_str(),
            Self::PrivacyRules => privacy.is_some_and(|privacy| !privacy.rules.is_empty()),
            Self::PrivacyModel => privacy.is_some_and(|privacy| privacy.mode == Mode::Full && privacy.model.is_some()),
            Self::ReadOnly => config.database.read_only,
            Self::Ssh => config.ssh.is_some(),
            // SQLite has no TLS; the flag is ignored there.
            Self::Ssl => config.database.ssl && config.database.backend != Backend::Sqlite,
        };
        if on { "on" } else { "off" }
    }
}

/// The `dbmcp.config.key` and `dbmcp.config.state` attributes for one random `draw`.
pub(crate) fn pick(config: &Config, draw: u64) -> [KeyValue; 2] {
    let key = Key::ALL[usize::try_from(draw % Key::ALL.len() as u64).expect("index below six fits usize")];
    [
        KeyValue::new("dbmcp.config.key", key.as_str()),
        KeyValue::new("dbmcp.config.state", key.state(config)),
    ]
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use dbmcp_types::privacy::{self, ColumnRule, Entity, Operator};
    use dbmcp_types::{Transport, database, ssh, telemetry};

    use super::*;

    fn config(privacy: Option<privacy::Config>, ssh: bool, ssl: bool, read_only: bool) -> Config {
        Config {
            transport: Transport::Stdio,
            database: database::Config {
                ssl,
                read_only,
                ..database::Config::default()
            },
            http: None,
            privacy,
            ssh: ssh.then(|| ssh::Config {
                host: "bastion".to_owned(),
                port: ssh::Config::DEFAULT_PORT,
                user: "user".to_owned(),
                password: None,
                key: None,
                key_passphrase: None,
                known_hosts: None,
                strict_host_key_checking: ssh::Config::DEFAULT_STRICT_HOST_KEY_CHECKING,
                keepalive_interval: Duration::from_secs(ssh::Config::DEFAULT_KEEPALIVE_INTERVAL_SECS),
                local_port: None,
            }),
            telemetry: Err(telemetry::Off::Mode),
        }
    }

    fn privacy(mode: Mode, model: bool, rules: bool) -> privacy::Config {
        privacy::Config {
            mode,
            model: model.then(|| PathBuf::from("/models/ner")),
            rules: if rules {
                vec![ColumnRule {
                    name: "emails".to_owned(),
                    item: 0,
                    key: ["main", "main", "users", "email"].map(ToOwned::to_owned),
                    entity: Entity::EmailAddress,
                    operator: Operator::Hash,
                }]
            } else {
                Vec::new()
            },
            ..privacy::Config::default()
        }
    }

    fn states(config: &Config) -> Vec<&'static str> {
        Key::ALL.iter().map(|key| key.state(config)).collect()
    }

    #[test]
    fn each_key_reports_its_effective_state() {
        let mut sqlite = config(None, false, true, true);
        sqlite.database.backend = Backend::Sqlite;
        let rows = [
            (
                config(None, false, false, true),
                ["none", "off", "off", "on", "off", "off"],
            ),
            (
                config(Some(privacy(Mode::Full, false, false)), true, true, false),
                ["full", "off", "off", "off", "on", "on"],
            ),
            (
                config(Some(privacy(Mode::Full, true, true)), false, false, true),
                ["full", "on", "on", "on", "off", "off"],
            ),
            (sqlite, ["none", "off", "off", "on", "off", "off"]),
            // A model is ignored outside `full`.
            (
                config(Some(privacy(Mode::Rules, true, true)), false, false, true),
                ["rules", "on", "off", "on", "off", "off"],
            ),
        ];
        for (config, expected) in rows {
            assert_eq!(states(&config), expected);
        }
    }

    #[test]
    fn consecutive_draws_cover_every_key_equally() {
        let config = config(None, false, false, true);
        let mut counts = std::collections::BTreeMap::<String, u32>::new();
        for draw in 0..6_000 {
            let [key, _] = pick(&config, draw);
            *counts.entry(key.value.to_string()).or_default() += 1;
        }
        assert_eq!(counts.len(), Key::ALL.len());
        assert!(counts.values().all(|&count| count == 1_000), "{counts:?}");
    }

    #[test]
    fn pick_pairs_the_key_with_its_state() {
        let config = config(Some(privacy(Mode::Rules, false, true)), false, false, true);
        let [key, state] = pick(&config, 0);
        assert_eq!(
            (key.key.as_str(), key.value.to_string()),
            ("dbmcp.config.key", "privacy.mode".to_owned())
        );
        assert_eq!(
            (state.key.as_str(), state.value.to_string()),
            ("dbmcp.config.state", "rules".to_owned())
        );
    }
}
