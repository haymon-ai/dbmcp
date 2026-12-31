//! Checks one `sources:` entry on its own, by the rules of a config file.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::path::{Path, PathBuf};

use dbmcp_env::{Lookup, substitute};
use dbmcp_types::Source;
use indexmap::IndexMap;
use secrecy::{ExposeSecret, SecretString};
use serde_json::Value;
use serde_saphyr::Location;

use crate::interpolate::interpolate;
use crate::loader::Resolver;
use crate::node::{Node, SpannedNode, leaf, unlocated};
use crate::options::LoadOptions;
use crate::registry::{self, PGHOSTADDR_VAR, PRIVACY_MODEL};
use crate::settings::{self, Settings};
use crate::validate;

const SECRETS: [&str; 4] = [
    registry::DB_PASSWORD.path,
    registry::PRIVACY_KEY.path,
    registry::SSH_PASSWORD.path,
    registry::SSH_KEY_PASSPHRASE.path,
];

/// Checks single `sources:` entries with the variables and model of one load.
///
/// `Debug` shows neither.
#[derive(Clone)]
pub struct Entries {
    /// What `${}` reads; never holds `DBMCP_*`.
    variables: HashMap<String, String>,
    /// `PGHOSTADDR` of the process env, never of an env file.
    pghostaddr: HashMap<String, String>,
    model: Option<registry::Value>,
    working_dir: PathBuf,
    home: Option<PathBuf>,
}

impl fmt::Debug for Entries {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Entries").finish_non_exhaustive()
    }
}

impl Entries {
    pub(crate) fn new(options: &LoadOptions, settings: &Settings, mut variables: HashMap<String, String>) -> Self {
        variables.retain(|name, _| !name.starts_with("DBMCP_"));
        let mut pghostaddr = options.environment.clone();
        pghostaddr.retain(|name, _| name.eq_ignore_ascii_case(PGHOSTADDR_VAR));
        Self {
            variables,
            pghostaddr,
            model: settings.get(PRIVACY_MODEL).cloned(),
            working_dir: options.working_dir.clone(),
            home: options.home.clone(),
        }
    }

    /// The `privacy.model` every checked source gets.
    #[must_use]
    pub fn model(&self) -> Option<&Path> {
        match &self.model {
            Some(registry::Value::Path(path)) => Some(path),
            _ => None,
        }
    }

    /// Checks `entry` as the config file entry `id`; returns its source and warnings.
    ///
    /// It inherits only `privacy.model`; relative paths resolve against
    /// [`LoadOptions::working_dir`]. `secrets`, by setting path, replace the
    /// entry's values and are not interpolated. An `ssh.local_port` shared
    /// with another source is not noticed.
    ///
    /// `${}` reads any variable of the load except `DBMCP_*`, such as a cloud
    /// key, and the source sends it to the host the entry names: accept
    /// entries only from those who may edit the stored config.
    ///
    /// # Errors
    ///
    /// Returns one value-free `setting: reason` line per problem. Unlike in a
    /// file, a secret that is one reference to an unset variable is a problem.
    pub fn check(
        &self,
        id: &str,
        entry: &Value,
        secrets: &BTreeMap<String, SecretString>,
    ) -> Result<(Source, Vec<String>), String> {
        let unknown: Vec<String> = secrets
            .keys()
            .filter(|path| !SECRETS.contains(&path.as_str()))
            .map(|path| {
                let expected = SECRETS.join(", ");
                format!("{path}: not a secret of a source; expected one of {expected}")
            })
            .collect();
        if !unknown.is_empty() {
            return Err(unknown.join("\n"));
        }

        let mut entry = tree(entry);
        // A value a secret replaces is never read.
        for path in secrets.keys() {
            set(&mut entry, path, Node::Null);
        }
        let lookup = |name: &str| self.variables.get(name).cloned();
        let mut errors = unset_secrets(&entry, &lookup);
        let outcome = interpolate(&mut entry, &lookup);
        errors.extend(outcome.messages());
        if !errors.is_empty() {
            return Err(errors.join("\n"));
        }
        for (path, secret) in secrets {
            set(&mut entry, path, Node::Str(secret.expose_secret().to_owned()));
        }

        let home = self.home.as_deref();
        let (id, settings) = settings::entry(id, entry, &self.working_dir, home, self.model.clone())
            .map_err(|reasons| reasons.join("\n"))?;
        let resolver = Resolver {
            settings: &settings,
            home,
            environment: &self.pghostaddr,
        };
        let mut diagnostics = Vec::new();
        let source = resolver.serve(&id, &mut diagnostics);
        let mut problems = validate::source(&source);
        problems.extend(diagnostics);
        if problems.is_empty() {
            return Ok((source, outcome.warnings));
        }
        let problems: Vec<String> = problems.iter().map(|problem| problem.error.to_string()).collect();
        Err(problems.join("\n"))
    }
}

/// Names each secret that is one reference to an unset variable.
fn unset_secrets(entry: &SpannedNode, lookup: Lookup<'_>) -> Vec<String> {
    SECRETS
        .iter()
        .filter_map(|path| {
            let Node::Str(text) = &leaf(entry, path)?.value else {
                return None;
            };
            let mut unset = Vec::new();
            // The interpolation reports a malformed reference.
            substitute(text, lookup, &mut unset).ok()?;
            let [name] = unset.as_slice() else {
                return None;
            };
            (*text == format!("${name}") || *text == format!("${{{name}}}"))
                .then(|| format!("{path}: the \"{name}\" variable is not set"))
        })
        .collect()
}

fn tree(value: &Value) -> SpannedNode {
    unlocated(match value {
        Value::Null => Node::Null,
        Value::Bool(value) => Node::Bool(*value),
        Value::Number(number) => match (number.as_i64(), number.as_u64()) {
            (Some(value), _) => Node::Int(value),
            (None, Some(value)) => Node::UInt(value),
            (None, None) => Node::Float(number.as_f64().unwrap_or(f64::INFINITY)),
        },
        Value::String(text) => Node::Str(text.clone()),
        Value::Array(items) => Node::Seq(items.iter().map(tree).collect()),
        Value::Object(fields) => Node::Map(
            fields
                .iter()
                .map(|(key, value)| (key.clone(), (Location::UNKNOWN, tree(value))))
                .collect(),
        ),
    })
}

/// Creates unset sections; one that is no mapping stays, for the schema to report.
fn set(node: &mut SpannedNode, path: &str, value: Node) {
    if node.value == Node::Null {
        node.value = Node::Map(IndexMap::new());
    }
    let Node::Map(fields) = &mut node.value else {
        return;
    };
    let (key, rest) = path
        .split_once('.')
        .map_or((path, None), |(key, rest)| (key, Some(rest)));
    let (_, child) = fields
        .entry(key.to_owned())
        .or_insert_with(|| (Location::UNKNOWN, unlocated(Node::Null)));
    match rest {
        Some(rest) => set(child, rest, value),
        None => child.value = value,
    }
}

#[cfg(test)]
mod tests {
    use dbmcp_testing::PRIVACY_KEY;
    use serde_json::json;

    use super::*;
    use crate::error::{LoadError, LoadErrorKind};
    use crate::loader::Loaded;
    use crate::loader::tests::Fixture;

    impl Fixture {
        #[track_caller]
        fn entries(&self) -> Entries {
            self.ok().entries
        }

        #[track_caller]
        fn check(&self, entry: &Value) -> Result<(Source, Vec<String>), String> {
            self.check_with(entry, &[])
        }

        #[track_caller]
        fn check_with(&self, entry: &Value, secrets: &[(&str, &str)]) -> Result<(Source, Vec<String>), String> {
            let secrets = secrets
                .iter()
                .map(|(path, secret)| ((*path).to_owned(), SecretString::from(*secret)))
                .collect();
            self.entries().check("sales", entry, &secrets)
        }

        /// JSON is YAML.
        fn file(self, id: &str, entry: &Value) -> Result<Loaded, LoadError> {
            self.config("dbmcp.yaml", &json!({ "sources": { id: entry } }).to_string())
                .load()
        }
    }

    /// A file's problems without file, line, entry prefix, hint and origin.
    fn problems(error: &LoadError, id: &str) -> String {
        let bare = |text: &str| {
            let text = text.strip_prefix(&format!("sources.{id}")).expect("names the entry");
            text.trim_start_matches(['.', ':', ' ']).to_owned()
        };
        let lines: Vec<String> = match &error.kind {
            LoadErrorKind::Settings(errors) => errors
                .iter()
                .map(|error| bare(&format!("{}: {}", error.path, error.reason)))
                .collect(),
            LoadErrorKind::Interpolate { errors, .. } => errors
                .iter()
                .map(|error| bare(&error[error.find("sources.").expect("names the entry")..]))
                .collect(),
            LoadErrorKind::Invalid(errors) => errors.iter().map(|error| error.error.to_string()).collect(),
            other => panic!("unexpected failure: {other}"),
        };
        lines.join("\n")
    }

    /// `Debug` hides the secrets, so they are added.
    fn facts(source: &Source) -> String {
        let secrets = [
            source.database.password.as_ref(),
            source.privacy.as_ref().and_then(|privacy| privacy.key.as_ref()),
            source.ssh.as_ref().and_then(|ssh| ssh.password.as_ref()),
            source.ssh.as_ref().and_then(|ssh| ssh.key_passphrase.as_ref()),
        ]
        .map(|secret| secret.map(ExposeSecret::expose_secret));
        format!("{source:#?} {secrets:?}")
    }

    #[track_caller]
    fn same(id: &str, entry: &Value, expected: Result<&[&str], &str>) {
        let fixture = Fixture::new()
            .env("SALES_HOST", "db.internal")
            .env("SALES_PASSWORD", "s3cret")
            .env("BLANK", "");
        fixture.write("home/id", "");
        let checked = fixture.entries().check(id, entry, &BTreeMap::new());
        match (fixture.file(id, entry), checked) {
            (Ok(loaded), Ok((source, warnings))) => {
                assert_eq!(
                    expected,
                    Ok(warnings.iter().map(String::as_str).collect::<Vec<_>>().as_slice())
                );
                let from_file: Vec<&str> = loaded
                    .warnings
                    .iter()
                    .map(|warning| {
                        warning
                            .split_once(&format!("sources.{id}."))
                            .expect("names the entry")
                            .1
                    })
                    .collect();
                assert_eq!(from_file, warnings, "{entry}");
                let [served] = loaded.config.sources.as_slice() else {
                    panic!("one source");
                };
                assert_eq!(facts(served), facts(&source), "{entry}");
            }
            (Err(error), Err(message)) => {
                assert_eq!(expected, Err(message.as_str()), "{entry}");
                assert_eq!(problems(&error, id), message, "{entry}");
            }
            (file, checked) => panic!("{entry}: the file gave {file:?}, the check {checked:?}"),
        }
    }

    #[test]
    fn a_valid_entry_gives_the_source_a_file_gives() {
        for entry in [
            json!(null),
            json!({}),
            json!({"database": null}),
            json!({"database": {"backend": "mysql", "host": "db", "port": 3307, "user": "app", "password": "pw"}}),
            json!({"database": {"backend": "mariadb", "ssl": "true", "port": "3307", "page_size": 5}}),
            json!({"database": {"backend": "postgres", "name": "shop", "readonly": false, "query_timeout": 9}}),
            json!({"database": {"backend": "sqlite", "name": ":memory:"}}),
            json!({"database": {"backend": "sqlite", "name": "/data/shop.db"}}),
            json!({"database": {"host": "${SALES_HOST}", "password": "${SALES_PASSWORD}"}}),
            json!({"database": {"user": "${NOPE:-app}", "password": "${NOPE:-}"}}),
            json!({"database": {"password": "${BLANK}"}}),
            json!({"database": {"password": "a$$b"}}),
            json!({"database": {"password": ""}}),
            json!({"database": {"max_response_chars": u64::from(u32::MAX)}}),
            json!({"ssh": {"host": "bastion", "user": "ops", "password": "pw", "local_port": 4000}}),
            json!({"database": {"backend": "sqlite", "name": "shop.db"}}),
            json!({"ssh": {"host": "bastion", "user": "ops", "key": "~/id", "key_passphrase": "pw"}}),
            json!({"privacy": {"mode": "none"}}),
            json!({"privacy": {"key": PRIVACY_KEY, "categories": ["contact", "financial"]}}),
            json!({
                "database": {"backend": "postgres", "name": "shop"},
                "privacy": {"mode": "rules", "operator": "mask", "rules": {
                    "phones": {"columns": ["users.phone"], "entity": "PHONE_NUMBER"},
                    "emails": {"columns": ["users.{email,mail}"], "entity": "EMAIL_ADDRESS", "operator": "hash"},
                }},
            }),
        ] {
            same("sales", &entry, Ok(&[]));
        }
        for id in ["a", "0", "sales-2", "default"] {
            same(id, &json!({}), Ok(&[]));
        }
    }

    #[test]
    fn an_unset_variable_outside_a_secret_warns() {
        same(
            "sales",
            &json!({"database": {"user": "${NOPE}", "password": "x${GONE}"}}),
            Ok(&[
                "database.user: the \"NOPE\" variable is not set; defaulting to a blank string",
                "database.password: the \"GONE\" variable is not set; defaulting to a blank string",
            ]),
        );
    }

    #[test]
    fn a_malformed_entry_gives_the_problems_a_file_gives() {
        for (entry, expected) in [
            (json!([]), "expected mapping, found sequence"),
            (json!("s3cret"), "expected mapping, found string"),
            (json!({"database": 5}), "database: expected mapping, found integer"),
            (
                json!({"telemetry": {"mode": "otlp"}}),
                "telemetry: unknown field; expected one of database, privacy, ssh",
            ),
            (
                json!({"ssh": {"pasword": "s3cret"}}),
                "ssh.pasword: unknown field; expected one of host, port, user, password, key, key_passphrase, \
                 known_hosts, strict_host_key_checking, keepalive_interval, local_port",
            ),
            (
                json!({"privacy": {"model": "models/ner"}}),
                "privacy.model: allowed at the root only",
            ),
            (
                json!({"database": {"port": 70000}}),
                "database.port: must be at most 65535",
            ),
            (json!({"database": {"port": -1}}), "database.port: must be at least 0"),
            (
                json!({"database": {"port": 1.5}}),
                "database.port: expected non-negative integer, found float",
            ),
            (
                json!({"database": {"port": u64::MAX}}),
                "database.port: must be at most 65535",
            ),
            (
                json!({"database": {"port": "${SALES_PASSWORD}"}}),
                "database.port: expected non-negative integer, found string",
            ),
            (
                json!({"database": {"password": 12345}}),
                "database.password: expected string, found integer",
            ),
            (
                json!({"database": {"backend": "s3cret"}}),
                "database.backend: expected one of mysql, mariadb, postgres, sqlite",
            ),
        ] {
            same("sales", &entry, Err(expected));
        }
    }

    #[test]
    fn an_invalid_entry_gives_the_problems_a_file_gives() {
        let bad_id = "source id must be 1 to 32 characters of a-z, 0-9 and -, starting and ending with a letter or \
                      digit";
        for (id, entry, expected) in [
            (
                "sales",
                json!({"database": {"password": "s3cret${"}, "ssh": {"host": "${NOPE:?name a bastion}"}}),
                "database.password: invalid interpolation format; escape a literal $ as $$\n\
                 ssh.host: required variable NOPE is missing a value: name a bastion",
            ),
            (
                "sales",
                json!({"database": {"backend": "sqlite"}}),
                "database.name (file path) is required for sqlite",
            ),
            (
                "sales",
                json!({"ssh": {"user": "ops"}}),
                "ssh.host is required when other ssh settings are set",
            ),
            (
                "sales",
                json!({"privacy": {"key": "s3cret"}}),
                "privacy.key must be at least 32 bytes",
            ),
            (
                "sales",
                json!({"privacy": {"categories": []}}),
                "privacy.categories must not be empty when set",
            ),
            (
                "sales",
                json!({"privacy": {"rules": {"emails": {"columns": ["users.email"]}}}}),
                "privacy.rules: emails: entity: required",
            ),
            (
                "sales",
                json!({"database": {"backend": "postgres"}, "privacy": {"rules": {
                    "emails": {"columns": ["users.email"], "entity": "EMAIL_ADDRESS"},
                }}}),
                "privacy.rules: emails: columns: item 0: a key without its database requires database.name on postgres",
            ),
            ("Sales", json!({}), bad_id),
            ("a_b", json!({}), bad_id),
            ("-a", json!({}), bad_id),
            ("a.b", json!({}), bad_id),
            ("", json!({}), bad_id),
            (
                "Sales",
                json!({"database": {"prot": 5432}}),
                "source id must be 1 to 32 characters of a-z, 0-9 and -, starting and ending with a letter or digit\n\
                 database.prot: unknown field; expected one of backend, host, port, user, password, name, charset, \
                 ssl, ssl_ca, ssl_cert, ssl_key, ssl_verify_cert, ssl_verify_identity, readonly, max_pool_size, \
                 connection_timeout, query_timeout, max_query_timeout, page_size, max_cell_chars, max_response_chars",
            ),
        ] {
            same(id, &entry, Err(expected));
        }
    }

    fn with_secret(value: &str) -> [(&'static str, Value); 4] {
        [
            ("database.password", json!({"database": {"password": value}})),
            ("privacy.key", json!({"privacy": {"key": value}})),
            (
                "ssh.password",
                json!({"ssh": {"host": "bastion", "user": "ops", "password": value}}),
            ),
            (
                "ssh.key_passphrase",
                json!({"ssh": {"host": "bastion", "user": "ops", "password": "pw", "key": "~/id", "key_passphrase": value}}),
            ),
        ]
    }

    #[test]
    fn a_secret_that_is_one_unset_variable_is_refused() {
        for reference in ["${NOPE}", "$NOPE"] {
            for (path, entry) in with_secret(reference) {
                assert_eq!(
                    Fixture::new().check(&entry).expect_err("refused"),
                    format!("{path}: the \"NOPE\" variable is not set")
                );
            }
        }
        let loaded = Fixture::new()
            .file("sales", &json!({"database": {"password": "${NOPE}"}}))
            .expect("a file leaves it blank");
        assert_eq!(loaded.warnings.len(), 1, "{:?}", loaded.warnings);
    }

    #[test]
    fn process_settings_are_not_read_or_inherited() {
        let fixture = Fixture::new()
            .env("DBMCP_DB_HOST", "root.internal")
            .env("DBMCP_DB_PASSWORD", "s3cret")
            .env("DBMCP_PRIVACY_MODE", "none")
            .env_file(".env", "DBMCP_DB_USER=root-user\n")
            .config(
                "dbmcp.yaml",
                "database:\n  name: root\nssh:\n  host: bastion\n  user: ops\n  password: pw\n",
            );
        let (source, _) = fixture.check(&json!({})).expect("valid");
        let (plain, _) = Fixture::new().check(&json!({})).expect("valid");
        assert_eq!(facts(&source), facts(&plain));

        for (path, entry) in with_secret("${DBMCP_DB_PASSWORD}") {
            assert_eq!(
                fixture.check(&entry).expect_err("refused"),
                format!("{path}: the \"DBMCP_DB_PASSWORD\" variable is not set")
            );
        }
        let (source, warnings) = fixture
            .check(&json!({"database": {"host": "${DBMCP_DB_HOST}", "user": "${DBMCP_DB_USER}"}}))
            .expect("valid");
        assert_eq!((source.database.host.as_str(), source.database.user.as_str()), ("", ""));
        assert_eq!(warnings.len(), 2, "{warnings:?}");
    }

    #[test]
    fn variables_come_from_the_process_env_then_the_last_env_file() {
        let fixture = Fixture::new()
            .env("SALES_HOST", "process")
            .env_file("a.env", "SALES_HOST=a\nSALES_USER=a\n")
            .env_file("b.env", "SALES_USER=b\n");
        let (source, _) = fixture
            .check(&json!({"database": {"host": "${SALES_HOST}", "user": "${SALES_USER}"}}))
            .expect("valid");
        assert_eq!(
            (source.database.host.as_str(), source.database.user.as_str()),
            ("process", "b")
        );
    }

    #[test]
    fn pghostaddr_counts_from_the_process_env_only() {
        let entry = json!({"database": {"backend": "postgres", "host": "db.internal"}});
        assert_eq!(
            Fixture::new()
                .env("PGHOSTADDR", "10.0.0.9")
                .check(&entry)
                .expect_err("refused"),
            "database.host: PGHOSTADDR in the environment would override this host name; unset it or use an IP address"
        );
        Fixture::new()
            .env_file(".env", "PGHOSTADDR=10.0.0.9\n")
            .check(&entry)
            .expect("the driver never sees an env file");
    }

    #[test]
    fn secrets_arrive_unchanged() {
        let secret = "${NOPE} $$ \"quoted\" 'single' # \\n\nsecond: line";
        for (path, entry) in with_secret("${REPLACED:?never read}") {
            let fixture = Fixture::new();
            fixture.write("home/id", "");
            let (source, warnings) = fixture.check_with(&entry, &[(path, secret)]).expect("valid");
            assert!(facts(&source).contains(&format!("Some({secret:?})")), "{path}");
            assert!(warnings.is_empty(), "{warnings:?}");
        }
    }

    #[test]
    fn a_secret_creates_its_section() {
        for entry in [json!(null), json!({}), json!({"database": null})] {
            let (source, _) = Fixture::new()
                .check_with(&entry, &[("database.password", "s3cret")])
                .expect("valid");
            assert!(facts(&source).contains("s3cret"), "{entry}");
        }
    }

    #[test]
    fn a_secret_does_not_hide_a_malformed_section() {
        for (entry, expected) in [
            (json!([]), "expected mapping, found sequence"),
            (json!({"database": "x"}), "database: expected mapping, found string"),
        ] {
            let error = Fixture::new()
                .check_with(&entry, &[("database.password", "s3cret")])
                .expect_err("malformed");
            assert_eq!(error, expected);
        }
    }

    #[test]
    fn a_secret_is_checked_like_any_value() {
        let error = Fixture::new()
            .check_with(&json!({}), &[("privacy.key", "s3cret")])
            .expect_err("short key");
        assert_eq!(error, "privacy.key must be at least 32 bytes");
    }

    #[test]
    fn only_secret_settings_are_accepted_as_secrets() {
        for path in ["database.host", "password", "http.auth_token", ""] {
            let error = Fixture::new()
                .check_with(&json!({}), &[(path, "s3cret")])
                .expect_err("no secret setting");
            assert_eq!(
                error,
                format!(
                    "{path}: not a secret of a source; expected one of database.password, privacy.key, ssh.password, \
                     ssh.key_passphrase"
                )
            );
        }
    }

    #[test]
    fn paths_resolve_against_the_working_dir_and_home() {
        let fixture = Fixture::new();
        fixture.write("home/id", "");
        let entry = json!({
            "database": {"backend": "sqlite", "name": "data/shop.db"},
        });
        let (source, _) = fixture.check(&entry).expect("valid");
        assert_eq!(
            source.database.name,
            Some(fixture.dir.path().join("data/shop.db").display().to_string())
        );
        let entry = json!({"ssh": {"host": "b", "user": "ops", "key": "~/id", "known_hosts": "hosts"}});
        let ssh = fixture.check(&entry).expect("valid").0.ssh.expect("ssh");
        assert_eq!(ssh.key, Some(fixture.dir.path().join("home").join("id")));
        assert_eq!(ssh.known_hosts, Some(fixture.dir.path().join("hosts")));
    }

    #[test]
    fn a_path_from_a_variable_stays_out_of_every_reason() {
        let fixture = Fixture::new().env("HIDDEN", "s3cret-dir");
        let path = "${HIDDEN}/gone";
        let ssh = |key: &str, value: &str| {
            let mut ssh = json!({"host": "bastion", "user": "ops", "password": "pw"});
            ssh[key] = value.into();
            json!({ "ssh": ssh })
        };
        for (setting, entry) in [
            ("database.ssl_ca", json!({"database": {"ssl": true, "ssl_ca": path}})),
            (
                "database.ssl_cert",
                json!({"database": {"ssl": true, "ssl_cert": path}}),
            ),
            ("database.ssl_key", json!({"database": {"ssl": true, "ssl_key": path}})),
            ("ssh.key", ssh("key", path)),
        ] {
            assert_eq!(
                fixture.check(&entry).expect_err("missing file"),
                format!("{setting}: file not found"),
            );
        }
        for entry in [
            json!({"database": {"backend": "sqlite", "name": path}}),
            ssh("known_hosts", path),
        ] {
            if let Err(reasons) = fixture.check(&entry) {
                assert!(!reasons.contains("s3cret"), "{reasons}");
            }
        }
    }

    #[test]
    fn a_number_or_length_from_a_variable_stays_out_of_every_reason() {
        let fixture = Fixture::new().env("NUMBER", "4711").env("SHORT", "s3cret");
        for (entry, expected) in [
            (
                json!({"database": {"query_timeout": 9999, "max_query_timeout": "${NUMBER}"}}),
                "database.max_query_timeout must not be below database.query_timeout",
            ),
            (
                json!({"database": {"query_timeout": "${NUMBER}", "max_query_timeout": 1}}),
                "database.max_query_timeout must not be below database.query_timeout",
            ),
            (
                json!({"privacy": {"key": "${SHORT}"}}),
                "privacy.key must be at least 32 bytes",
            ),
        ] {
            assert_eq!(fixture.check(&entry).expect_err("refused"), expected, "{entry}");
        }
    }

    #[test]
    fn an_entry_takes_the_loaded_model() {
        let fixture = Fixture::new().config("dbmcp.yaml", "privacy:\n  mode: none\n  model: models/ner\n");
        let (source, _) = fixture.check(&json!({})).expect("valid");
        assert_eq!(
            source.privacy.expect("privacy is on").model,
            Some(fixture.dir.path().join("models/ner"))
        );
    }

    #[test]
    fn debug_shows_no_variable() {
        let entries = Fixture::new().env("SALES_PASSWORD", "s3cret").entries();
        assert_eq!(format!("{entries:?}"), "Entries { .. }");
    }
}
