//! Loading and validation errors, and the settings they involve.
//!
//! Activation rules in the loader and every section's `validate()` share
//! [`Diagnostic`]; the loader attaches each involved value's [`Source`]
//! before rendering. An [`InputError`] is found earlier, by the settings check.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};

use crate::interpolate;
use crate::problem::{self, Problem, ProblemKind};
use crate::registry::Setting;
use crate::source::Source;
use dbmcp_env::{LineError, LineReason};
use dbmcp_types::{Transport, database};

/// Each message names the setting by its dotted YAML key path.
///
/// A source's message quotes no free-form value: it may come from a variable.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("database.name (file path) is required for sqlite")]
    MissingSqliteDatabase,

    #[error("database.max_query_timeout requires database.query_timeout to be set above 0")]
    MaxQueryTimeoutWithoutTimeout,

    #[error("database.max_query_timeout must not be below database.query_timeout")]
    MaxQueryTimeoutBelowTimeout,

    #[error(
        "database.host: PGHOSTADDR in the environment would override this host name; unset it or use an IP address"
    )]
    HostOverridden,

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

impl ConfigError {
    /// The setting the message names first.
    const fn setting(&self) -> &'static str {
        match self {
            Self::MissingSqliteDatabase => "database.name",
            Self::MaxQueryTimeoutWithoutTimeout | Self::MaxQueryTimeoutBelowTimeout => "database.max_query_timeout",
            Self::HostOverridden => "database.host",
            Self::FileNotFound(setting) | Self::EmptyList(setting) | Self::DuplicateListEntry(setting, _) => setting,
            Self::EmptyHttpHost | Self::UnauthenticatedNonLoopbackBind(_) => "http.host",
            Self::EmptyHttpAuthToken => "http.auth_token",
            Self::InvalidAllowedOrigin(_) => "http.allowed_origins",
            Self::EmptyPrivacyKey | Self::PrivacyKeyTooShort => "privacy.key",
            Self::PrivacyRuleCatalog { .. }
            | Self::PrivacyRuleNeedsDatabase { .. }
            | Self::PrivacyRuleRepeat { .. }
            | Self::PrivacyRuleShared { .. } => "privacy.rules",
            Self::TelemetryEndpointNotHttp | Self::TelemetryEndpointUserinfo | Self::TelemetryEndpointSignalPath => {
                "telemetry.endpoint"
            }
            Self::ReservedTelemetryHeader(_) | Self::InvalidTelemetryHeader => "telemetry.headers",
            Self::ReservedTelemetryAttribute => "telemetry.resource_attributes",
            Self::SshSqliteUnsupported | Self::MissingSshHost | Self::EmptySshHost => "ssh.host",
            Self::MissingSshUser => "ssh.user",
            Self::MissingSshAuth => "ssh.password",
            Self::SharedSshLocalPort(_) => "ssh.local_port",
            Self::SshKeyPassphraseWithoutKey => "ssh.key_passphrase",
            Self::MissingSshKnownHosts => "ssh.known_hosts",
        }
    }

    /// The free-form value the message quotes, and the message with `...` in its place.
    fn value(&self) -> Option<(&str, String)> {
        let free = "...".to_owned();
        match self {
            Self::DuplicateListEntry(setting, value) => Some((value, Self::DuplicateListEntry(setting, free))),
            Self::UnauthenticatedNonLoopbackBind(value) => Some((value, Self::UnauthenticatedNonLoopbackBind(free))),
            Self::InvalidAllowedOrigin(value) => Some((value, Self::InvalidAllowedOrigin(free))),
            _ => None,
        }
        .map(|(value, error)| (value.as_str(), error.to_string()))
    }

    /// The error alone, as an entry check reports it.
    pub(crate) fn problem(&self) -> Problem {
        Diagnostic::shape(self, None)
    }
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

impl Diagnostic {
    /// The rendered problem, with the error's value in its own field.
    pub(crate) fn problem(&self) -> Problem {
        Self::shape(&self.error, Some(self))
    }

    /// A `diagnostic` words the whole message around the error's text.
    fn shape(error: &ConfigError, diagnostic: Option<&Self>) -> Problem {
        let render = |text: String| match diagnostic {
            Some(diagnostic) => Rendered(diagnostic, &text).to_string(),
            None => text,
        };
        let kind = match error {
            ConfigError::FileNotFound(_) => ProblemKind::MissingFile,
            _ => ProblemKind::Invalid,
        };
        let path = format!("{}{}", diagnostic.map_or_default(Self::prefix), error.setting());
        match error.value() {
            Some((value, free)) => Problem::new(kind, render(free)).quoting(value, render(error.to_string())),
            None => Problem::new(kind, render(error.to_string())),
        }
        .about(path)
    }

    fn prefix(&self) -> String {
        self.entry.as_ref().map_or_default(|id| format!("sources.{id}."))
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Rendered(self, &self.error.to_string()).fmt(f)
    }
}

/// A diagnostic around the given text of its error.
struct Rendered<'a>(&'a Diagnostic, &'a str);

impl fmt::Display for Rendered<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self(diagnostic, error) = *self;
        let prefix = diagnostic.prefix();
        write!(f, "{prefix}{error}")?;
        // `sources:` entries are YAML only.
        let routes: Vec<(Option<&str>, String)> = diagnostic
            .missing
            .iter()
            .map(|setting| match diagnostic.entry {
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
        let sourced: Vec<(&str, &Source)> = diagnostic
            .involved
            .iter()
            .filter_map(|(setting, source)| source.as_ref().map(|source| (setting.path, source)))
            .collect();
        match sourced.as_slice() {
            [] => Ok(()),
            [(_, source)] if diagnostic.involved.len() == 1 => write!(f, " (from {source})"),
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
    pub warnings: Vec<Problem>,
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

    /// Returns each problem; each displays as one line, as the message's bullets.
    ///
    /// An env file's bullets gain its path, which the message shows only in
    /// its header.
    #[must_use]
    pub fn problems(&self) -> Vec<Problem> {
        match &self.kind {
            LoadErrorKind::List { origin, problem } => {
                vec![Problem::new(ProblemKind::Invalid, format!("{origin}: {problem}"))]
            }
            LoadErrorKind::Read {
                path, origin, source, ..
            } => {
                let kind = match source.kind() {
                    std::io::ErrorKind::NotFound => ProblemKind::MissingFile,
                    _ => ProblemKind::Unreadable,
                };
                let reason = format!("{} (from {origin}): {source}", path.display());
                vec![Problem::new(kind, reason)]
            }
            LoadErrorKind::EnvFile { path, errors } => {
                errors.iter().map(|error| env_file_problem(path, error)).collect()
            }
            LoadErrorKind::Parse { errors, .. } => errors
                .iter()
                .map(|error| Problem::new(ProblemKind::Syntax, error.as_str()))
                .collect(),
            LoadErrorKind::Interpolate { errors, .. } => errors.clone(),
            LoadErrorKind::Settings(errors) => errors.iter().map(InputError::problem).collect(),
            LoadErrorKind::Invalid(diagnostics) => diagnostics.iter().map(Diagnostic::problem).collect(),
        }
    }

    /// Returns the path of each setting whose `${}` variable is not set, each once.
    #[must_use]
    pub fn unset(&self) -> Vec<String> {
        problem::unset(self.warnings.iter().chain(&self.problems()))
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
    EnvFile { path: PathBuf, errors: Vec<LineError> },

    #[error("failed to parse config file {}:{}", path.display(), Bullets(errors))]
    Parse { path: PathBuf, errors: Vec<String> },

    #[error("failed to interpolate config file {}:{}", path.display(), Bullets(errors))]
    Interpolate { path: PathBuf, errors: Vec<Problem> },

    #[error("invalid settings:{}", Bullets(.0))]
    Settings(Vec<InputError>),

    #[error("configuration validation failed:{}", Bullets(.0))]
    Invalid(Vec<Diagnostic>),
}

fn env_file_problem(path: &Path, error: &LineError) -> Problem {
    let file = path.display();
    match &error.reason {
        LineReason::Syntax(_) => Problem::new(ProblemKind::Syntax, format!("{file}: {error}")),
        LineReason::Template { key, error: template } => {
            let lead = format!("{file}: line {}: {key}", error.line);
            interpolate::failed(template, &lead).about_env(key)
        }
    }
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

impl InputError {
    pub(crate) fn problem(&self) -> Problem {
        Problem::setting(ProblemKind::Invalid, &self.path, &self.reason).located(Some(self.from.clone()))
    }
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
    fn a_diagnostic_problem_displays_as_the_diagnostic_and_holds_the_value_apart() {
        let mut diagnostic = Diagnostic::new(ConfigError::UnauthenticatedNonLoopbackBind("s3cret".into()))
            .involving(&[registry::HTTP_HOST])
            .missing(&[registry::HTTP_AUTH_TOKEN]);
        diagnostic.attach_sources(&HashMap::from([("http.host", env_source("DBMCP_HTTP_HOST"))]));

        let problem = diagnostic.problem();

        assert_eq!(problem.to_string(), diagnostic.to_string());
        assert_eq!(problem.value.as_deref(), Some("s3cret"));
        assert_eq!(problem.path.as_deref(), Some("http.host"));
        assert_eq!(problem.kind, ProblemKind::Invalid);
        assert_eq!(
            problem.value_free().to_string(),
            "http.host: refusing to bind non-loopback host '...' without authentication; \
             set DBMCP_HTTP_AUTH_TOKEN or http.auth_token in the config file (from DBMCP_HTTP_HOST)"
        );
    }

    #[test]
    fn every_quoted_value_is_in_its_own_field() {
        for error in [
            ConfigError::DuplicateListEntry("http.allowed_hosts", "s3cret".into()),
            ConfigError::UnauthenticatedNonLoopbackBind("s3cret".into()),
            ConfigError::InvalidAllowedOrigin("s3cret".into()),
        ] {
            let problem = error.problem();
            assert_eq!(problem.to_string(), error.to_string());
            assert_eq!(problem.value.as_deref(), Some("s3cret"), "{error}");
            let free = problem.value_free().to_string();
            assert!(free.contains("'...'") && !free.contains("s3cret"), "{free}");
        }
    }

    #[test]
    fn a_problem_names_the_entry_and_the_setting_its_message_starts_with() {
        let diagnostic = Diagnostic::new(ConfigError::FileNotFound("ssh.key")).entry("crm");
        let problem = diagnostic.problem();
        assert_eq!(problem.path.as_deref(), Some("sources.crm.ssh.key"));
        assert_eq!(problem.kind, ProblemKind::MissingFile);
        assert_eq!(problem.to_string(), "sources.crm.ssh.key: file not found");

        for error in [
            ConfigError::MissingSqliteDatabase,
            ConfigError::MaxQueryTimeoutBelowTimeout,
            ConfigError::HostOverridden,
            ConfigError::EmptyList("privacy.categories"),
            ConfigError::EmptyHttpAuthToken,
            ConfigError::InvalidAllowedOrigin("x".into()),
            ConfigError::PrivacyKeyTooShort,
            ConfigError::TelemetryEndpointUserinfo,
            ConfigError::InvalidTelemetryHeader,
            ConfigError::ReservedTelemetryAttribute,
            ConfigError::MissingSshHost,
            ConfigError::MissingSshUser,
            ConfigError::MissingSshAuth,
            ConfigError::SharedSshLocalPort("crm".into()),
            ConfigError::SshKeyPassphraseWithoutKey,
            ConfigError::MissingSshKnownHosts,
        ] {
            let path = error.problem().path.expect("a setting");
            assert!(error.to_string().starts_with(&path), "{error}: {path}");
        }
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
