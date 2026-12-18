//! Loading and validation errors, and the settings they involve.
//!
//! [`ConfigError`] says what is wrong. [`Diagnostic`] wraps one with the
//! settings its producer knows are involved: the ones whose values caused
//! it and the required ones that are unset. Activation rules in the loader
//! and every section's `validate()` share this one type; the loader attaches
//! each involved value's [`Source`] before rendering.
//!
//! [`LoadError`] is what `load` returns; an [`InputError`] is one invalid
//! input found earlier, by the settings check.

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;

use crate::registry::Setting;
use crate::source::Source;
use dbmcp_types::{Transport, source};

/// What is wrong with the configuration.
///
/// Each message names the setting by its dotted YAML key path.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// `source.database` is required for `SQLite`.
    #[error("source.database (file path) is required for sqlite")]
    MissingSqliteDatabase,

    /// `source.max_query_timeout` caps a disabled `source.query_timeout`.
    #[error("source.max_query_timeout requires source.query_timeout to be set above 0")]
    MaxQueryTimeoutWithoutTimeout,

    /// `source.max_query_timeout` is below `source.query_timeout`.
    #[error("source.max_query_timeout ({0}) must not be below source.query_timeout ({1})")]
    MaxQueryTimeoutBelowTimeout(u64, u64),

    /// A configured file (SSL certificate, SSH key) was not found.
    #[error("{0}: file not found: {1}")]
    FileNotFound(&'static str, String),

    /// A list setting was set to an empty list.
    #[error("{0} must not be empty when set")]
    EmptyList(&'static str),

    /// A list setting repeats an entry.
    #[error("{0}: duplicate entry '{1}'")]
    DuplicateListEntry(&'static str, String),

    /// HTTP bind host is empty or whitespace.
    #[error("http.host must not be empty")]
    EmptyHttpHost,

    /// HTTP bearer token was supplied but is empty or whitespace.
    #[error("http.auth_token must not be empty when set")]
    EmptyHttpAuthToken,

    /// HTTP bind host is not loopback and no bearer token is configured.
    #[error("http.host: refusing to bind non-loopback host '{0}' without authentication")]
    UnauthenticatedNonLoopbackBind(String),

    /// An allowed-origins entry is not a valid origin.
    #[error(
        "http.allowed_origins: entry '{0}' is not a valid origin; \
         expected `<scheme>://<host>[:<port>|:*]` or `null`"
    )]
    InvalidAllowedOrigin(String),

    /// Privacy hash key was supplied but is empty or whitespace.
    #[error("privacy.key must not be empty when set")]
    EmptyPrivacyKey,

    /// Privacy hash key is shorter than the minimum length, in bytes.
    #[error("privacy.key must be at least 32 bytes, got {0}")]
    PrivacyKeyTooShort(usize),

    /// A rule's catalog segment does not fit the backend.
    #[error("privacy.rules: {rule}: columns: {items}: catalog segment must be {expected} on {backend}")]
    PrivacyRuleCatalog {
        /// The rule's name.
        rule: String,
        /// The offending items, e.g. `item 0, item 2`.
        items: String,
        /// What the segment must be: `def`, `main`, or `source.database`.
        expected: String,
        /// The configured backend.
        backend: source::Backend,
    },

    /// A shortened rule key needs `source.database` to fill its database.
    #[error(
        "privacy.rules: {rule}: columns: {items}: a key without its database requires source.database on {backend}"
    )]
    PrivacyRuleNeedsDatabase {
        /// The rule's name.
        rule: String,
        /// The offending items, e.g. `item 0, item 2`.
        items: String,
        /// The configured backend.
        backend: source::Backend,
    },

    /// A rule lists the same column twice.
    #[error("privacy.rules: {rule}: columns: {} repeats item {first}", subject(*item, *whole))]
    PrivacyRuleRepeat {
        /// The rule's name.
        rule: String,
        /// The repeated item.
        item: usize,
        /// Whether every alternative of the item repeats `first`, not only some.
        whole: bool,
        /// The item it repeats.
        first: usize,
    },

    /// A rule lists a column an earlier rule lists too.
    #[error("privacy.rules: {rule}: columns: {} is also in rule {other}", subject(*item, *whole))]
    PrivacyRuleShared {
        /// The rule's name.
        rule: String,
        /// The shared item.
        item: usize,
        /// Whether every alternative of the item is in `other`, not only some.
        whole: bool,
        /// The earlier rule's name.
        other: String,
    },

    /// `telemetry.endpoint` is not an absolute `http` or `https` URL.
    #[error("telemetry.endpoint: must be a valid absolute http or https URL")]
    TelemetryEndpointNotHttp,

    /// `telemetry.endpoint` carries a user name or password.
    #[error("telemetry.endpoint: must not contain a user name or password")]
    TelemetryEndpointUserinfo,

    /// `telemetry.endpoint` already ends in the `/v1/metrics` dbmcp appends.
    #[error("telemetry.endpoint: must be a base URL; dbmcp appends /v1/metrics itself")]
    TelemetryEndpointSignalPath,

    /// `telemetry.headers` sets a header the client owns.
    #[error("telemetry.headers: header {0} is set by dbmcp")]
    ReservedTelemetryHeader(&'static str),

    /// A `telemetry.headers` entry is invalid HTTP or repeats a name.
    ///
    /// Names compare case-insensitively.
    #[error("telemetry.headers: an entry is not a valid HTTP header")]
    InvalidTelemetryHeader,

    /// `telemetry.resource_attributes` sets a `dbmcp.` key.
    #[error("telemetry.resource_attributes: keys starting with dbmcp. are reserved")]
    ReservedTelemetryAttribute,

    /// SSH tunnelling was requested for the `SQLite` backend.
    #[error("ssh.host: not supported with the sqlite backend")]
    SshSqliteUnsupported,

    /// Other SSH settings were set without `ssh.host`.
    #[error("ssh.host is required when other ssh settings are set")]
    MissingSshHost,

    /// `ssh.host` was set to an empty string.
    #[error("ssh.host must not be empty")]
    EmptySshHost,

    /// `ssh.host` was set without `ssh.user`.
    #[error("ssh.user is required when ssh.host is set")]
    MissingSshUser,

    /// `ssh.host` was set without a password or key.
    #[error("ssh.password or ssh.key is required when ssh.host is set")]
    MissingSshAuth,

    /// Two sources pin the same `ssh.local_port`; names the first source holding it.
    #[error("ssh.local_port repeats the port of source {0}")]
    SharedSshLocalPort(String),

    /// `ssh.key_passphrase` was set without `ssh.key`.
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
/// setting that has one, e.g. `… ; set DBMCP_SOURCE_DATABASE or source.database in the
/// config file (from DBMCP_SOURCE_BACKEND)`. An [`entry`](Self::entry)'s
/// problem starts with `sources.<id>.` and its hint names the entry's own keys.
#[derive(Debug)]
pub struct Diagnostic {
    /// What is wrong.
    pub error: ConfigError,
    /// Settings whose values caused the problem, each with its source once known.
    pub involved: Vec<(Setting, Option<Source>)>,
    /// Required settings that are unset; any one of them fixes the problem.
    pub missing: Vec<Setting>,
    /// The id of the `sources:` entry the problem belongs to; `None` for the root.
    pub entry: Option<String>,
}

impl Diagnostic {
    /// Wraps `error` with no involved or missing settings.
    #[must_use]
    pub fn new(error: ConfigError) -> Self {
        Self {
            error,
            involved: Vec::new(),
            missing: Vec::new(),
            entry: None,
        }
    }

    /// Adds settings whose values caused the problem.
    #[must_use]
    pub fn involving(mut self, settings: &[Setting]) -> Self {
        self.involved.extend(settings.iter().map(|setting| (*setting, None)));
        self
    }

    /// Adds required settings that are unset.
    #[must_use]
    pub fn missing(mut self, settings: &[Setting]) -> Self {
        self.missing.extend_from_slice(settings);
        self
    }

    /// Names the source `id` the problem belongs to.
    #[must_use]
    pub fn entry(mut self, id: &str) -> Self {
        self.entry = Some(id.to_owned());
        self
    }

    /// Fills each involved setting's source from `sources`, keeping known ones.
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
        // An entry's settings are YAML only, so its hints name its own keys.
        let prefix = self.entry.as_ref().map_or_default(|id| format!("sources.{id}."));
        write!(f, "{prefix}{}", self.error)?;
        match (self.missing.as_slice(), &self.entry) {
            ([], _) => {}
            (many, Some(_)) => {
                let keys: Vec<String> = many.iter().map(|setting| format!("{prefix}{}", setting.path)).collect();
                match keys.as_slice() {
                    [key] => write!(f, "; set {key} in the config file")?,
                    keys => write!(f, "; set one of {} in the config file", keys.join(", "))?,
                }
            }
            ([setting], None) => match setting.env {
                Some(env) => write!(f, "; set {env} or {} in the config file", setting.path)?,
                None => write!(f, "; set {} in the config file", setting.path)?,
            },
            (many, None) => {
                let routes: Vec<String> = many
                    .iter()
                    .map(|setting| match setting.env {
                        Some(env) => format!("{env} ({})", setting.path),
                        None => format!("{} in the config file", setting.path),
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

/// Converts collected diagnostics into a `validate()` result.
///
/// # Errors
///
/// Returns `diagnostics` when it is not empty.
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

/// Reports each entry of `list` that repeats an earlier one.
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

/// Why loading failed; each variant renders one user-facing message.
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
        let diagnostic = Diagnostic::new(ConfigError::MissingSqliteDatabase).missing(&[registry::SOURCE_DATABASE]);
        assert_eq!(
            diagnostic.to_string(),
            "source.database (file path) is required for sqlite; set DBMCP_SOURCE_DATABASE or source.database in the config file"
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
        let mut diagnostic = Diagnostic::new(ConfigError::SshSqliteUnsupported)
            .involving(&[registry::SSH_HOST, registry::SOURCE_BACKEND]);
        diagnostic.attach_sources(&HashMap::from([
            ("ssh.host", env_source("DBMCP_SSH_HOST")),
            ("source.backend", env_source("DBMCP_SOURCE_BACKEND")),
        ]));
        assert_eq!(
            diagnostic.to_string(),
            "ssh.host: not supported with the sqlite backend \
             (ssh.host from DBMCP_SSH_HOST; source.backend from DBMCP_SOURCE_BACKEND)"
        );
    }

    #[test]
    fn involved_settings_without_a_source_are_skipped() {
        let mut diagnostic = Diagnostic::new(ConfigError::SshSqliteUnsupported)
            .involving(&[registry::SSH_HOST, registry::SOURCE_BACKEND]);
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
