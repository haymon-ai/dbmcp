//! Loading and validation errors, and the settings they involve.
//!
//! Activation rules in the loader and every section's `validate()` share
//! [`Diagnostic`]; the loader attaches each involved value's [`Source`]
//! before rendering. An [`InputError`] is found earlier, by the settings check.

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;

use crate::registry::Setting;
use crate::source::Source;
use dbmcp_types::{Transport, database};

/// Each message names the setting by its dotted YAML key path.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("database.name (file path) is required for sqlite")]
    MissingSqliteDatabase,

    #[error("database.max_query_timeout requires database.query_timeout to be set above 0")]
    MaxQueryTimeoutWithoutTimeout,

    /// Names only the settings: a timeout can be the value of a variable.
    #[error("database.max_query_timeout must not be below database.query_timeout")]
    MaxQueryTimeoutBelowTimeout,

    #[error(
        "database.host: PGHOSTADDR in the environment would override this host name; unset it or use an IP address"
    )]
    HostOverridden,

    /// Names only the setting: the path can hold the value of a variable.
    #[error("{0}: file not found")]
    FileNotFound(&'static str),

    #[error("{0} must not be empty when set")]
    EmptyList(&'static str),

    #[error("{0}: duplicate entry '{1}'")]
    DuplicateListEntry(&'static str, String),

    #[error("http.host must not be empty")]
    EmptyHttpHost,

    #[error("http.auth_token must not be empty when set")]
    EmptyHttpAuthToken,

    #[error("http.host: refusing to bind non-loopback host '{0}' without authentication")]
    UnauthenticatedNonLoopbackBind(String),

    #[error(
        "http.allowed_origins: entry '{0}' is not a valid origin; \
         expected `<scheme>://<host>[:<port>|:*]` or `null`"
    )]
    InvalidAllowedOrigin(String),

    #[error("privacy.key must not be empty when set")]
    EmptyPrivacyKey,

    /// Leaves out the length found, which would tell something about the secret.
    #[error("privacy.key must be at least 32 bytes")]
    PrivacyKeyTooShort,

    #[error("privacy.rules: {rule}: columns: {items}: catalog segment must be {expected} on {backend}")]
    PrivacyRuleCatalog {
        rule: String,
        /// The offending items, e.g. `item 0, item 2`.
        items: String,
        /// What the segment must be: `def`, `main`, or `database.name`.
        expected: String,
        backend: database::Backend,
    },

    /// A shortened rule key needs `database.name` to fill its database.
    #[error("privacy.rules: {rule}: columns: {items}: a key without its database requires database.name on {backend}")]
    PrivacyRuleNeedsDatabase {
        rule: String,
        /// The offending items, e.g. `item 0, item 2`.
        items: String,
        backend: database::Backend,
    },

    #[error("privacy.rules: {rule}: columns: {} repeats item {first}", subject(*item, *whole))]
    PrivacyRuleRepeat {
        rule: String,
        item: usize,
        /// Whether every alternative of the item repeats `first`, not only some.
        whole: bool,
        first: usize,
    },

    #[error("privacy.rules: {rule}: columns: {} is also in rule {other}", subject(*item, *whole))]
    PrivacyRuleShared {
        rule: String,
        item: usize,
        /// Whether every alternative of the item is in `other`, not only some.
        whole: bool,
        other: String,
    },

    #[error("telemetry.endpoint: must be a valid absolute http or https URL")]
    TelemetryEndpointNotHttp,

    #[error("telemetry.endpoint: must not contain a user name or password")]
    TelemetryEndpointUserinfo,

    #[error("telemetry.endpoint: must be a base URL; dbmcp appends /v1/metrics itself")]
    TelemetryEndpointSignalPath,

    #[error("telemetry.headers: header {0} is set by dbmcp")]
    ReservedTelemetryHeader(&'static str),

    /// A `telemetry.headers` entry is invalid HTTP or repeats a name.
    ///
    /// Names compare case-insensitively.
    #[error("telemetry.headers: an entry is not a valid HTTP header")]
    InvalidTelemetryHeader,

    #[error("telemetry.resource_attributes: keys starting with dbmcp. are reserved")]
    ReservedTelemetryAttribute,

    #[error("ssh.host: not supported with the sqlite backend")]
    SshSqliteUnsupported,

    #[error("ssh.host is required when other ssh settings are set")]
    MissingSshHost,

    #[error("ssh.host must not be empty")]
    EmptySshHost,

    #[error("ssh.user is required when ssh.host is set")]
    MissingSshUser,

    #[error("ssh.password or ssh.key is required when ssh.host is set")]
    MissingSshAuth,

    /// Two sources pin the same `ssh.local_port`; names the first source holding it.
    #[error("ssh.local_port repeats the port of source {0}")]
    SharedSshLocalPort(String),

    #[error("ssh.key_passphrase requires ssh.key")]
    SshKeyPassphraseWithoutKey,

    /// `known_hosts` could not be resolved and host-key checking is on.
    #[error("ssh.known_hosts is required when the home directory cannot be determined")]
    MissingSshKnownHosts,
}

/// One configuration problem plus the settings its producer says are involved.
///
/// Renders as the error, then a hint naming every way to set the
/// [`missing`](Self::missing) settings, then the source of each involved
/// setting that has one, e.g. `… ; set DBMCP_DB_NAME or database.name in the
/// config file (from DBMCP_DB_BACKEND)`. An [`entry`](Self::entry)'s
/// problem starts with `sources.<id>.` and its hint names the entry's own keys.
#[derive(Debug)]
pub struct Diagnostic {
    pub error: ConfigError,
    /// Settings whose values caused the problem, each with its source once known.
    pub involved: Vec<(Setting, Option<Source>)>,
    /// Required settings that are unset; any one of them fixes the problem.
    pub missing: Vec<Setting>,
    /// The id of the `sources:` entry the problem belongs to; `None` for the root.
    pub entry: Option<String>,
}

impl Diagnostic {
    #[must_use]
    pub fn new(error: ConfigError) -> Self {
        Self {
            error,
            involved: Vec::new(),
            missing: Vec::new(),
            entry: None,
        }
    }

    #[must_use]
    pub fn involving(mut self, settings: &[Setting]) -> Self {
        self.involved.extend(settings.iter().map(|setting| (*setting, None)));
        self
    }

    #[must_use]
    pub fn missing(mut self, settings: &[Setting]) -> Self {
        self.missing.extend_from_slice(settings);
        self
    }

    #[must_use]
    pub fn entry(mut self, id: &str) -> Self {
        self.entry = Some(id.to_owned());
        self
    }

    pub fn attach_sources(&mut self, sources: &HashMap<&'static str, Source>) {
        for (setting, source) in &mut self.involved {
            if source.is_none() {
                *source = sources.get(setting.path).cloned();
            }
        }
    }
}

impl From<ConfigError> for Diagnostic {
    fn from(error: ConfigError) -> Self {
        Self::new(error)
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let prefix = self.entry.as_ref().map_or_default(|id| format!("sources.{id}."));
        write!(f, "{prefix}{}", self.error)?;
        // `sources:` entries are YAML only.
        let routes: Vec<(Option<&str>, String)> = self
            .missing
            .iter()
            .map(|setting| match self.entry {
                Some(_) => (None, format!("{prefix}{}", setting.path)),
                None => (setting.env, setting.path.to_owned()),
            })
            .collect();
        match routes.as_slice() {
            [] => {}
            [(Some(env), key)] => write!(f, "; set {env} or {key} in the config file")?,
            [(None, key)] => write!(f, "; set {key} in the config file")?,
            many => {
                let routes: Vec<String> = many
                    .iter()
                    .map(|(env, key)| match env {
                        Some(env) => format!("{env} ({key})"),
                        None => format!("{key} in the config file"),
                    })
                    .collect();
                write!(f, "; set one of {}", routes.join(", "))?;
            }
        }
        let sourced: Vec<(&str, &Source)> = self
            .involved
            .iter()
            .filter_map(|(setting, source)| source.as_ref().map(|source| (setting.path, source)))
            .collect();
        match sourced.as_slice() {
            [] => Ok(()),
            [(_, source)] if self.involved.len() == 1 => write!(f, " (from {source})"),
            many => {
                let list: Vec<String> = many
                    .iter()
                    .map(|(path, source)| format!("{prefix}{path} from {source}"))
                    .collect();
                write!(f, " ({})", list.join("; "))
            }
        }
    }
}

pub(crate) fn into_result(diagnostics: Vec<Diagnostic>) -> Result<(), Vec<Diagnostic>> {
    if diagnostics.is_empty() {
        Ok(())
    } else {
        Err(diagnostics)
    }
}

/// Names an item, or one of its brace alternatives when only some are meant.
fn subject(item: usize, whole: bool) -> String {
    if whole {
        format!("item {item}")
    } else {
        format!("an alternative of item {item}")
    }
}

pub(crate) fn duplicates<T: PartialEq + fmt::Display>(
    setting: Setting,
    list: &[T],
) -> impl Iterator<Item = Diagnostic> + '_ {
    list.iter()
        .enumerate()
        .filter(|(i, entry)| list[..*i].contains(entry))
        .map(move |(_, entry)| {
            Diagnostic::new(ConfigError::DuplicateListEntry(setting.path, entry.to_string())).involving(&[setting])
        })
}

/// Loading failed; carries the warnings collected before the failure.
#[derive(Debug, thiserror::Error)]
#[error("{kind}")]
pub struct LoadError {
    /// Warnings collected before the failing stage.
    pub warnings: Vec<String>,
    /// The transport a valid `transport` value selects, as far as loading got.
    ///
    /// The process env always counts and the env files once read; a config
    /// file's value only when every config file was read and was well
    /// formed. `None` when no source known by then sets it.
    pub transport: Option<Transport>,
    pub(crate) kind: LoadErrorKind,
}

impl LoadError {
    /// Returns the failure's class, e.g. `invalid settings`.
    ///
    /// The class is the message's header without the file path, so a
    /// caller can show it before the first problem.
    #[must_use]
    pub fn class(&self) -> String {
        match &self.kind {
            LoadErrorKind::List { .. } => "invalid file list".into(),
            LoadErrorKind::Read { what, .. } => format!("failed to read {what}"),
            LoadErrorKind::EnvFile { .. } => "failed to load env file".into(),
            LoadErrorKind::Parse { .. } => "failed to parse config file".into(),
            LoadErrorKind::Interpolate { .. } => "failed to interpolate config file".into(),
            LoadErrorKind::Settings(_) => "invalid settings".into(),
            LoadErrorKind::Invalid(_) => "configuration validation failed".into(),
        }
    }

    /// Returns each problem as one line, as the message's bullets.
    ///
    /// An env file's bullets gain its path, which the message shows only in
    /// its header.
    #[must_use]
    pub fn problems(&self) -> Vec<String> {
        match &self.kind {
            LoadErrorKind::List { origin, problem } => vec![format!("{origin}: {problem}")],
            LoadErrorKind::Read {
                path, origin, source, ..
            } => vec![format!("{} (from {origin}): {source}", path.display())],
            LoadErrorKind::EnvFile { path, errors } => errors
                .iter()
                .map(|error| format!("{}: {error}", path.display()))
                .collect(),
            LoadErrorKind::Parse { errors, .. } | LoadErrorKind::Interpolate { errors, .. } => errors.clone(),
            LoadErrorKind::Settings(errors) => errors.iter().map(ToString::to_string).collect(),
            LoadErrorKind::Invalid(diagnostics) => diagnostics.iter().map(ToString::to_string).collect(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum LoadErrorKind {
    #[error("{origin}: {problem}")]
    List { origin: String, problem: &'static str },

    #[error("failed to read {what} {} (from {origin}): {source}", path.display())]
    Read {
        what: &'static str,
        path: PathBuf,
        origin: String,
        source: std::io::Error,
    },

    #[error("failed to load env file {}:{}", path.display(), Bullets(errors))]
    EnvFile { path: PathBuf, errors: Vec<String> },

    #[error("failed to parse config file {}:{}", path.display(), Bullets(errors))]
    Parse { path: PathBuf, errors: Vec<String> },

    #[error("failed to interpolate config file {}:{}", path.display(), Bullets(errors))]
    Interpolate { path: PathBuf, errors: Vec<String> },

    #[error("invalid settings:{}", Bullets(.0))]
    Settings(Vec<InputError>),

    #[error("configuration validation failed:{}", Bullets(.0))]
    Invalid(Vec<Diagnostic>),
}

struct Bullets<'a, T>(&'a [T]);

impl<T: fmt::Display> fmt::Display for Bullets<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for error in self.0 {
            write!(f, "\n  - {error}")?;
        }
        Ok(())
    }
}

/// One invalid input: a malformed config file or a failing value.
///
/// Renders value-free as `<source>: <path>: <reason>`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{from}: {path}: {reason}")]
pub(crate) struct InputError {
    /// Where the value or key is.
    pub(crate) from: Source,
    /// Dotted YAML key path, or `<root>`.
    pub(crate) path: String,
    /// Value-free reason, e.g. `must be at least 1`.
    pub(crate) reason: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry;

    fn env_source(name: &'static str) -> Source {
        Source::Env(name)
    }

    #[test]
    fn bare_diagnostic_renders_the_error() {
        let diagnostic = Diagnostic::new(ConfigError::EmptySshHost);
        assert_eq!(diagnostic.to_string(), "ssh.host must not be empty");
    }

    #[test]
    fn single_missing_setting_names_env_and_key() {
        let diagnostic = Diagnostic::new(ConfigError::MissingSqliteDatabase).missing(&[registry::DB_NAME]);
        assert_eq!(
            diagnostic.to_string(),
            "database.name (file path) is required for sqlite; set DBMCP_DB_NAME or database.name in the config file"
        );
    }

    #[test]
    fn several_missing_settings_list_every_route() {
        let diagnostic =
            Diagnostic::new(ConfigError::MissingSshAuth).missing(&[registry::SSH_PASSWORD, registry::SSH_KEY]);
        assert!(
            diagnostic
                .to_string()
                .ends_with("; set one of DBMCP_SSH_PASSWORD (ssh.password), DBMCP_SSH_KEY (ssh.key)")
        );
    }

    #[test]
    fn one_involved_source_renders_as_from() {
        let mut diagnostic = Diagnostic::new(ConfigError::EmptyHttpHost).involving(&[registry::HTTP_HOST]);
        diagnostic.attach_sources(&HashMap::from([("http.host", env_source("DBMCP_HTTP_HOST"))]));
        assert_eq!(
            diagnostic.to_string(),
            "http.host must not be empty (from DBMCP_HTTP_HOST)"
        );
    }

    #[test]
    fn several_involved_sources_are_listed_per_setting() {
        let mut diagnostic =
            Diagnostic::new(ConfigError::SshSqliteUnsupported).involving(&[registry::SSH_HOST, registry::DB_BACKEND]);
        diagnostic.attach_sources(&HashMap::from([
            ("ssh.host", env_source("DBMCP_SSH_HOST")),
            ("database.backend", env_source("DBMCP_DB_BACKEND")),
        ]));
        assert_eq!(
            diagnostic.to_string(),
            "ssh.host: not supported with the sqlite backend \
             (ssh.host from DBMCP_SSH_HOST; database.backend from DBMCP_DB_BACKEND)"
        );
    }

    #[test]
    fn involved_settings_without_a_source_are_skipped() {
        let mut diagnostic =
            Diagnostic::new(ConfigError::SshSqliteUnsupported).involving(&[registry::SSH_HOST, registry::DB_BACKEND]);
        diagnostic.attach_sources(&HashMap::from([("ssh.host", env_source("DBMCP_SSH_HOST"))]));
        assert!(diagnostic.to_string().ends_with("(ssh.host from DBMCP_SSH_HOST)"));
    }

    #[test]
    fn attach_keeps_sources_already_known() {
        let mut diagnostic = Diagnostic::new(ConfigError::EmptyHttpHost);
        diagnostic
            .involved
            .push((registry::HTTP_HOST, Some(env_source("FIRST"))));
        diagnostic.attach_sources(&HashMap::from([("http.host", env_source("SECOND"))]));
        assert!(diagnostic.to_string().ends_with("(from FIRST)"));
    }

    #[test]
    fn duplicates_report_each_repeat_once() {
        let list = ["a", "b", "a", "a"];
        let found: Vec<String> = duplicates(registry::HTTP_ALLOWED_HOSTS, &list)
            .map(|d| d.error.to_string())
            .collect();
        assert_eq!(found, ["http.allowed_hosts: duplicate entry 'a'"; 2]);
    }
}
