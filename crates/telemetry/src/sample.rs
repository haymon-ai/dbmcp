//! One config setting per start, picked at random, as a closed key and state.
//!
//! Each start sends one [`Key`] and its effective state, never a value the
//! user typed; across many processes the shares estimate every setting's.

use dbmcp_types::database::Backend;
use dbmcp_types::privacy::{Category, Mode, Operator};
use dbmcp_types::{Config, Source};
use opentelemetry::KeyValue;

use crate::instruments::db_system;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Key {
    PrivacyMode,
    PrivacyRules,
    PrivacyModel,
    Readonly,
    Ssh,
    Ssl,
    PrivacyOperator,
    PrivacyKeySource,
    PrivacyCategories,
    DatabaseName,
    HttpAuth,
}

impl Key {
    const ALL: [Self; 11] = [
        Self::PrivacyMode,
        Self::PrivacyRules,
        Self::PrivacyModel,
        Self::Readonly,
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
            Self::Readonly => "database.readonly",
            Self::Ssh => "ssh",
            Self::Ssl => "database.ssl",
            Self::PrivacyOperator => "privacy.operator",
            Self::PrivacyKeySource => "privacy.key",
            Self::PrivacyCategories => "privacy.categories",
            Self::DatabaseName => "database.name",
            Self::HttpAuth => "http.auth",
        }
    }

    /// The setting's effective state: what runs, not what was set.
    fn state(self, config: &Config, source: &Source) -> &'static str {
        let privacy = source.privacy.as_ref();
        let on = |on: bool| if on { "on" } else { "off" };
        match self {
            Self::PrivacyMode => privacy.map_or(Mode::None, |privacy| privacy.mode).as_str(),
            Self::PrivacyRules => on(privacy.is_some_and(|privacy| !privacy.rules.is_empty())),
            Self::PrivacyModel => {
                on(privacy.is_some_and(|privacy| privacy.mode == Mode::Full && privacy.model.is_some()))
            }
            Self::Readonly => on(source.database.readonly),
            Self::Ssh => on(source.ssh.is_some()),
            // SQLite has no TLS; the flag is ignored there.
            Self::Ssl => on(source.database.ssl && source.database.backend != Backend::Sqlite),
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
                if source.database.name.is_some() {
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

/// The sampled key, its state and its source's `db.system.name` for one random `draw`.
///
/// `draw % keys` picks the key, `draw / keys % sources` the source, so every
/// pair is equally likely. `None` without a source.
pub(crate) fn pick(config: &Config, sources: &[&Source], draw: u64) -> Option<[KeyValue; 3]> {
    let keys: Vec<Key> = Key::ALL
        .into_iter()
        .filter(|key| *key != Key::HttpAuth || config.http.is_some())
        .collect();
    let count = keys.len() as u64;
    let key = keys[usize::try_from(draw % count).expect("key index fits usize")];
    let place = (draw / count).checked_rem(sources.len() as u64)?;
    let source = sources[usize::try_from(place).expect("source index fits usize")];
    Some([
        KeyValue::new("dbmcp.config.key", key.as_str()),
        KeyValue::new("dbmcp.config.state", key.state(config, source)),
        db_system(source.database.backend),
    ])
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use dbmcp_miniglob::Segment;
    use dbmcp_types::privacy::{self, ColumnRule, Entity};
    use dbmcp_types::{SourceId, Transport, database, http, ssh, telemetry};
    use secrecy::SecretString;

    use super::*;

    fn config(privacy: Option<privacy::Config>, ssh: bool, ssl: bool, readonly: bool) -> Config {
        Config {
            transport: Transport::Stdio,
            sources: vec![Source {
                id: SourceId::default(),
                database: database::Config {
                    ssl,
                    readonly,
                    ..database::Config::default()
                },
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
            }],
            http: None,
            telemetry: Err(telemetry::Off::Mode),
            hotreload: false,
        }
    }

    fn privacy(mode: Mode, model: bool, rules: bool) -> privacy::Config {
        privacy::Config {
            mode,
            model: model.then(|| PathBuf::from("/models/ner")),
            rules: privacy::Rules::new(if rules {
                vec![ColumnRule {
                    name: "emails".to_owned(),
                    item: 0,
                    key: ["main", "main", "users", "email"].map(Segment::exact),
                    entity: Entity::EmailAddress,
                    operator: Operator::Hash,
                }]
            } else {
                Vec::new()
            }),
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
        Key::ALL
            .iter()
            .map(|key| key.state(config, &config.sources[0]))
            .collect()
    }

    #[test]
    fn each_key_reports_its_effective_state() {
        let mut sqlite = config(None, false, true, true);
        sqlite.sources[0].database.backend = Backend::Sqlite;
        sqlite.sources[0].database.name = Some("/data/app.db".to_owned());
        let keyed = privacy::Config {
            key: Some(SecretString::from("k".repeat(32))),
            categories: Some(Category::ALL.to_vec()),
            ..privacy(Mode::Full, true, true)
        };
        let mut pinned = config(Some(keyed), false, false, true);
        pinned.sources[0].database.name = Some("shop".to_owned());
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
            let config = served(host, token);
            assert_eq!(Key::HttpAuth.state(&config, &config.sources[0]), auth, "{host}");
        }
    }

    fn draw_counts(config: &Config, keys: usize) -> std::collections::BTreeMap<String, u32> {
        let mut counts = std::collections::BTreeMap::<String, u32>::new();
        for draw in 0..1_000 * keys as u64 {
            let [key, _, _] = picked(config, draw);
            *counts.entry(key).or_default() += 1;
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
        let [key, state, system] = pick(&config, &all(&config.sources), 0).expect("a source to sample");
        assert_eq!(
            (key.key.as_str(), key.value.to_string()),
            ("dbmcp.config.key", "privacy.mode".to_owned())
        );
        assert_eq!(
            (state.key.as_str(), state.value.to_string()),
            ("dbmcp.config.state", "rules".to_owned())
        );
        assert_eq!(
            (system.key.as_str(), system.value.to_string()),
            ("db.system.name", "mysql".to_owned())
        );
    }

    fn three_sources(mut config: Config) -> Config {
        let mut sqlite = config.sources[0].clone();
        sqlite.id = SourceId::parse("files").expect("valid id");
        sqlite.database.backend = Backend::Sqlite;
        sqlite.database.readonly = false;
        let mut postgres = config.sources[0].clone();
        postgres.id = SourceId::parse("warehouse").expect("valid id");
        postgres.database.backend = Backend::Postgres;
        postgres.ssh = self::config(None, true, false, true).sources[0].ssh.clone();
        config.sources.extend([sqlite, postgres]);
        config
    }

    fn all(sources: &[Source]) -> Vec<&Source> {
        sources.iter().collect()
    }

    fn picked(config: &Config, draw: u64) -> [String; 3] {
        pick(config, &all(&config.sources), draw)
            .expect("a source to sample")
            .map(|attribute| attribute.value.to_string())
    }

    #[test]
    fn one_draw_picks_the_key_then_the_source_for_that_key() {
        // Stdio: ten keys; `database.readonly` is key 3, `ssh` key 4.
        let config = three_sources(config(None, false, false, true));

        assert_eq!(picked(&config, 3), ["database.readonly", "on", "mysql"]);
        assert_eq!(picked(&config, 13), ["database.readonly", "off", "sqlite"]);
        assert_eq!(picked(&config, 24), ["ssh", "on", "postgresql"]);
        assert_eq!(picked(&config, 33), ["database.readonly", "on", "mysql"]);
    }

    #[test]
    fn consecutive_draws_cover_every_key_and_source_equally() {
        let config = three_sources(served("127.0.0.1", true));
        let mut counts = std::collections::BTreeMap::<(String, String), u32>::new();
        for draw in 0..100 * 3 * Key::ALL.len() as u64 {
            let [key, _, system] = picked(&config, draw);
            *counts.entry((key, system)).or_default() += 1;
        }

        assert_eq!(counts.len(), 3 * Key::ALL.len(), "{counts:?}");
        assert!(counts.values().all(|&count| count == 100), "{counts:?}");
    }

    #[test]
    fn the_sampled_source_is_one_of_those_given_not_one_of_the_config() {
        let config = config(None, false, false, true);
        let served = three_sources(config.clone()).sources;

        assert_eq!(
            pick(&config, &all(&served[1..]), 3).expect("a source to sample")[2]
                .value
                .to_string(),
            "sqlite"
        );
    }

    #[test]
    fn no_source_leaves_nothing_to_sample() {
        assert!(pick(&config(None, false, false, true), &[], 3).is_none());
    }

    #[test]
    fn http_auth_is_one_state_whichever_source_is_drawn() {
        let config = three_sources(served("0.0.0.0", true));
        let http_auth = Key::ALL.len() as u64 - 1;

        for source in 0..3 {
            let [key, state, _] = picked(&config, http_auth + source * Key::ALL.len() as u64);
            assert_eq!((key.as_str(), state.as_str()), ("http.auth", "token"));
        }
    }
}
