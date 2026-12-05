//! One config setting per start, picked at random, as a closed key and state.
//!
//! Each start sends one [`Key`] and its effective state, never a value the
//! user typed; across many processes the shares estimate every setting's.
//! A start without a random number sends no sample rather than a biased one.

use dbmcp_types::Config;
use dbmcp_types::database::Backend;
use dbmcp_types::privacy::{Category, Mode, Operator};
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
    PrivacyOperator,
    PrivacyKeySource,
    PrivacyCategories,
    DatabaseName,
    HttpAuth,
}

impl Key {
    /// Every key, each picked with equal chance where it applies.
    const ALL: [Self; 11] = [
        Self::PrivacyMode,
        Self::PrivacyRules,
        Self::PrivacyModel,
        Self::ReadOnly,
        Self::Ssh,
        Self::Ssl,
        Self::PrivacyOperator,
        Self::PrivacyKeySource,
        Self::PrivacyCategories,
        Self::DatabaseName,
        Self::HttpAuth,
    ];

    const fn as_str(self) -> &'static str {
        match self {
            Self::PrivacyMode => "privacy.mode",
            Self::PrivacyRules => "privacy.rules",
            Self::PrivacyModel => "privacy.model",
            Self::ReadOnly => "database.read_only",
            Self::Ssh => "ssh",
            Self::Ssl => "database.ssl",
            Self::PrivacyOperator => "privacy.operator",
            Self::PrivacyKeySource => "privacy.key",
            Self::PrivacyCategories => "privacy.categories",
            Self::DatabaseName => "database.name",
            Self::HttpAuth => "http.auth",
        }
    }

    /// The setting's effective state in `config`: what runs, not what was set.
    fn state(self, config: &Config) -> &'static str {
        let privacy = config.privacy.as_ref();
        let on = |on: bool| if on { "on" } else { "off" };
        match self {
            Self::PrivacyMode => privacy.map_or(Mode::None, |privacy| privacy.mode).as_str(),
            Self::PrivacyRules => on(privacy.is_some_and(|privacy| !privacy.rules.is_empty())),
            Self::PrivacyModel => {
                on(privacy.is_some_and(|privacy| privacy.mode == Mode::Full && privacy.model.is_some()))
            }
            Self::ReadOnly => on(config.database.read_only),
            Self::Ssh => on(config.ssh.is_some()),
            // SQLite has no TLS; the flag is ignored there.
            Self::Ssl => on(config.database.ssl && config.database.backend != Backend::Sqlite),
            Self::PrivacyOperator => privacy.map_or("none", |privacy| privacy.operator.as_str()),
            Self::PrivacyKeySource => match privacy.filter(|privacy| privacy.operator == Operator::Hash) {
                None => "none",
                Some(privacy) if privacy.key.is_some() => "set",
                Some(_) => "random",
            },
            Self::PrivacyCategories => match privacy
                .filter(|privacy| privacy.mode == Mode::Full)
                .map(|privacy| &privacy.categories)
            {
                None => "none",
                Some(Some(set)) if !Category::ALL.iter().all(|category| set.contains(category)) => "subset",
                Some(_) => "all",
            },
            Self::DatabaseName => {
                if config.database.name.is_some() {
                    "pinned"
                } else {
                    "unpinned"
                }
            }
            Self::HttpAuth => match &config.http {
                Some(http) if http.auth_token.is_some() => "token",
                Some(http) if http.is_loopback() => "loopback",
                _ => "off",
            },
        }
    }
}

/// The `dbmcp.config.key` and `dbmcp.config.state` attributes for one random `draw`.
pub(crate) fn pick(config: &Config, draw: u64) -> [KeyValue; 2] {
    let keys: Vec<Key> = Key::ALL
        .into_iter()
        .filter(|key| *key != Key::HttpAuth || config.http.is_some())
        .collect();
    let key = keys[usize::try_from(draw % keys.len() as u64).expect("key index fits usize")];
    [
        KeyValue::new("dbmcp.config.key", key.as_str()),
        KeyValue::new("dbmcp.config.state", key.state(config)),
    ]
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use dbmcp_miniglob::Segment;
    use dbmcp_types::privacy::{self, ColumnRule, Entity};
    use dbmcp_types::{Transport, database, http, ssh, telemetry};
    use secrecy::SecretString;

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
                    key: ["main", "main", "users", "email"].map(Segment::exact),
                    entity: Entity::EmailAddress,
                    operator: Operator::Hash,
                }]
            } else {
                Vec::new()
            },
            ..privacy::Config::default()
        }
    }

    fn served(host: &str, token: bool) -> Config {
        Config {
            transport: Transport::Http,
            http: Some(http::Config {
                host: host.to_owned(),
                port: http::Config::DEFAULT_PORT,
                allowed_origins: http::Config::default_allowed_origins(),
                allowed_hosts: http::Config::default_allowed_hosts(),
                auth_token: token.then(|| SecretString::from("t".repeat(32))),
                allow_unauthenticated: !token,
            }),
            ..config(None, false, false, true)
        }
    }

    fn states(config: &Config) -> Vec<&'static str> {
        Key::ALL.iter().map(|key| key.state(config)).collect()
    }

    #[test]
    fn each_key_reports_its_effective_state() {
        let mut sqlite = config(None, false, true, true);
        sqlite.database.backend = Backend::Sqlite;
        sqlite.database.name = Some("/data/app.db".to_owned());
        let keyed = privacy::Config {
            key: Some(SecretString::from("k".repeat(32))),
            categories: Some(Category::ALL.to_vec()),
            ..privacy(Mode::Full, true, true)
        };
        let mut pinned = config(Some(keyed), false, false, true);
        pinned.database.name = Some("shop".to_owned());
        let masked = privacy::Config {
            operator: Operator::Mask,
            ..privacy(Mode::Rules, true, true)
        };
        let redacted = privacy::Config {
            operator: Operator::Redact,
            categories: Some(vec![Category::Contact]),
            ..privacy(Mode::Full, false, false)
        };
        let rows = [
            (
                config(None, false, false, true),
                [
                    "none", "off", "off", "on", "off", "off", "none", "none", "none", "unpinned", "off",
                ],
            ),
            (
                config(Some(privacy(Mode::Full, false, false)), true, true, false),
                [
                    "full", "off", "off", "off", "on", "on", "hash", "random", "all", "unpinned", "off",
                ],
            ),
            (
                pinned,
                [
                    "full", "on", "on", "on", "off", "off", "hash", "set", "all", "pinned", "off",
                ],
            ),
            (
                sqlite,
                [
                    "none", "off", "off", "on", "off", "off", "none", "none", "none", "pinned", "off",
                ],
            ),
            // A model and categories are ignored outside `full`.
            (
                config(Some(masked), false, false, true),
                [
                    "rules", "on", "off", "on", "off", "off", "mask", "none", "none", "unpinned", "off",
                ],
            ),
            (
                config(Some(redacted), false, false, true),
                [
                    "full", "off", "off", "on", "off", "off", "redact", "none", "subset", "unpinned", "off",
                ],
            ),
        ];
        for (config, expected) in rows {
            assert_eq!(states(&config), expected);
        }
    }

    #[test]
    fn http_auth_reports_how_requests_are_admitted() {
        for (host, token, auth) in [
            ("127.0.0.1", true, "token"),
            ("0.0.0.0", true, "token"),
            ("localhost", false, "loopback"),
            ("0.0.0.0", false, "off"),
        ] {
            assert_eq!(Key::HttpAuth.state(&served(host, token)), auth, "{host}");
        }
    }

    fn draw_counts(config: &Config, keys: usize) -> std::collections::BTreeMap<String, u32> {
        let mut counts = std::collections::BTreeMap::<String, u32>::new();
        for draw in 0..1_000 * keys as u64 {
            let [key, _] = pick(config, draw);
            *counts.entry(key.value.to_string()).or_default() += 1;
        }
        assert_eq!(counts.len(), keys, "{counts:?}");
        assert!(counts.values().all(|&count| count == 1_000), "{counts:?}");
        counts
    }

    #[test]
    fn consecutive_draws_cover_every_key_equally() {
        draw_counts(&served("127.0.0.1", true), Key::ALL.len());
    }

    #[test]
    fn stdio_draws_skip_http_auth() {
        let counts = draw_counts(&config(None, false, false, true), Key::ALL.len() - 1);
        assert!(!counts.contains_key("http.auth"), "{counts:?}");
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
