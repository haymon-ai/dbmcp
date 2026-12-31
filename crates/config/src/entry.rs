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

use crate::error::{ConfigError, Diagnostic};
use crate::interpolate::{interpolate, reserved};
use crate::loader::Resolver;
use crate::node::{Node, SpannedNode, leaf, unlocated};
use crate::options::LoadOptions;
use crate::problem::{Problem, ProblemKind};
use crate::registry::{self, PGHOSTADDR_VAR, PRIVACY_MODEL, Setting};
use crate::rules;
use crate::settings::{self, Settings};
use crate::validate;

/// Checks single `sources:` entries with the variables and model of one load.
///
/// `Debug` shows neither.
#[derive(Clone, PartialEq, Eq)]
pub struct Entries {
    /// What `${}` reads; never holds `DBMCP_*`.
    variables: HashMap<String, String>,
    /// `PGHOSTADDR` of the process env, never of an env file.
    pghostaddr: HashMap<String, String>,
    model: Option<registry::Value>,
    stored_dir: PathBuf,
    home: Option<PathBuf>,
}

impl fmt::Debug for Entries {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Entries").finish_non_exhaustive()
    }
}

impl Entries {
    /// Paths of the secrets a source can set, as [`check`](Self::check) takes them.
    pub const SECRETS: [&str; 4] = [
        registry::DB_PASSWORD.path,
        registry::PRIVACY_KEY.path,
        registry::SSH_PASSWORD.path,
        registry::SSH_KEY_PASSPHRASE.path,
    ];

    pub(crate) fn new(options: &LoadOptions, settings: &Settings, mut variables: HashMap<String, String>) -> Self {
        variables.retain(|name, _| !reserved(name));
        let mut pghostaddr = options.environment.clone();
        pghostaddr.retain(|name, _| name.eq_ignore_ascii_case(PGHOSTADDR_VAR));
        Self {
            variables,
            pghostaddr,
            model: settings.get(PRIVACY_MODEL).cloned(),
            stored_dir: options.stored_base().to_path_buf(),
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
    /// [`LoadOptions::stored_dir`]. `secrets`, by setting path, replace the
    /// entry's values and are not interpolated. An `ssh.local_port` shared
    /// with another source is not noticed.
    ///
    /// `${}` reads any variable of the load except `DBMCP_*`, such as a cloud
    /// key, and the source sends it to the host the entry names: accept
    /// entries only from those who may edit the stored config.
    ///
    /// # Errors
    ///
    /// Returns each problem; its path is the one inside the entry. Unlike in a
    /// file, a secret that is one reference to an unset variable is a problem.
    pub fn check(
        &self,
        id: &str,
        entry: &Value,
        secrets: &BTreeMap<String, SecretString>,
    ) -> Result<(Source, Vec<Problem>), Vec<Problem>> {
        let mut entry = without(entry, secrets)?;
        let lookup = |name: &str| self.variables.get(name).cloned();
        let mut errors = unset_secrets(&entry, &lookup);
        let outcome = interpolate(&mut entry, None, Some(&lookup));
        errors.extend(outcome.errors);
        if !errors.is_empty() {
            return Err(errors);
        }
        insert(&mut entry, secrets);

        let home = self.home.as_deref();
        let (id, settings) = settings::entry(id, entry, &self.stored_dir, home, self.model.clone())?;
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
        Err(problems.iter().map(|problem| problem.error.problem()).collect())
    }

    /// Checks `entry` as [`check`](Self::check) does, but for any machine.
    ///
    /// It reads no environment variable, file, home directory or `PGHOSTADDR`,
    /// so what passes can still fail [`check`](Self::check) where it is served.
    /// A value that reads a `${}` variable is unknown: only what no value could
    /// make valid is a problem. `DBMCP_*` variables are unset in both.
    ///
    /// # Errors
    ///
    /// Returns each problem that every machine finds; its path is the one inside the entry.
    pub fn check_portable(
        id: &str,
        entry: &Value,
        secrets: &BTreeMap<String, SecretString>,
    ) -> Result<(), Vec<Problem>> {
        let mut entry = without(entry, secrets)?;
        let mut errors = unset_secrets(&entry, &|name| (!reserved(name)).then(String::new));
        errors.extend(interpolate(&mut entry, None, None).errors);
        if !errors.is_empty() {
            return Err(errors);
        }
        insert(&mut entry, secrets);

        // The serving machine has a home, so `ssh.known_hosts` has a default there.
        let home = Some(Path::new("~"));
        let (id, settings) = settings::entry(id, entry, Path::new(""), home, None)?;
        let resolver = Resolver {
            settings: &settings,
            home,
            environment: &HashMap::new(),
        };
        let mut diagnostics = Vec::new();
        let source = resolver.serve(&id, &mut diagnostics);
        let mut problems = validate::rules(&source);
        problems.extend(validate::unnamed(&source));
        problems.extend(diagnostics);
        problems.retain(|problem| !undecided(problem, &resolver));
        if problems.is_empty() {
            return Ok(());
        }
        Err(problems.iter().map(|problem| problem.error.problem()).collect())
    }
}

/// The tree of `entry` without the values that `secrets` replace, which are never read.
fn without(entry: &Value, secrets: &BTreeMap<String, SecretString>) -> Result<SpannedNode, Vec<Problem>> {
    let unknown: Vec<Problem> = secrets
        .keys()
        .filter(|path| !Entries::SECRETS.contains(&path.as_str()))
        .map(|path| {
            let expected = Entries::SECRETS.join(", ");
            let text = format!("not a secret of a source; expected one of {expected}");
            Problem::setting(ProblemKind::Invalid, path, text)
        })
        .collect();
    if !unknown.is_empty() {
        return Err(unknown);
    }
    let mut entry = tree(entry);
    for path in secrets.keys() {
        set(&mut entry, path, Node::Null);
    }
    Ok(entry)
}

fn insert(entry: &mut SpannedNode, secrets: &BTreeMap<String, SecretString>) {
    for (path, secret) in secrets {
        set(entry, path, Node::Str(secret.expose_secret().to_owned()));
    }
}

/// Whether another value of an unknown setting could fix the problem.
fn undecided(problem: &Diagnostic, resolver: &Resolver<'_>) -> bool {
    let unknown = |setting: &Setting| resolver.settings.is_unknown(*setting);
    if matches!(problem.error, ConfigError::PrivacyRuleCatalog { .. }) && rules::catalogs_clash(resolver.rules()) {
        return false;
    }
    // Whether a setting is missing does not depend on the values of the involved ones.
    if !problem.missing.is_empty() {
        return problem.missing.iter().any(unknown);
    }
    // An unknown `ssh.host` is still set, and an unknown backend is never taken for sqlite.
    !matches!(problem.error, ConfigError::SshSqliteUnsupported)
        && problem.involved.iter().any(|(setting, _)| unknown(setting))
}

/// Names each secret that is one reference to an unset variable.
fn unset_secrets(entry: &SpannedNode, lookup: Lookup<'_>) -> Vec<Problem> {
    Entries::SECRETS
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
            (*text == format!("${name}") || *text == format!("${{{name}}}")).then(|| {
                let text = format!("the \"{name}\" variable is not set");
                Problem::setting(ProblemKind::UnsetVariable, path, text)
            })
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
    use crate::known::{KnownSetting, known_settings};
    use crate::loader::Loaded;
    use crate::loader::tests::{Fixture, kinds, texts};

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
            let checked = self.entries().check("sales", entry, &secrets);
            checked
                .map(|(source, warnings)| (source, texts(&warnings)))
                .map_err(|problems| texts(&problems).join("\n"))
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
                .map(|error| bare(&error.clone().located(None).to_string()))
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
        if let Err(portable) = Entries::check_portable(id, entry, &BTreeMap::new()) {
            let found = checked
                .as_ref()
                .expect_err("a portable problem is one on every machine");
            assert!(portable.iter().all(|problem| found.contains(problem)), "{portable:?}");
        }
        match (fixture.file(id, entry), checked) {
            (Ok(loaded), Ok((source, warnings))) => {
                assert_eq!(kinds(&loaded.warnings), kinds(&warnings), "{entry}");
                let warnings = texts(&warnings);
                assert_eq!(
                    expected,
                    Ok(warnings.iter().map(String::as_str).collect::<Vec<_>>().as_slice())
                );
                let prefix = format!("sources.{id}.");
                let from_file: Vec<&str> = (loaded.warnings.iter())
                    .map(|warning| warning.reason.strip_prefix(&prefix).expect("names the entry"))
                    .collect();
                assert_eq!(from_file, warnings, "{entry}");
                let [served] = loaded.config.sources.as_slice() else {
                    panic!("one source");
                };
                assert_eq!(facts(served), facts(&source), "{entry}");
            }
            (Err(error), Err(found)) => {
                assert_eq!(kinds(&error.problems()), kinds(&found), "{entry}");
                let message = texts(&found).join("\n");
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
                json!({"database": {"query_timeout": 30, "max_query_timeout": 10}}),
                "database.max_query_timeout must not be below database.query_timeout",
            ),
            (
                "sales",
                json!({"database": {"ssl": true, "ssl_ca": "${SALES_PASSWORD}/gone"}}),
                "database.ssl_ca: file not found",
            ),
            (
                "sales",
                json!({"ssh": {"host": "bastion", "user": "ops", "key": "${SALES_PASSWORD}/gone"}}),
                "ssh.key: file not found",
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
    fn each_problem_names_its_kind_and_the_setting_inside_the_entry() {
        let fixture = Fixture::new();
        let entries = fixture.entries();
        let facts = |entry: Value| -> Vec<(ProblemKind, Option<String>, String)> {
            let problems = entries.check("sales", &entry, &BTreeMap::new()).expect_err("invalid");
            let facts = problems.iter().map(|problem| {
                assert_eq!((problem.location.as_ref(), problem.value.as_ref()), (None, None));
                (problem.kind, problem.path.clone(), problem.to_string())
            });
            facts.collect()
        };
        let path = |path: &str| Some(path.to_owned());

        assert_eq!(
            facts(json!({"database": {"password": "${NOPE}", "host": "${", "user": "${NOPE:?}"}})),
            [
                (
                    ProblemKind::UnsetVariable,
                    path("database.password"),
                    "database.password: the \"NOPE\" variable is not set".to_owned()
                ),
                (
                    ProblemKind::Malformed,
                    path("database.host"),
                    "database.host: invalid interpolation format; escape a literal $ as $$".to_owned()
                ),
                (
                    ProblemKind::UnsetVariable,
                    path("database.user"),
                    "database.user: required variable NOPE is missing a value".to_owned()
                ),
            ]
        );
        assert_eq!(
            facts(json!({"database": {"ssl": true, "ssl_ca": "nope.pem"}})),
            [(
                ProblemKind::MissingFile,
                path("database.ssl_ca"),
                "database.ssl_ca: file not found".to_owned()
            )]
        );
        let cast = &facts(json!({"database": {"port": "x"}}))[0];
        assert_eq!(
            (cast.0, cast.1.as_deref()),
            (ProblemKind::Invalid, Some("database.port"))
        );
        let whole = &facts(json!([]))[0];
        assert_eq!((whole.0, whole.1.as_deref()), (ProblemKind::Invalid, None));
    }

    #[track_caller]
    fn portable(entry: &Value) -> Vec<String> {
        let checked = Entries::check_portable("sales", entry, &BTreeMap::new());
        checked.map_or_else(|problems| texts(&problems), |()| Vec::new())
    }

    #[test]
    fn a_portable_check_needs_no_file_or_home() {
        let entry = json!({
            "database": {
                "backend": "postgres", "host": "db.internal",
                "ssl": true, "ssl_ca": "gone.pem", "ssl_cert": "gone.pem", "ssl_key": "gone.pem",
            },
            "ssh": {"host": "bastion", "user": "ops", "key": "~/gone"},
        });
        assert_eq!(portable(&entry), [""; 0]);

        let mut fixture = Fixture::new();
        fixture.options.home = None;
        let found = fixture.check(&entry).expect_err("this machine lacks them");
        assert_eq!(found.lines().count(), 5, "{found}");
    }

    #[test]
    fn a_portable_check_leaves_pghostaddr_to_the_serving_machine() {
        let entry = json!({"database": {"backend": "postgres", "host": "db.internal"}});
        let found = Fixture::new().env("PGHOSTADDR", "10.0.0.9").check(&entry);
        assert!(found.expect_err("overridden here").contains("PGHOSTADDR"));
        assert_eq!(portable(&entry), [""; 0]);
    }

    #[test]
    fn a_portable_check_refuses_what_every_machine_refuses() {
        for (entry, expected) in [
            (json!([]), "expected mapping, found sequence"),
            (json!({"database": "${DB}"}), "database: expected mapping, found string"),
            (
                json!({"database": {"port": 70000, "host": "${HOST}"}}),
                "database.port: must be at most 65535",
            ),
            (
                json!({"database": {"password": "s3cret${"}}),
                "database.password: invalid interpolation format; escape a literal $ as $$",
            ),
            (
                json!({"database": {"port": "$$5"}}),
                "database.port: expected non-negative integer, found string",
            ),
            (
                json!({"database": {"backend": "sqlite", "host": "${HOST}"}}),
                "database.name (file path) is required for sqlite",
            ),
            (
                json!({"database": {"query_timeout": 30, "max_query_timeout": 10, "user": "${USER}"}}),
                "database.max_query_timeout must not be below database.query_timeout",
            ),
            (
                json!({"database": {"backend": "sqlite", "name": "${FILE}"},
                    "ssh": {"host": "${HOST}", "user": "ops", "password": "${PASS}"}}),
                "ssh.host: not supported with the sqlite backend",
            ),
            (
                json!({"ssh": {"password": "${PASS}"}}),
                "ssh.host is required when other ssh settings are set",
            ),
            (
                json!({"ssh": {"host": "${HOST}", "password": "${PASS}"}}),
                "ssh.user is required when ssh.host is set",
            ),
            (
                json!({"ssh": {"host": "${HOST}", "user": "${USER}"}}),
                "ssh.password or ssh.key is required when ssh.host is set",
            ),
            (
                json!({"ssh": {"host": "${HOST}", "user": "ops", "password": "pw", "key_passphrase": "${PASS}"}}),
                "ssh.key_passphrase requires ssh.key",
            ),
            (
                json!({"privacy": {"key": "s3cret"}}),
                "privacy.key must be at least 32 bytes",
            ),
            (
                json!({"privacy": {"categories": ["${ONE}", "s3cret"]}}),
                "privacy.categories: item 1: expected one of personal, financial, government, contact, network, \
                 digital-identity, crypto",
            ),
            (
                json!({"privacy": {"categories": ["contact", "${ONE}", "contact"]}}),
                "privacy.categories: duplicate entry 'contact'",
            ),
            (
                json!({"ssh": {"host": "b", "user": "ops", "key": ""}}),
                "ssh.key: file not found",
            ),
            (
                json!({"database": {"ssl": true, "ssl_ca": "", "ssl_key": "${KEY}"}}),
                "database.ssl_ca: file not found",
            ),
            (
                json!({"ssh": {"strict_host_key_checking": "${MODE}"}}),
                "ssh.host is required when other ssh settings are set",
            ),
        ] {
            assert_eq!(portable(&entry), [expected], "{entry}");
        }
    }

    #[test]
    fn a_portable_check_refuses_rules_that_every_machine_refuses() {
        for (entry, expected) in [
            (
                json!({"privacy": {"rules": "${RULES}"}}),
                "privacy.rules: expected mapping, found string",
            ),
            (
                json!({"privacy": {"rules": {"emails": {"columns": "${COLUMNS}", "entity": "URL"}}}}),
                "privacy.rules: emails: columns: expected sequence, found string",
            ),
            (
                json!({"database": {"name": "${NAME}"}, "privacy": {"rules": {
                    "emails": {"columns": ["${ONE}", "users.email", "users.email"], "entity": "${ENTITY}"},
                }}}),
                "privacy.rules: emails: columns: item 2 repeats item 1",
            ),
            (
                json!({"database": {"backend": "${B}", "name": "x"}, "privacy": {"rules": {
                    "emails": {"columns": ["users.email", "users.email"], "entity": "URL"},
                }}}),
                "privacy.rules: emails: columns: item 1 repeats item 0",
            ),
            (
                json!({"database": {"backend": "${B}"}, "privacy": {"rules": {
                    "emails": {"columns": ["users.email"], "entity": "URL"},
                    "mails": {"columns": ["users.email"], "entity": "URL"},
                }}}),
                "privacy.rules: mails: columns: item 0 is also in rule emails",
            ),
            (
                json!({"database": {"backend": "postgres", "name": "${X}"}, "privacy": {"rules": {
                    "emails": {"columns": ["a.public.users.email", "b.public.users.ssn"], "entity": "URL"},
                }}}),
                "privacy.rules: emails: columns: item 0, item 1: catalog segment must be database.name on postgres",
            ),
        ] {
            assert_eq!(portable(&entry), [expected], "{entry}");
        }
    }

    #[test]
    fn a_portable_check_knows_that_dbmcp_variables_are_unset() {
        let fixture = Fixture::new().env("DBMCP_FOO", "s3cret");
        let mut entries: Vec<Value> = with_secret("${DBMCP_FOO}")
            .into_iter()
            .map(|(_, entry)| entry)
            .collect();
        entries.extend([
            json!({"ssh": {"host": "${DBMCP_FOO}", "user": "ops", "password": "pw"}}),
            json!({"database": {"user": "${DBMCP_FOO:?set it}"}}),
            json!({"database": {"port": "${DBMCP_FOO:-x}"}}),
        ]);
        for entry in entries {
            let found = fixture.check(&entry).expect_err("refused");
            assert_eq!(portable(&entry).join("\n"), found, "{entry}");
        }
        for entry in [
            json!({"database": {"user": "${DBMCP_FOO}", "port": "${DBMCP_FOO}"}}),
            json!({"database": {"password": "${DBMCP_FOO:-${X}}"}}),
        ] {
            assert_eq!(portable(&entry), [""; 0], "{entry}");
        }
    }

    #[test]
    fn no_portable_rule_fails_because_of_an_unknown_value() {
        for entry in [
            json!({"database": {"backend": "sqlite", "name": "${X}"}}),
            json!({"database": {"backend": "$X"}, "ssh": {"host": "b", "user": "ops", "password": "pw"}}),
            json!({"database": {"port": "${X}", "ssl": "${X:?set it}", "readonly": "a${X}"}}),
            json!({"database": {"query_timeout": "${X}", "max_query_timeout": 10}}),
            json!({"database": {"query_timeout": 0, "max_query_timeout": "${X}"}}),
            json!({"database": {"user": "${X:-${}"}}),
            json!({"ssh": {"port": "${X}"}}),
            json!({"ssh": {"host": "${X}", "user": "${X}", "password": "${X}"}}),
            json!({"ssh": {"host": "${X}", "user": "${X}", "key": "${X}", "key_passphrase": "${X}",
                "known_hosts": "${X}", "strict_host_key_checking": "${X}"}}),
            json!({"privacy": {"mode": "${X}", "operator": "${X}", "key": "${X}", "categories": "${X}"}}),
            json!({"privacy": {"categories": ["${X}", "${X}"]}}),
            json!({"database": {"backend": "postgres", "name": "${X}"}, "privacy": {"rules": {
                "emails": {"columns": ["users.email", "shop.public.users.email", "*.public.users.email"],
                    "entity": "URL", "operator": "${X}"},
            }}}),
            json!({"database": {"backend": "${X}", "name": "shop"}, "privacy": {"rules": {
                "emails": {"columns": ["users.email", "shop.users.email", "shop.a.users.email"], "entity": "URL"},
            }}}),
            json!({"database": {"backend": "postgres", "name": "${X}"}, "privacy": {"rules": {
                "emails": {"columns": ["shop.public.users.email", "s*.public.users.mail"], "entity": "URL"},
                "phones": {"columns": ["SHOP.public.users.phone"], "entity": "URL"},
            }}}),
            json!({"database": {"backend": "${X}"}, "privacy": {"rules": {
                "emails": {"columns": ["users.email", "main.users.email"], "entity": "URL"},
            }}}),
            json!({"database": {"ssl": "${X}", "ssl_ca": ""}}),
            json!({"privacy": {"rules": {
                "emails": {"columns": ["${X}", "${X}"], "entity": "${X}"},
            }}}),
        ] {
            assert_eq!(portable(&entry), [""; 0], "{entry}");
        }
    }

    #[test]
    fn a_portable_check_takes_secrets_as_a_check_does() {
        let secrets = |path: &str, secret: &str| BTreeMap::from([(path.to_owned(), SecretString::from(secret))]);
        let entry = json!({"ssh": {"host": "bastion", "user": "ops"}});
        Entries::check_portable("sales", &entry, &secrets("ssh.password", "${")).expect("a secret is not interpolated");
        for (path, secret, expected) in [
            ("privacy.key", "s3cret", "privacy.key must be at least 32 bytes"),
            (
                "database.host",
                "s3cret",
                "database.host: not a secret of a source; expected one of database.password, privacy.key, \
                 ssh.password, ssh.key_passphrase",
            ),
        ] {
            let problems = Entries::check_portable("sales", &json!({}), &secrets(path, secret)).expect_err("refused");
            assert_eq!(texts(&problems), [expected]);
        }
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
    fn paths_resolve_against_the_stored_dir_when_set() {
        let mut fixture = Fixture::new();
        let store = fixture.dir.path().join("store");
        fixture.options.stored_dir = Some(store.clone());
        let entry = json!({"database": {"backend": "sqlite", "name": "data/shop.db"}});
        let (source, _) = fixture.check(&entry).expect("valid");
        assert_eq!(
            source.database.name,
            Some(store.join("data/shop.db").display().to_string())
        );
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

    #[test]
    fn entries_differ_by_a_variable_but_not_by_a_setting() {
        let fixture = Fixture::new().env("SALES_PASSWORD", "old");
        let entries = fixture.entries();
        let fixture = fixture.env("DBMCP_LOG_LEVEL", "debug");
        assert_eq!(entries, fixture.entries());
        assert_ne!(entries, fixture.env("SALES_PASSWORD", "new").entries());
    }

    #[test]
    fn secrets_are_the_secret_settings_a_source_sets() {
        let expected: Vec<&str> = known_settings()
            .filter(|setting| setting.per_source() && setting.is_secret())
            .map(KnownSetting::path)
            .collect();
        assert_eq!(Entries::SECRETS, expected.as_slice());
    }
}
