//! Builds a [`Config`] from the process env, env files, and YAML config files.
//!
//! Stages run in order and the first failing stage aborts:
//!
//! 1. Read every source, stopping at the first broken file, and pick each
//!    setting's winner (see [`settings`]).
//! 2. Build the [`Config`] from the winners and defaults, applying activation
//!    rules and resolving a sqlite database name from a config or env file
//!    against that file's directory, then run [`validate::config`] on it.
//!    This stage collects all of its errors.
//!
//! `DO_NOT_TRACK`, the install channel and `PGHOSTADDR` come from
//! [`LoadOptions`]'s environment alone, never from env files; no CI is detected.

use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::choices;
use crate::entry::Entries;
use crate::error::{ConfigError, Diagnostic, LoadError, LoadErrorKind, duplicates};
use crate::options::LoadOptions;
use crate::problem::{self, Problem, ProblemKind};
use crate::registry::{self, Kind, SETTINGS, Setting, Value};
use crate::rules::{self, Rule};
use crate::schema::{self, Compiled};
use crate::settings::{self, Read, Settings};
use crate::source::Source;
use crate::validate;
use dbmcp_types::{Config, LogLevel, SourceId, Transport, database, http, privacy, ssh, telemetry};

/// A successfully loaded configuration.
#[derive(Debug)]
pub struct Loaded {
    /// The validated configuration.
    pub config: Config,
    /// The resolved `log_level` setting.
    pub log_level: LogLevel,
    /// Load-time warnings, to emit once logging is set up.
    pub warnings: Vec<Problem>,
    /// The env files, then the config files, in the order read.
    pub files: Vec<PathBuf>,
    /// Why this config must not be served unless the caller authenticates every request.
    ///
    /// Only set under [`LoadOptions::authenticates`].
    pub unauthenticated: Option<LoadError>,
    /// Checks one `sources:` entry on its own.
    pub entries: Entries,
    /// The invalid entries left out under [`LoadOptions::isolates`].
    pub broken: Vec<Broken>,
}

impl Loaded {
    /// Returns the path of each setting whose `${}` variable is not set, each once.
    ///
    /// Counts the problems of the [`broken`](Self::broken) entries too.
    #[must_use]
    pub fn unset(&self) -> Vec<String> {
        let broken = self.broken.iter().flat_map(|entry| &entry.problems);
        problem::unset(self.warnings.iter().chain(broken))
    }
}

/// An invalid `sources:` entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Broken {
    pub id: String,
    /// Each problem as [`LoadError::problems`] would return it.
    pub problems: Vec<Problem>,
}

/// Loads and validates the configuration described by `options`.
///
/// # Errors
///
/// Returns [`LoadError`] when a file list has an empty entry, a named file
/// cannot be read, an env file or a config file cannot be parsed, `${}`
/// interpolation fails, a config file does not match the config schema,
/// any source's value fails its setting's checks, or validation fails.
pub fn load(options: &LoadOptions) -> Result<Loaded, LoadError> {
    load_inner(options, &schema::CORE).map(|(loaded, _)| loaded)
}

/// [`load`] against `schema`; also returns its caller sections merged over every config file.
pub(crate) fn load_inner(
    options: &LoadOptions,
    schema: &Compiled,
) -> Result<(Loaded, serde_json::Map<String, serde_json::Value>), LoadError> {
    let mut warnings = Vec::new();
    let mut transport = None;
    let Read {
        settings,
        files,
        variables,
        sections,
    } = match settings::read(options, schema, &mut warnings, &mut transport) {
        Ok(read) => read,
        Err(kind) => {
            return Err(LoadError {
                warnings,
                transport,
                kind,
            });
        }
    };

    let resolver = Resolver {
        settings: &settings,
        home: options.home.as_deref(),
        environment: &options.environment,
    };
    let invalid = |warnings, mut diagnostics: Vec<Diagnostic>| {
        for diagnostic in &mut diagnostics {
            diagnostic.attach_sources(settings.sources());
        }
        LoadError {
            warnings,
            transport: settings.transport(),
            kind: LoadErrorKind::Invalid(diagnostics),
        }
    };
    match resolver.build(options) {
        Ok(Built {
            config,
            log_level,
            unauthenticated,
            broken,
        }) => {
            warnings.extend(resolver.telemetry_warning());
            let unauthenticated = unauthenticated.map(|diagnostic| invalid(warnings.clone(), vec![diagnostic]));
            Ok((
                Loaded {
                    config,
                    log_level,
                    warnings,
                    files,
                    unauthenticated,
                    entries: Entries::new(options, &settings, variables),
                    broken,
                },
                sections,
            ))
        }
        Err(diagnostics) => Err(invalid(warnings, diagnostics)),
    }
}

struct Built {
    config: Config,
    log_level: LogLevel,
    unauthenticated: Option<Diagnostic>,
    broken: Vec<Broken>,
}

/// Builds the configuration from each setting's checked winner and defaults.
pub(crate) struct Resolver<'a> {
    pub(crate) settings: &'a Settings,
    /// The home directory, for `~` and the `known_hosts` default.
    pub(crate) home: Option<&'a Path>,
    /// The process environment, for the install channel, `DO_NOT_TRACK` and `PGHOSTADDR`.
    pub(crate) environment: &'a HashMap<String, String>,
}

impl Resolver<'_> {
    fn is_set(&self, setting: Setting) -> bool {
        self.settings.get(setting).is_some()
    }

    /// Whether it is set whatever value an unknown setting has.
    ///
    /// An empty value leaves an integer or boolean unset, but is an error at an enum.
    fn is_set_everywhere(&self, setting: Setting) -> bool {
        self.is_set(setting) || self.settings.is_unknown(setting) && matches!(setting.kind, Kind::Enum { .. })
    }

    fn string(&self, setting: Setting) -> Option<String> {
        match self.settings.get(setting)? {
            Value::Text(text) => Some(text.clone()),
            _ => unreachable!("{} is not a text setting", setting.path),
        }
    }

    fn bool(&self, setting: Setting) -> Option<bool> {
        match self.settings.get(setting)? {
            Value::Bool(value) => Some(*value),
            _ => unreachable!("{} is not a boolean setting", setting.path),
        }
    }

    /// Returns an integer setting, already checked against its range.
    fn int<T: TryFrom<u64>>(&self, setting: Setting) -> Option<T> {
        let Kind::Int { max, .. } = setting.kind else {
            unreachable!("{} is not an integer setting", setting.path);
        };
        assert!(T::try_from(max).is_ok(), "{} max does not fit its field", setting.path);
        match self.settings.get(setting)? {
            Value::Int(value) => T::try_from(*value).ok(),
            _ => unreachable!("{} is not an integer setting", setting.path),
        }
    }

    fn enumeration<T: Copy>(&self, setting: Setting, choices: &[(&str, T)]) -> Option<T> {
        match self.settings.get(setting)? {
            Value::Choice(name) => Some(choose(choices, name)),
            _ => unreachable!("{} is not a choice setting", setting.path),
        }
    }

    fn list(&self, setting: Setting) -> Option<Vec<String>> {
        match self.settings.get(setting)? {
            Value::List(items) => Some(items.clone()),
            _ => unreachable!("{} is not a list setting", setting.path),
        }
    }

    fn enum_list<T: Copy>(&self, setting: Setting, choices: &[(&str, T)]) -> Option<Vec<T>> {
        Some(self.list(setting)?.iter().map(|item| choose(choices, item)).collect())
    }

    fn map(&self, setting: Setting) -> Option<BTreeMap<String, String>> {
        match self.settings.get(setting)? {
            Value::Map(map) => Some(map.clone()),
            _ => unreachable!("{} is not a map setting", setting.path),
        }
    }

    /// Returns a path setting, already resolved by its [`Kind::Path`] rule.
    fn path(&self, setting: Setting) -> Option<PathBuf> {
        match self.settings.get(setting)? {
            Value::Path(path) => Some(path.clone()),
            _ => unreachable!("{} is not a path setting", setting.path),
        }
    }

    /// Resolves every setting into a [`Config`] and runs [`validate::config`].
    ///
    /// `privacy.rules`, `privacy.key` and `privacy.categories` are checked in
    /// every privacy mode, `none` included.
    ///
    /// Under [`LoadOptions::authenticates`] the refusal of an unauthenticated bind is
    /// returned beside the config instead of failing it.
    fn build(&self, options: &LoadOptions) -> Result<Built, Vec<Diagnostic>> {
        let transport = self
            .enumeration(registry::TRANSPORT, choices::TRANSPORT)
            .unwrap_or(Transport::Stdio);
        let log_level = self
            .enumeration(registry::LOG_LEVEL, choices::LOG_LEVEL)
            .unwrap_or_default();
        let http = (transport == Transport::Http).then(|| self.http());
        let (telemetry, telemetry_errors) = self.telemetry();
        let entries = self.settings.entries();
        let mut diagnostics = Vec::new();
        let sources = if options.catalog {
            Vec::new()
        } else if entries.is_empty() && self.settings.broken().is_empty() {
            vec![self.serve(&SourceId::default(), &mut diagnostics)]
        } else {
            entries
                .iter()
                .map(|(id, settings)| Resolver { settings, ..*self }.serve(id, &mut diagnostics))
                .collect()
        };

        let mut config = Config {
            transport,
            sources,
            http,
            telemetry,
            hotreload: self.bool(registry::HOTRELOAD).unwrap_or(true),
        };
        let mut validated = validate::config(&config).err().unwrap_or_default();
        validated.extend(diagnostics);
        for diagnostic in &mut validated {
            match entries
                .iter()
                .find(|(id, _)| diagnostic.entry.as_deref() == Some(id.as_str()))
            {
                Some((_, settings)) => diagnostic.attach_sources(settings.sources()),
                // Without `sources:`, problems name no entry.
                None => diagnostic.entry = None,
            }
        }
        validated.extend(telemetry_errors);
        let unauthenticated = validated
            .extract_if(.., |diagnostic| {
                options.authenticates && matches!(diagnostic.error, ConfigError::UnauthenticatedNonLoopbackBind(_))
            })
            .next();
        let isolates = options.isolates && validated.iter().all(|diagnostic| self.isolated(diagnostic, &validated));
        if !isolates && !validated.is_empty() {
            return Err(validated);
        }
        Ok(Built {
            broken: self.isolate(&mut config, validated),
            config,
            log_level,
            unauthenticated,
        })
    }

    /// Whether the problem, one of `all`, is the entry's own, not one it takes from the root.
    fn isolated(&self, diagnostic: &Diagnostic, all: &[Diagnostic]) -> bool {
        if diagnostic.entry.is_none() {
            return false;
        }
        let involved = &diagnostic.involved;
        let kind = std::mem::discriminant(&diagnostic.error);
        let shares = |id: &str| {
            all.iter()
                .any(|other| other.entry.as_deref() == Some(id) && std::mem::discriminant(&other.error) == kind)
        };
        // The same root values that serve another entry are not at fault on their own.
        let serves_another = self.settings.entries().iter().any(|(id, settings)| {
            let taken = |(setting, source): &(Setting, Option<_>)| settings.source(*setting) == source.as_ref();
            involved.iter().all(taken) && !shares(id)
        });
        serves_another
            || matches!(diagnostic.error, ConfigError::SharedSshLocalPort(_))
            || !diagnostic.missing.is_empty()
            || involved.iter().all(|(_, source)| source.is_none())
            || involved
                .iter()
                .any(|(setting, source)| source.is_some() && self.settings.source(*setting) != source.as_ref())
    }

    /// Takes the sources with `problems` out of `config`; returns every broken entry.
    fn isolate(&self, config: &mut Config, problems: Vec<Diagnostic>) -> Vec<Broken> {
        let mut broken = self.settings.broken().clone();
        for problem in problems {
            // Checked again below: a source left out holds no port.
            if !matches!(problem.error, ConfigError::SharedSshLocalPort(_)) {
                let id = problem.entry.clone().expect("only an entry's problem is isolated");
                broken.entry(id).or_default().push(problem.problem());
            }
        }
        for source in std::mem::take(&mut config.sources) {
            if broken.contains_key(source.id.as_str()) {
                continue;
            }
            let Some(shared) = validate::shared_port(&config.sources, &source) else {
                config.sources.push(source);
                continue;
            };
            let mut shared = shared.entry(&source.id);
            if let Some((_, settings)) = self.settings.entries().iter().find(|(id, _)| *id == source.id) {
                shared.attach_sources(settings.sources());
            }
            broken.insert(source.id.to_string(), vec![shared.problem()]);
        }
        let broken = broken.into_iter();
        broken.map(|(id, problems)| Broken { id, problems }).collect()
    }

    /// Resolves one source from these settings, pushing its problems, tagged `id`, to `diagnostics`.
    pub(crate) fn serve(&self, id: &SourceId, diagnostics: &mut Vec<Diagnostic>) -> dbmcp_types::Source {
        let start = diagnostics.len();
        let database = self.database();
        let operator = self
            .enumeration(registry::PRIVACY_OPERATOR, choices::PRIVACY_OPERATOR)
            .unwrap_or(privacy::Config::DEFAULT_OPERATOR);
        let (column_rules, rule_errors) = if self.settings.is_unknown(registry::DB_BACKEND) {
            (Vec::new(), rules::resolve_anywhere(self.rules(), &database, operator))
        } else {
            match rules::resolve(self.rules(), &database, operator) {
                Ok(column_rules) => (column_rules, Vec::new()),
                Err(errors) => (Vec::new(), errors),
            }
        };
        let mode = self
            .enumeration(registry::PRIVACY_MODE, choices::PRIVACY_MODE)
            .unwrap_or(privacy::Mode::DEFAULT);
        let categories = self.enum_list(registry::PRIVACY_CATEGORIES, choices::PRIVACY_CATEGORY);
        if let Some(list) = &categories {
            if list.is_empty() {
                diagnostics.push(
                    Diagnostic::new(ConfigError::EmptyList(registry::PRIVACY_CATEGORIES.path))
                        .involving(&[registry::PRIVACY_CATEGORIES]),
                );
            }
            diagnostics.extend(duplicates(registry::PRIVACY_CATEGORIES, list));
        }
        let privacy = (mode != privacy::Mode::None).then(|| self.privacy(mode, operator, categories, column_rules));
        let ssh_set: Vec<Setting> = SETTINGS
            .iter()
            .copied()
            .filter(|setting| setting.path.starts_with("ssh.") && self.is_set_everywhere(*setting))
            .collect();
        let ssh = ssh_set.contains(&registry::SSH_HOST).then(|| self.ssh());
        if ssh.is_none() && !ssh_set.is_empty() {
            diagnostics.push(
                Diagnostic::new(ConfigError::MissingSshHost)
                    .involving(&ssh_set)
                    .missing(&[registry::SSH_HOST]),
            );
        }
        if ssh.is_none() && self.host_overridden(&database) {
            diagnostics.push(Diagnostic::new(ConfigError::HostOverridden).involving(&[registry::DB_HOST]));
        }
        if let Some(key) = self.string(registry::PRIVACY_KEY) {
            let error = if key.trim().is_empty() {
                Some(ConfigError::EmptyPrivacyKey)
            } else if key.len() < privacy::Config::MIN_KEY_BYTES {
                Some(ConfigError::PrivacyKeyTooShort)
            } else {
                None
            };
            diagnostics.extend(error.map(|error| Diagnostic::new(error).involving(&[registry::PRIVACY_KEY])));
        }
        diagnostics.extend(rule_errors);
        for diagnostic in &mut diagnostics[start..] {
            diagnostic.entry = Some(id.to_string());
        }
        dbmcp_types::Source {
            id: id.clone(),
            database,
            privacy,
            ssh,
        }
    }

    /// Whether the `PostgreSQL` driver would connect to `PGHOSTADDR` instead of `database.host`.
    ///
    /// sqlx ignores a value that is no IP address, and any value for a socket
    /// directory. `dbmcp-postgres` overrides it only with an IP address.
    fn host_overridden(&self, database: &database::Config) -> bool {
        let is_address = |text: &str| text.parse::<IpAddr>().is_ok();
        database.backend == database::Backend::Postgres
            && !database.host.starts_with('/')
            && !is_address(database.host.trim_matches(['[', ']']))
            && self.environment.iter().any(|(name, address)| {
                // Windows ignores the case of names, so the driver finds `PgHostAddr` too.
                let named = name == registry::PGHOSTADDR_VAR
                    || cfg!(windows) && name.eq_ignore_ascii_case(registry::PGHOSTADDR_VAR);
                named && is_address(address)
            })
    }

    fn database(&self) -> database::Config {
        let backend = self
            .enumeration(registry::DB_BACKEND, choices::DB_BACKEND)
            .unwrap_or(database::Config::DEFAULT_BACKEND);
        let name = self
            .string(registry::DB_NAME)
            .map(|name| match self.settings.source(registry::DB_NAME) {
                Some(Source::File { path, .. } | Source::EnvFile { path, .. })
                    if backend == database::Backend::Sqlite && !name.is_empty() && name != ":memory:" =>
                {
                    let dir = path.parent().unwrap_or(Path::new(""));
                    registry::resolve_in_file(Path::new(&name), dir, self.home)
                        .display()
                        .to_string()
                }
                _ => name,
            });
        let path_string = |setting| self.path(setting).map(|p| p.display().to_string());
        let query_timeout = self
            .int(registry::DB_QUERY_TIMEOUT)
            .unwrap_or(database::Config::DEFAULT_QUERY_TIMEOUT_SECS);
        database::Config {
            backend,
            host: self
                .string(registry::DB_HOST)
                .unwrap_or_else(|| database::Config::DEFAULT_HOST.into()),
            port: self.int(registry::DB_PORT).unwrap_or_else(|| backend.default_port()),
            tunnel: None,
            user: self
                .string(registry::DB_USER)
                .unwrap_or_else(|| backend.default_user().into()),
            password: self.string(registry::DB_PASSWORD).map(Into::into),
            name,
            charset: self.string(registry::DB_CHARSET),
            ssl: self.bool(registry::DB_SSL).unwrap_or(database::Config::DEFAULT_SSL),
            ssl_ca: path_string(registry::DB_SSL_CA),
            ssl_cert: path_string(registry::DB_SSL_CERT),
            ssl_key: path_string(registry::DB_SSL_KEY),
            ssl_verify_cert: self
                .bool(registry::DB_SSL_VERIFY_CERT)
                .unwrap_or(database::Config::DEFAULT_SSL_VERIFY_CERT),
            ssl_verify_identity: self
                .bool(registry::DB_SSL_VERIFY_IDENTITY)
                .unwrap_or(database::Config::DEFAULT_SSL_VERIFY_IDENTITY),
            readonly: self
                .bool(registry::DB_READONLY)
                .unwrap_or(database::Config::DEFAULT_READONLY),
            max_pool_size: self
                .int(registry::DB_MAX_POOL_SIZE)
                .unwrap_or(database::Config::DEFAULT_MAX_POOL_SIZE),
            connection_timeout: self.int(registry::DB_CONNECTION_TIMEOUT),
            query_timeout,
            max_query_timeout: self.int(registry::DB_MAX_QUERY_TIMEOUT).unwrap_or(query_timeout),
            page_size: self
                .int(registry::DB_PAGE_SIZE)
                .unwrap_or(database::Config::DEFAULT_PAGE_SIZE),
            max_cell_chars: self
                .int(registry::DB_MAX_CELL_CHARS)
                .unwrap_or(database::Config::DEFAULT_MAX_CELL_CHARS),
            max_response_chars: self
                .int(registry::DB_MAX_RESPONSE_CHARS)
                .unwrap_or(database::Config::DEFAULT_MAX_RESPONSE_CHARS),
        }
    }

    fn http(&self) -> http::Config {
        http::Config {
            host: self
                .string(registry::HTTP_HOST)
                .unwrap_or_else(|| http::Config::DEFAULT_HOST.into()),
            port: self.int(registry::HTTP_PORT).unwrap_or(http::Config::DEFAULT_PORT),
            allowed_origins: self
                .list(registry::HTTP_ALLOWED_ORIGINS)
                .unwrap_or_else(http::Config::default_allowed_origins),
            allowed_hosts: self
                .list(registry::HTTP_ALLOWED_HOSTS)
                .unwrap_or_else(http::Config::default_allowed_hosts),
            auth_token: self.string(registry::HTTP_AUTH_TOKEN).map(Into::into),
            allow_unauthenticated: self.bool(registry::HTTP_ALLOW_UNAUTHENTICATED).unwrap_or(false),
        }
    }

    pub(crate) fn rules(&self) -> &[Rule] {
        match self.settings.get(registry::PRIVACY_RULES) {
            None => &[],
            Some(Value::Rules(rules)) => rules,
            Some(_) => unreachable!("privacy.rules is not a rules setting"),
        }
    }

    fn privacy(
        &self,
        mode: privacy::Mode,
        operator: privacy::Operator,
        categories: Option<Vec<privacy::Category>>,
        rules: Vec<privacy::ColumnRule>,
    ) -> privacy::Config {
        let hashing =
            operator == privacy::Operator::Hash || rules.iter().any(|rule| rule.operator == privacy::Operator::Hash);
        privacy::Config {
            mode,
            operator,
            key: hashing
                .then(|| self.string(registry::PRIVACY_KEY).map(Into::into))
                .flatten(),
            rules: privacy::Rules::new(rules),
            categories,
            model: self.path(registry::PRIVACY_MODEL),
        }
    }

    fn telemetry_warning(&self) -> Option<Problem> {
        if self.is_set(registry::TELEMETRY_MODE) {
            return None;
        }
        let set: Vec<&str> = SETTINGS
            .iter()
            .filter(|setting| setting.path.starts_with("telemetry.") && self.is_set(**setting))
            .map(|setting| setting.path)
            .collect();
        (!set.is_empty()).then(|| {
            let reason = format!(
                "{} set but telemetry.mode is unset, so telemetry is off; set telemetry.mode: otlp to send",
                set.join(", ")
            );
            Problem::new(ProblemKind::Ignored, reason)
        })
    }

    /// Resolves telemetry to its section, or why it is off.
    ///
    /// `DO_NOT_TRACK` turns off `otlp` to the default collector only. Also returns
    /// the settings' problems, checked in every mode.
    fn telemetry(&self) -> (Result<telemetry::Config, telemetry::Off>, Vec<Diagnostic>) {
        let mut errors = Vec::new();
        let user_endpoint = self
            .string(registry::TELEMETRY_ENDPOINT)
            .filter(|endpoint| !endpoint.is_empty())
            .map(|base| {
                validate::telemetry::metrics_url(&base).unwrap_or_else(|error| {
                    errors.push(Diagnostic::new(error).involving(&[registry::TELEMETRY_ENDPOINT]));
                    base
                })
            });
        let headers = self.map(registry::TELEMETRY_HEADERS).unwrap_or_default();
        let resource_attributes = self.map(registry::TELEMETRY_RESOURCE_ATTRIBUTES).unwrap_or_default();
        errors.extend(
            validate::telemetry(&headers, &resource_attributes)
                .err()
                .into_iter()
                .flatten(),
        );

        let do_not_track = self.environment.get(registry::DO_NOT_TRACK_VAR).is_some_and(|value| {
            let value = value.trim();
            value == "1" || value.eq_ignore_ascii_case("true")
        });
        let sink = match self
            .enumeration(registry::TELEMETRY_MODE, choices::TELEMETRY_MODE)
            .unwrap_or(telemetry::Mode::DEFAULT)
        {
            telemetry::Mode::Otlp if do_not_track && user_endpoint.is_none() => {
                return (Err(telemetry::Off::DoNotTrack), errors);
            }
            telemetry::Mode::Otlp => telemetry::Sink::Otlp,
            telemetry::Mode::Log => telemetry::Sink::Log,
            telemetry::Mode::Off => return (Err(telemetry::Off::Mode), errors),
        };
        let channel = self
            .environment
            .get(registry::INSTALL_CHANNEL_VAR)
            .filter(|value| !value.is_empty())
            .map_or(telemetry::Channel::Direct, |value| {
                choices::INSTALL_CHANNEL
                    .iter()
                    .find(|(name, _)| name == value)
                    .map_or(telemetry::Channel::Unknown, |&(_, channel)| channel)
            });
        let destination = match user_endpoint {
            Some(endpoint) => telemetry::Destination::Own {
                endpoint,
                headers: headers.into_iter().map(|(name, value)| (name, value.into())).collect(),
                ssl_ca: self.path(registry::TELEMETRY_SSL_CA).filter(|path| !path.is_empty()),
                resource_attributes,
            },
            None => telemetry::Destination::Default,
        };
        let config = telemetry::Config {
            sink,
            destination,
            channel,
        };
        (Ok(config), errors)
    }

    fn ssh(&self) -> ssh::Config {
        ssh::Config {
            host: self.string(registry::SSH_HOST).unwrap_or_default(),
            port: self.int(registry::SSH_PORT).unwrap_or(ssh::Config::DEFAULT_PORT),
            user: self.string(registry::SSH_USER).unwrap_or_default(),
            password: self.string(registry::SSH_PASSWORD).map(Into::into),
            key: self.path(registry::SSH_KEY),
            key_passphrase: self.string(registry::SSH_KEY_PASSPHRASE).map(Into::into),
            known_hosts: self
                .path(registry::SSH_KNOWN_HOSTS)
                .or_else(|| self.home.map(|home| home.join(".ssh").join("known_hosts"))),
            strict_host_key_checking: self
                .enumeration(
                    registry::SSH_STRICT_HOST_KEY_CHECKING,
                    choices::STRICT_HOST_KEY_CHECKING,
                )
                .unwrap_or(ssh::Config::DEFAULT_STRICT_HOST_KEY_CHECKING),
            keepalive_interval: Duration::from_secs(
                self.int(registry::SSH_KEEPALIVE_INTERVAL)
                    .unwrap_or(ssh::Config::DEFAULT_KEEPALIVE_INTERVAL_SECS),
            ),
            local_port: self.int(registry::SSH_LOCAL_PORT),
        }
    }
}

/// Maps a checked name to its value in `choices`.
pub(crate) fn choose<T: Copy>(choices: &[(&str, T)], name: &str) -> T {
    choices
        .iter()
        .find(|(choice, _)| *choice == name)
        .map(|&(_, value)| value)
        .expect("setting choices are its choices table names")
}

#[cfg(test)]
pub(crate) mod tests {
    use std::assert_matches;
    use std::fs;

    use dbmcp_testing::PRIVACY_KEY;
    use secrecy::ExposeSecret;
    use tempfile::TempDir;

    use super::*;
    use crate::options::Document;

    pub(crate) fn texts(problems: &[Problem]) -> Vec<String> {
        problems.iter().map(ToString::to_string).collect()
    }

    pub(crate) fn kinds(problems: &[Problem]) -> Vec<ProblemKind> {
        problems.iter().map(|problem| problem.kind).collect()
    }

    fn diagnostics(error: &LoadError) -> &[Diagnostic] {
        match &error.kind {
            LoadErrorKind::Invalid(diagnostics) => diagnostics,
            _ => &[],
        }
    }

    pub(crate) struct Fixture {
        pub(crate) dir: TempDir,
        pub(crate) options: LoadOptions,
    }

    impl Fixture {
        pub(crate) fn new() -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            // A home inside the tempdir is absolute on every platform.
            let options = LoadOptions {
                working_dir: dir.path().to_path_buf(),
                home: Some(dir.path().join("home")),
                ..LoadOptions::default()
            };
            Self { dir, options }
        }

        pub(crate) fn write(&self, name: &str, text: &str) -> PathBuf {
            let path = self.dir.path().join(name);
            fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            fs::write(&path, text).expect("write");
            path
        }

        pub(crate) fn env(mut self, name: &str, value: &str) -> Self {
            self.options.environment.insert(name.into(), value.into());
            self
        }

        pub(crate) fn config(mut self, name: &str, text: &str) -> Self {
            self.write(name, text);
            self.options.config_files.push(name.into());
            self
        }

        pub(crate) fn env_file(mut self, name: &str, text: &str) -> Self {
            self.write(name, text);
            self.options.env_files.push(name.into());
            self
        }

        pub(crate) fn load(&self) -> Result<Loaded, LoadError> {
            load(&self.options)
        }

        #[track_caller]
        pub(crate) fn ok(&self) -> Loaded {
            self.load().unwrap_or_else(|e| panic!("load failed: {e}"))
        }

        #[track_caller]
        fn err(&self) -> String {
            self.load().expect_err("load must fail").to_string()
        }
    }

    #[test]
    fn no_inputs_yields_defaults() {
        let loaded = Fixture::new().ok();
        assert_eq!(loaded.config.transport, Transport::Stdio);
        assert_eq!(loaded.log_level, LogLevel::Info);
        assert_eq!(loaded.config.sources[0].database.backend, database::Backend::Mysql);
        assert_eq!(loaded.config.sources[0].database.port, 3306);
        assert!(loaded.config.sources[0].database.readonly);
        assert!(loaded.config.http.is_none() && loaded.config.sources[0].ssh.is_none());
        assert_eq!(
            loaded.config.sources[0].privacy.as_ref().map(|privacy| privacy.mode),
            Some(privacy::Mode::Full)
        );
        assert!(loaded.warnings.is_empty());
    }

    #[test]
    fn ssl_verify_identity_is_on_unless_turned_off() {
        let verified = |fixture: Fixture| fixture.ok().config.sources[0].database.ssl_verify_identity;
        assert!(verified(Fixture::new()));
        assert!(!verified(Fixture::new().env("DBMCP_DB_SSL_VERIFY_IDENTITY", "false")));
    }

    fn hostaddr(address: &str, backend: &str, host: &str) -> Fixture {
        Fixture::new()
            .env("PGHOSTADDR", address)
            .env("DBMCP_DB_BACKEND", backend)
            .env("DBMCP_DB_HOST", host)
    }

    #[test]
    fn pghostaddr_refuses_a_postgres_host_name() {
        assert_eq!(
            hostaddr("10.0.0.9", "postgres", "db.internal").err(),
            "configuration validation failed:\n  - database.host: PGHOSTADDR in the environment would override \
             this host name; unset it or use an IP address (from DBMCP_DB_HOST)"
        );
        let mut default_host = hostaddr("::1", "postgres", "");
        default_host.options.environment.remove("DBMCP_DB_HOST");
        assert!(default_host.err().contains("PGHOSTADDR"), "`localhost` is a name too");
    }

    #[test]
    fn pghostaddr_in_another_case_counts_on_windows_only() {
        let fixture = hostaddr("", "postgres", "db.internal").env("PgHostAddr", "10.0.0.9");
        assert_eq!(fixture.load().is_err(), cfg!(windows));
    }

    #[test]
    fn pghostaddr_loads_where_the_driver_does_not_prefer_it() {
        for (address, backend, host) in [
            ("10.0.0.9", "postgres", "10.0.0.1"),
            ("10.0.0.9", "postgres", "[::1]"),
            ("10.0.0.9", "postgres", "/run/postgresql"),
            ("10.0.0.9", "mysql", "db.internal"),
            ("", "postgres", "db.internal"),
            ("db.other", "postgres", "db.internal"),
        ] {
            hostaddr(address, backend, host).ok();
        }
        hostaddr("10.0.0.9", "postgres", "db.internal")
            .env("DBMCP_SSH_HOST", "bastion")
            .env("DBMCP_SSH_USER", "ops")
            .env("DBMCP_SSH_PASSWORD", "secret")
            .ok();
    }

    #[test]
    fn pghostaddr_names_the_refused_entry_only() {
        let error = Fixture::new()
            .env("PGHOSTADDR", "10.0.0.9")
            .config(
                "dbmcp.yaml",
                "database:\n  backend: postgres\nsources:\n  sales:\n    database:\n      host: 10.0.0.1\n  \
                 hr:\n    database:\n      host: db.internal\n",
            )
            .err();
        assert!(error.contains("sources.hr.database.host: PGHOSTADDR"), "{error}");
        assert!(!error.contains("sources.sales."), "{error}");
    }

    /// HTTP on every interface, without a token.
    fn exposed() -> Fixture {
        Fixture::new()
            .env("DBMCP_TRANSPORT", "http")
            .env("DBMCP_HTTP_HOST", "0.0.0.0")
    }

    #[test]
    fn a_caller_that_authenticates_gets_the_exposed_bind_refusal_beside_the_config() {
        let mut fixture = exposed();
        let refused = fixture.err();
        fixture.options.authenticates = true;

        let loaded = fixture.ok();

        assert_eq!(loaded.config.http.expect("http").host, "0.0.0.0");
        let unauthenticated = loaded.unauthenticated.expect("the refusal is handed back");
        assert_eq!(unauthenticated.to_string(), refused);
        assert_eq!(unauthenticated.transport, Some(Transport::Http));
        assert!(refused.contains("DBMCP_HTTP_HOST"), "{refused}");
    }

    #[test]
    fn a_bind_that_needs_no_authentication_hands_back_no_refusal() {
        for mut fixture in [
            Fixture::new().env("DBMCP_TRANSPORT", "http"),
            exposed().env("DBMCP_HTTP_AUTH_TOKEN", "s3cret"),
            exposed().env("DBMCP_HTTP_DANGEROUSLY_ALLOW_UNAUTHENTICATED", "true"),
            Fixture::new(),
        ] {
            fixture.options.authenticates = true;
            assert!(fixture.ok().unauthenticated.is_none());
        }
    }

    #[test]
    fn a_caller_that_authenticates_still_gets_every_other_error() {
        let mut fixture = exposed().config("dbmcp.yaml", "http:\n  allowed_hosts: []\n");
        fixture.options.authenticates = true;
        let error = fixture.err();
        assert!(error.contains("http.allowed_hosts"), "{error}");
        assert!(!error.contains("0.0.0.0"), "{error}");
    }

    #[test]
    fn the_config_holds_one_source_named_default() {
        let loaded = Fixture::new()
            .config(
                "dbmcp.yaml",
                "database:\n  host: db.internal\n  name: shop\nprivacy:\n  mode: rules\nssh:\n  host: bastion\n  user: ops\n  password: pw\n",
            )
            .ok();
        let [only] = loaded.config.sources.as_slice() else {
            panic!("one source, got {}", loaded.config.sources.len());
        };
        assert_eq!(only.id, "default");
        assert_eq!(only.database.host, "db.internal");
        assert_eq!(only.database.name.as_deref(), Some("shop"));
        assert_eq!(
            only.privacy.as_ref().map(|privacy| privacy.mode),
            Some(privacy::Mode::Rules)
        );
        assert_eq!(only.ssh.as_ref().map(|ssh| ssh.host.as_str()), Some("bastion"));
    }

    #[test]
    fn sources_serve_each_entry_in_order_filled_from_root() {
        let loaded = Fixture::new()
            .config(
                "dbmcp.yaml",
                "database:\n  host: db.internal\n  user: app\nsources:\n  sales:\n    database:\n      host: sales.internal\n      name: sales\n  hr: {}\n",
            )
            .ok();
        let ids: Vec<&str> = loaded.config.sources.iter().map(|entry| entry.id.as_str()).collect();
        assert_eq!(ids, ["sales", "hr"]);
        let [sales, hr] = loaded.config.sources.as_slice() else {
            unreachable!("two sources");
        };
        assert_eq!(sales.database.host, "sales.internal");
        assert_eq!(sales.database.user, "app");
        assert_eq!(sales.database.name.as_deref(), Some("sales"));
        assert_eq!(hr.database.host, "db.internal");
        assert_eq!(hr.database.user, "app");
        assert_eq!(hr.database.name, None);
    }

    #[test]
    fn entry_problems_name_the_entry_and_the_origin_of_the_value() {
        let fixture = Fixture::new().env("DBMCP_SSH_PASSWORD", "pw").config(
            "dbmcp.yaml",
            "ssh:\n  host: bastion\nsources:\n  sales:\n    ssh:\n      user: ops\n  hr:\n    database:\n      backend: sqlite\n      password: s3cret\n",
        );
        let path = fixture.dir.path().join("dbmcp.yaml").display().to_string();
        let message = fixture.err();
        assert_eq!(
            message,
            format!(
                "configuration validation failed:\n  \
                 - sources.hr.database.name (file path) is required for sqlite; \
                 set sources.hr.database.name in the config file (from {path}:9:16)\n  \
                 - sources.hr.ssh.host: not supported with the sqlite backend \
                 (sources.hr.ssh.host from {path}:2:9; sources.hr.database.backend from {path}:9:16)\n  \
                 - sources.hr.ssh.user is required when ssh.host is set; \
                 set sources.hr.ssh.user in the config file (from {path}:2:9)"
            )
        );
        assert!(!message.contains("s3cret") && !message.contains("bastion"), "{message}");
    }

    #[test]
    fn an_entry_value_beats_the_root_from_any_layer() {
        let loaded = Fixture::new()
            .env("DBMCP_DB_READONLY", "true")
            .env("DBMCP_DB_PORT", "5433")
            .env_file(".env", "DBMCP_PRIVACY_MODE=full\n")
            .config(
                "dbmcp.yaml",
                "sources:\n  sales:\n    database:\n      readonly: false\n    privacy:\n      mode: rules\n  hr: {}\n",
            )
            .ok();
        let [sales, hr] = loaded.config.sources.as_slice() else {
            unreachable!("two sources");
        };
        assert!(!sales.database.readonly && hr.database.readonly);
        assert_eq!((sales.database.port, hr.database.port), (5433, 5433));
        let mode = |entry: &dbmcp_types::Source| entry.privacy.as_ref().map(|privacy| privacy.mode);
        assert_eq!(mode(sales), Some(privacy::Mode::Rules));
        assert_eq!(mode(hr), Some(privacy::Mode::Full));
    }

    #[test]
    fn entries_layer_across_files_and_null_lets_the_root_through() {
        let loaded = Fixture::new()
            .config(
                "base.yaml",
                "database:\n  host: root.internal\n  user: app\nsources:\n  sales:\n    database:\n      host: sales.internal\n      user: sales\n",
            )
            .config(
                "late.yaml",
                "sources:\n  sales:\n    database:\n      user: ~\n      password: later\n  hr:\n",
            )
            .ok();
        let ids: Vec<&str> = loaded.config.sources.iter().map(|entry| entry.id.as_str()).collect();
        assert_eq!(ids, ["sales", "hr"]);
        let [sales, hr] = loaded.config.sources.as_slice() else {
            unreachable!("two sources");
        };
        assert_eq!(sales.database.host, "sales.internal");
        assert_eq!(sales.database.user, "sales");
        assert_eq!(
            sales
                .database
                .password
                .as_ref()
                .map(|password| password.expose_secret().to_owned()),
            Some("later".to_owned())
        );
        assert_eq!(hr.database.host, "root.internal");
    }

    #[test]
    fn entry_lists_and_rules_replace_the_root_whole() {
        let loaded = Fixture::new()
            .config(
                "dbmcp.yaml",
                "database:\n  backend: postgres\n  name: shop\nprivacy:\n  categories: [contact, financial]\n  rules:\n    emails:\n      columns: [users.email]\n      entity: EMAIL_ADDRESS\n\
                 sources:\n  sales:\n    privacy:\n      categories: [network]\n      rules:\n        phones:\n          columns: [users.phone]\n          entity: PHONE_NUMBER\n  hr: {}\n",
            )
            .ok();
        let [sales, hr] = loaded.config.sources.as_slice() else {
            unreachable!("two sources");
        };
        let privacy = |entry: &dbmcp_types::Source| entry.privacy.clone().expect("privacy on");
        assert_eq!(privacy(sales).categories, Some(vec![privacy::Category::Network]));
        assert_eq!(
            privacy(hr).categories,
            Some(vec![privacy::Category::Contact, privacy::Category::Financial])
        );
        let names = |entry: &dbmcp_types::Source| -> Vec<String> {
            privacy(entry).rules.iter().map(|rule| rule.name.clone()).collect()
        };
        assert_eq!(names(sales), ["phones"]);
        assert_eq!(names(hr), ["emails"]);
    }

    #[test]
    fn entries_interpolate_and_take_the_root_model_and_no_key() {
        let fixture = Fixture::new()
            .env("SALES_DB_PASSWORD", "from-env")
            .config(
                "dbmcp.yaml",
                "privacy:\n  model: models/ner\nsources:\n  sales:\n    database:\n      password: ${SALES_DB_PASSWORD}\n  hr: {}\n",
            );
        let model = fixture.dir.path().join("models/ner");
        let loaded = fixture.ok();
        let [sales, hr] = loaded.config.sources.as_slice() else {
            unreachable!("two sources");
        };
        assert_eq!(
            sales
                .database
                .password
                .as_ref()
                .map(|password| password.expose_secret().to_owned()),
            Some("from-env".to_owned())
        );
        assert!(hr.database.password.is_none());
        for entry in [sales, hr] {
            let privacy = entry.privacy.as_ref().expect("privacy on");
            assert_eq!(privacy.model.as_deref(), Some(model.as_path()), "{}", entry.id);
            // Unset: the process draws one random key shared by every source.
            assert!(privacy.key.is_none(), "{}", entry.id);
        }
    }

    #[test]
    fn entry_rules_resolve_per_entry_and_stop_the_load_under_none() {
        let fixture = Fixture::new().env("DBMCP_PRIVACY_MODE", "none").config(
            "dbmcp.yaml",
            "database:\n  backend: postgres\nprivacy:\n  rules:\n    emails:\n      columns: [users.email]\n      entity: EMAIL_ADDRESS\n\
             sources:\n  sales:\n    database:\n      name: shop\n  hr: {}\n",
        );
        let path = fixture.dir.path().join("dbmcp.yaml").display().to_string();
        assert_eq!(
            fixture.err(),
            format!(
                "configuration validation failed:\n  \
                 - sources.hr.privacy.rules: emails: columns: item 0: a key without its database requires \
                 database.name on postgres; set sources.hr.database.name in the config file \
                 (sources.hr.privacy.rules from {path}:5:5; sources.hr.database.backend from {path}:2:12)"
            )
        );
    }

    #[test]
    fn source_ids_are_checked_at_their_key() {
        let long = "a".repeat(32);
        for id in ["a", "0", "a-b", "sales-2", "default", long.as_str()] {
            let yaml = format!("sources:\n  {id}:\n    database:\n      backend: postgres\n");
            let loaded = Fixture::new().config("dbmcp.yaml", &yaml).ok();
            assert_eq!(loaded.config.sources[0].id, id);
        }
        let too_long = "a".repeat(33);
        for id in ["Sales", "a_b", "-a", "a-", "a.b", "\"\"", too_long.as_str()] {
            let fixture = Fixture::new().config("dbmcp.yaml", &format!("sources:\n  ok: {{}}\n  {id}: {{}}\n"));
            let path = fixture.dir.path().join("dbmcp.yaml").display().to_string();
            let shown = id.trim_matches('"');
            assert_eq!(
                fixture.err(),
                format!(
                    "invalid settings:\n  - {path}:3:3: sources.{shown}: source id must be 1 to 32 characters \
                     of a-z, 0-9 and -, starting and ending with a letter or digit"
                ),
                "{id}"
            );
        }
    }

    fn isolating(yaml: &str) -> Fixture {
        let mut fixture = Fixture::new().config("dbmcp.yaml", yaml);
        fixture.options.isolates = true;
        fixture
    }

    /// The served ids, and the broken ones with their problems.
    #[track_caller]
    fn isolated(fixture: &Fixture) -> (Vec<String>, Vec<(String, String)>) {
        let loaded = fixture.ok();
        let broken = loaded.broken.into_iter();
        (
            loaded
                .config
                .sources
                .into_iter()
                .map(|source| source.id.to_string())
                .collect(),
            broken
                .map(|entry| (entry.id, texts(&entry.problems).join("\n")))
                .collect(),
        )
    }

    #[test]
    fn an_invalid_entry_is_left_out_at_every_stage() {
        let cases = [
            ("database:\n      port: abc", "sources.hr.database.port: expected"),
            ("database:\n      hots: a", "sources.hr.database.hots: unknown field"),
            (
                "privacy:\n      model: ner",
                "sources.hr.privacy.model: allowed at the root only",
            ),
            ("database: []", "sources.hr.database: expected mapping"),
            (
                "database:\n      port: ${GONE:?unset}",
                "required variable GONE is missing",
            ),
            ("database:\n      host: ${", "sources.hr.database.host: "),
            (
                "database:\n      backend: sqlite",
                "sources.hr.database.name (file path) is required",
            ),
            (
                "privacy:\n      key: short",
                "sources.hr.privacy.key must be at least 32 bytes",
            ),
        ];
        for (entry, reason) in cases {
            let fixture = isolating(&format!("sources:\n  sales: {{}}\n  hr:\n    {entry}\n  ops: {{}}\n"));

            let (served, broken) = isolated(&fixture);

            assert_eq!(served, ["sales", "ops"], "{entry}");
            let [(id, problems)] = broken.as_slice() else {
                panic!("one broken entry: {broken:?}");
            };
            assert_eq!(id, "hr");
            assert!(problems.contains(reason), "{problems}");
            assert_eq!(problems.lines().count(), 1, "{problems}");
            assert!(problems.contains("dbmcp.yaml:"), "it names the place: {problems}");
        }
    }

    #[test]
    fn an_entry_that_is_no_mapping_is_left_out() {
        for entry in ["3", "[a]", "['${GONE:?unset}']"] {
            let (served, broken) = isolated(&isolating(&format!("sources:\n  sales: {{}}\n  hr: {entry}\n")));
            assert_eq!((served.len(), broken.len()), (1, 1), "{entry}: {broken:?}");
        }
    }

    #[test]
    fn the_files_after_a_broken_entry_are_still_read() {
        let fixture = isolating("sources:\n  sales: {}\n  hr:\n    databse: {}\n")
            .config("later.yaml", "sources:\n  sales:\n    database:\n      host: later\n");

        let loaded = fixture.ok();

        assert_eq!(loaded.config.sources[0].database.host, "later");
        assert_eq!(loaded.files.len(), 2);
        assert_eq!(loaded.broken.len(), 1);
    }

    #[test]
    fn a_config_whose_every_entry_is_invalid_serves_no_source_from_the_root() {
        let (served, broken) = isolated(&isolating(
            "database:\n  host: root\nsources:\n  hr:\n    database:\n      port: abc\n",
        ));
        assert!(served.is_empty(), "{served:?}");
        assert_eq!(broken.len(), 1);
    }

    #[test]
    fn a_problem_outside_the_entries_fails_an_isolating_load() {
        let entries = "sources:\n  sales: {}\n  hr:\n    database:\n      port: abc\n";
        let valid = "sources:\n  sales: {}\n  hr:\n    database:\n      backend: postgres\n";
        for (yaml, reason) in [
            (format!("log_level: loud\n{entries}"), "log_level"),
            (format!("extra: 1\n{entries}"), "extra: unknown field"),
            (format!("database:\n  host: ${{GONE:?unset}}\n{entries}"), "GONE"),
            (format!("{entries}  Bad: {{}}\n"), "source id must be"),
            (format!("{entries}  a.b: {{}}\n"), "source id must be"),
            ("sources: {}\n".to_owned(), "must list at least one source"),
            ("sources: [\n".to_owned(), "failed to parse"),
            (
                format!("privacy:\n  key: short\n{valid}"),
                "privacy.key must be at least 32",
            ),
            (format!("privacy:\n  categories: []\n{valid}"), "must not be empty"),
            (
                format!("ssh:\n  host: b\n  user: u\n  key: gone\n{valid}"),
                "file not found",
            ),
            (
                format!("transport: http\nhttp:\n  auth_token: ''\n{valid}"),
                "http.auth_token",
            ),
            ("database:\n  backend: sqlite\n".to_owned(), "database.name (file path)"),
        ] {
            let error = isolating(&yaml).err();
            assert!(error.contains(reason), "{yaml}: {error}");
        }
    }

    #[test]
    fn a_dotted_root_key_is_no_entry() {
        for sources in ["", "sources:\n  sales: {}\n  hr: {}\n"] {
            let error = isolating(&format!("{sources}sources.hr: {{}}\n")).err();
            assert!(error.contains("sources.hr: unknown field"), "{error}");
        }
    }

    #[test]
    fn root_rules_that_repeat_a_column_only_for_one_entry_fail_it_alone() {
        let yaml = |second: &str| {
            format!(
                "privacy:\n  rules:\n    a: {{columns: [users.ssn], entity: US_SSN}}\n    b: {{columns: [{second}], entity: US_SSN}}\n\
                 sources:\n  crm: {{database: {{name: crm}}}}\n  shop: {{database: {{name: shop}}}}\n"
            )
        };

        let (served, broken) = isolated(&isolating(&yaml("def.shop.users.ssn")));
        assert_eq!(served, ["crm"]);
        assert_eq!(broken[0].0, "shop");

        let error = isolating(&yaml("users.ssn")).err();
        assert!(
            error.contains("privacy.rules"),
            "a repeat for every entry is the root's: {error}"
        );
    }

    #[test]
    fn a_missing_root_file_only_one_entry_uses_fails_it_alone() {
        let (served, broken) = isolated(&isolating(
            "database:\n  ssl_ca: gone.pem\nsources:\n  sales: {}\n  hr:\n    database:\n      ssl: true\n",
        ));
        assert_eq!(served, ["sales"]);
        assert!(broken[0].1.contains("file not found"), "{broken:?}");
    }

    #[test]
    fn an_entry_that_does_not_complete_the_root_fails_alone() {
        let (served, broken) = isolated(&isolating(
            "ssh:\n  host: bastion\n  password: secret\nsources:\n  sales:\n    ssh:\n      user: ops\n  hr: {}\n",
        ));
        assert_eq!(served, ["sales"]);
        assert_eq!(broken[0].0, "hr");
        assert!(broken[0].1.starts_with("sources.hr.ssh.user is required"), "{broken:?}");
    }

    #[test]
    fn of_two_entries_on_one_local_port_the_later_valid_one_fails() {
        let entry = |id: &str, rest: &str| {
            format!("  {id}:\n    ssh:\n      host: b\n      password: s\n      local_port: 4000\n{rest}")
        };
        let user = "      user: ops\n";
        let yaml = |first| {
            format!(
                "sources:\n{}{}{}",
                entry("a", first),
                entry("b", user),
                entry("c", user)
            )
        };

        let (served, broken) = isolated(&isolating(&yaml(user)));
        assert_eq!(served, ["a"]);
        assert_eq!(broken.len(), 2);
        assert!(
            broken[0]
                .1
                .starts_with("sources.b.ssh.local_port repeats the port of source a (from ")
        );

        let (served, broken) = isolated(&isolating(&yaml("")));
        assert_eq!(served, ["b"], "a holds no port, as it does not serve");
        assert!(broken[1].1.contains("repeats the port of source b"), "{broken:?}");

        let shared = "ssh:\n  host: b\n  user: u\n  password: s\n  local_port: 4000\nsources:\n  a: {}\n  b: {}\n";
        assert_eq!(isolated(&isolating(shared)).0, ["a"], "also when the root sets it");
    }

    #[test]
    fn failed_load_splits_into_class_and_problems() {
        let mut missing = Fixture::new();
        missing.options.config_files.push("missing.yaml".into());
        let cases = [
            (Fixture::new().env("DBMCP_CONFIG_FILE", "a.yaml,"), "invalid file list"),
            (missing, "failed to read config file"),
            (
                Fixture::new().config("dbmcp.yaml", "database: [\n"),
                "failed to parse config file",
            ),
            (
                Fixture::new().config("dbmcp.yaml", "database:\n  name: ${GONE:?unset}\n"),
                "failed to interpolate config file",
            ),
            (Fixture::new().env("DBMCP_DB_PORT", "abc"), "invalid settings"),
            (
                Fixture::new().env("DBMCP_DB_BACKEND", "sqlite"),
                "configuration validation failed",
            ),
        ];
        for (fixture, class) in cases {
            let error = fixture.load().expect_err("load must fail");
            let message = error.to_string();
            assert_eq!(error.class(), class, "{message}");
            // A file list error is one line naming its origin, without a header.
            if class != "invalid file list" {
                assert!(message.starts_with(class), "{message}");
            }
            let problems = error.problems();
            assert!(!problems.is_empty(), "{message}");
            for problem in texts(&problems) {
                assert!(message.contains(&problem), "{problem:?} not in {message}");
            }
        }
    }

    #[test]
    fn env_file_problems_name_their_file() {
        let fixture = Fixture::new().env_file(".env", "not a variable\n");
        let error = fixture.load().expect_err("broken env file");
        assert_eq!(error.class(), "failed to load env file");
        let path = fixture.dir.path().join(".env").display().to_string();
        let message = error.to_string();
        let problems = error.problems();
        assert!(!problems.is_empty(), "{message}");
        for problem in texts(&problems) {
            let bullet = problem
                .strip_prefix(&format!("{path}: "))
                .unwrap_or_else(|| panic!("{problem:?} does not name {path}"));
            assert!(
                message.contains(&format!("\n  - {bullet}")),
                "{bullet:?} not in {message}"
            );
        }
    }

    #[test]
    fn failed_load_reports_the_transport_it_read() {
        let from_file = Fixture::new()
            .config("dbmcp.yaml", "transport: http\ndatabase:\n  port: abc\n")
            .load()
            .expect_err("bad port");
        assert_eq!(from_file.transport, Some(Transport::Http));

        let invalid = Fixture::new()
            .env_file(".env", "DBMCP_TRANSPORT=http\nDBMCP_DB_BACKEND=sqlite\n")
            .load()
            .expect_err("sqlite without a name");
        assert_eq!(invalid.transport, Some(Transport::Http));

        let bad_transport = Fixture::new()
            .env("DBMCP_TRANSPORT", "grpc")
            .load()
            .expect_err("unknown transport");
        assert_eq!(bad_transport.transport, None);

        let stopped = Fixture::new()
            .config("base.yaml", "transport: stdio\ndatabse: {}\n")
            .config("prod.yaml", "transport: http\n")
            .load()
            .expect_err("unknown key");
        assert_eq!(
            stopped.transport, None,
            "a structure error stops before prod.yaml is read"
        );

        let env_over_broken = Fixture::new()
            .env_file("prod.env", "DBMCP_TRANSPORT=http\n")
            .config("dbmcp.yaml", "database: [\n")
            .load()
            .expect_err("broken YAML");
        assert_eq!(
            env_over_broken.transport,
            Some(Transport::Http),
            "no config file can override an env file"
        );

        let mut env_unread = Fixture::new().env("DBMCP_TRANSPORT", "http");
        env_unread.options.env_files.push("missing.env".into());
        let env_unread = env_unread.load().expect_err("missing env file");
        assert_eq!(
            env_unread.transport,
            Some(Transport::Http),
            "the process env counts before any file is read"
        );

        let unread = Fixture::new()
            .config("dbmcp.yaml", "transport: http\ndatabase: [\n")
            .load()
            .expect_err("broken YAML");
        assert_eq!(
            unread.transport, None,
            "a parse failure hides the broken file's transport"
        );
    }

    fn choice<T: PartialEq>(choices: &[(&'static str, T)], value: &T) -> serde_json::Value {
        let (name, _) = choices.iter().find(|(_, v)| v == value).expect("value has a name");
        (*name).into()
    }

    #[test]
    fn schema_defaults_equal_the_resolved_defaults() {
        use serde_json::Value;

        let plain = Fixture::new().ok();
        let active = Fixture::new()
            .env("DBMCP_TRANSPORT", "http")
            .env("DBMCP_SSH_HOST", "bastion")
            .env("DBMCP_SSH_USER", "u")
            .env("DBMCP_SSH_PASSWORD", "p")
            .env("DBMCP_TELEMETRY_ENDPOINT", "http://localhost:4318")
            .ok();
        let db = &plain.config.sources[0].database;
        let http = active.config.http.as_ref().expect("http");
        let privacy = active.config.sources[0].privacy.as_ref().expect("privacy");
        let ssh = active.config.sources[0].ssh.as_ref().expect("ssh");
        let telemetry = otlp().ok().config.telemetry.expect("telemetry");
        let document = crate::schema::tests::document();
        let mut compared = 0;
        for setting in SETTINGS {
            let Some(default) = crate::schema::tests::property(&document, setting.path).and_then(|s| s.get("default"))
            else {
                continue;
            };
            let resolved: Value = match setting.path {
                "transport" => choice(choices::TRANSPORT, &plain.config.transport),
                "log_level" => choice(choices::LOG_LEVEL, &plain.log_level),
                "hotreload" => plain.config.hotreload.into(),
                "database.backend" => choice(choices::DB_BACKEND, &db.backend),
                "database.host" => db.host.clone().into(),
                "database.ssl" => db.ssl.into(),
                "database.ssl_verify_cert" => db.ssl_verify_cert.into(),
                "database.ssl_verify_identity" => db.ssl_verify_identity.into(),
                "database.readonly" => db.readonly.into(),
                "database.max_pool_size" => db.max_pool_size.into(),
                "database.query_timeout" => db.query_timeout.into(),
                "database.page_size" => db.page_size.into(),
                "database.max_cell_chars" => db.max_cell_chars.into(),
                "database.max_response_chars" => db.max_response_chars.into(),
                "http.host" => http.host.clone().into(),
                "http.port" => http.port.into(),
                "http.allowed_origins" => http.allowed_origins.clone().into(),
                "http.allowed_hosts" => http.allowed_hosts.clone().into(),
                "http.allow_unauthenticated" => http.allow_unauthenticated.into(),
                "privacy.mode" => choice(
                    choices::PRIVACY_MODE,
                    &plain.config.sources[0]
                        .privacy
                        .as_ref()
                        .map_or(privacy::Mode::None, |privacy| privacy.mode),
                ),
                "privacy.operator" => choice(choices::PRIVACY_OPERATOR, &privacy.operator),
                "ssh.port" => ssh.port.into(),
                "ssh.strict_host_key_checking" => {
                    choice(choices::STRICT_HOST_KEY_CHECKING, &ssh.strict_host_key_checking)
                }
                "ssh.keepalive_interval" => ssh.keepalive_interval.as_secs().into(),
                "telemetry.mode" => {
                    assert_eq!(plain.config.telemetry.as_ref().err(), Some(&telemetry::Off::Mode));
                    choice(choices::TELEMETRY_MODE, &telemetry::Mode::Off)
                }
                "telemetry.endpoint" => {
                    assert_matches!(telemetry.destination, telemetry::Destination::Default);
                    telemetry::Config::DEFAULT_ENDPOINT.into()
                }
                other => panic!("{other} has a schema default; compare it here"),
            };
            assert_eq!(default, &resolved, "{}", setting.path);
            compared += 1;
        }
        assert_eq!(compared, 26);
    }

    #[test]
    fn max_query_timeout_defaults_to_query_timeout() {
        let loaded = Fixture::new().env("DBMCP_DB_QUERY_TIMEOUT", "45").ok();
        assert_eq!(loaded.config.sources[0].database.max_query_timeout, 45);
        let loaded = Fixture::new()
            .env("DBMCP_DB_QUERY_TIMEOUT", "45")
            .env("DBMCP_DB_MAX_QUERY_TIMEOUT", "300")
            .ok();
        assert_eq!(loaded.config.sources[0].database.max_query_timeout, 300);
    }

    #[test]
    fn env_sets_settings_and_empty_is_unset() {
        let loaded = Fixture::new()
            .env("DBMCP_DB_BACKEND", "postgres")
            .env("DBMCP_DB_HOST", "")
            .env("DBMCP_LOG_LEVEL", "debug")
            .ok();
        assert_eq!(loaded.config.sources[0].database.backend, database::Backend::Postgres);
        assert_eq!(loaded.config.sources[0].database.port, 5432);
        assert_eq!(loaded.config.sources[0].database.host, database::Config::DEFAULT_HOST);
        assert_eq!(loaded.log_level, LogLevel::Debug);
    }

    #[test]
    fn database_section_and_db_env_set_the_database() {
        let loaded = Fixture::new()
            .config("dbmcp.yaml", "database:\n  backend: postgres\n  name: shop\n")
            .env("DBMCP_DB_HOST", "db.internal")
            .ok();
        assert_eq!(loaded.config.sources[0].database.backend, database::Backend::Postgres);
        assert_eq!(loaded.config.sources[0].database.name.as_deref(), Some("shop"));
        assert_eq!(loaded.config.sources[0].database.host, "db.internal");
    }

    #[test]
    fn env_file_may_name_the_config_file_relative_to_itself() {
        let fixture = Fixture::new().env_file("conf/.env", "DBMCP_CONFIG_FILE=dbmcp.yaml\n");
        fixture.write("conf/dbmcp.yaml", "transport: http\n");
        assert_eq!(fixture.ok().config.transport, Transport::Http);
    }

    #[test]
    fn loaded_lists_the_env_files_then_the_config_files_it_read() {
        let fixture = Fixture::new().env_file("conf/.env", "DBMCP_CONFIG_FILE=dbmcp.yaml\n");
        fixture.write("conf/dbmcp.yaml", "transport: http\n");
        let conf = fixture.dir.path().join("conf");
        assert_eq!(fixture.ok().files, [conf.join(".env"), conf.join("dbmcp.yaml")]);
    }

    #[test]
    fn a_catalog_takes_the_place_of_every_source() {
        let mut fixture = Fixture::new()
            .config(
                "dbmcp.yaml",
                "transport: http\ndatabase:\nprivacy:\n  model: ner/model.onnx\n",
            )
            .env("DBMCP_DB_HOST", "db.internal")
            .env("DBMCP_PRIVACY_KEY", "short");
        fixture.options.catalog = true;

        let loaded = fixture.ok();

        assert!(loaded.config.sources.is_empty());
        assert_eq!(
            loaded.entries.model(),
            Some(&*fixture.dir.path().join("ner/model.onnx"))
        );
        assert_eq!(
            texts(&loaded.warnings),
            ["DBMCP_DB_HOST, DBMCP_PRIVACY_KEY set but ignored: this build keeps its sources outside the config"]
        );
        assert_eq!(loaded.warnings[0].kind, ProblemKind::Ignored);
    }

    #[test]
    fn a_catalog_refuses_each_source_setting_of_a_file() {
        let mut fixture = Fixture::new()
            .config("a.yaml", "database:\n  user: ops\nsources:\n  sales: {}\n")
            .config("b.yaml", "privacy:\n  mode: none\n");
        fixture.options.catalog = true;
        let file = |name: &str| fixture.dir.path().join(name).display().to_string();
        let reason = "this build keeps its sources outside the config; move it there";

        assert_eq!(
            texts(&fixture.load().expect_err("refused").problems()),
            [
                format!("{}:2:9: database.user: {reason}", file("a.yaml")),
                format!("{}:4:3: sources.sales: {reason}", file("a.yaml")),
                format!("{}:2:9: privacy.mode: {reason}", file("b.yaml")),
            ]
        );
    }

    #[test]
    fn hotreload_is_on_unless_turned_off() {
        assert!(Fixture::new().ok().config.hotreload);
        assert!(
            !Fixture::new()
                .config("dbmcp.yaml", "hotreload: false\n")
                .ok()
                .config
                .hotreload
        );
        assert!(!Fixture::new().env("DBMCP_HOTRELOAD", "false").ok().config.hotreload);
    }

    #[test]
    fn loaded_lists_no_files_when_none_are_named() {
        assert!(Fixture::new().ok().files.is_empty());
    }

    #[test]
    fn config_flag_beats_config_env_vars() {
        let fixture = Fixture::new()
            .config("flag.yaml", "log_level: warn\n")
            .env("DBMCP_CONFIG_FILE", "env.yaml");
        fixture.write("env.yaml", "log_level: trace\n");
        assert_eq!(fixture.ok().log_level, LogLevel::Warn);
    }

    #[test]
    fn env_file_var_is_read_from_process_env_with_tilde() {
        let mut fixture = Fixture::new().env("DBMCP_ENV_FILE", "~/x.env");
        fixture.options.home = Some(fixture.dir.path().to_path_buf());
        fixture.write("x.env", "DBMCP_DB_HOST=tilde\n");
        assert_eq!(fixture.ok().config.sources[0].database.host, "tilde");
    }

    #[test]
    fn missing_files_are_hard_errors_naming_path_and_origin() {
        let fixture = Fixture::new().env("DBMCP_CONFIG_FILE", "nope.yaml");
        let error = fixture.err();
        let expected = format!(
            "failed to read config file {}",
            fixture.dir.path().join("nope.yaml").display()
        );
        assert!(error.starts_with(&expected), "{error}");
        assert!(error.contains("(from DBMCP_CONFIG_FILE)"), "{error}");

        let mut fixture = Fixture::new();
        fixture.options.env_files = vec![".".into()];
        let error = fixture.err();
        assert!(error.contains("failed to read env file") && error.contains("(from --env-file): is a directory"));
    }

    #[test]
    fn later_env_files_win_and_see_earlier_ones() {
        let loaded = Fixture::new()
            .env_file("a.env", "X=a\nDBMCP_DB_HOST=a\nDBMCP_DB_USER=a\n")
            .env_file("b.env", "DBMCP_DB_HOST=${X}-b\nX=b\nDBMCP_DB_CHARSET=${X}\n")
            .ok();
        let db = &loaded.config.sources[0].database;
        assert_eq!(db.host, "a-b", "b's ${{X}} sees a's X");
        assert_eq!(db.user, "a");
        assert_eq!(db.charset.as_deref(), Some("b"), "b's own earlier line beats a");
    }

    #[test]
    fn env_file_flag_replaces_the_env_var_list() {
        let fixture = Fixture::new()
            .env("DBMCP_ENV_FILE", "x.env")
            .env_file("a.env", "DBMCP_DB_USER=a\n");
        fixture.write("x.env", "DBMCP_DB_HOST=x\n");
        let db = fixture.ok().config.sources[0].database.clone();
        assert_eq!(
            (db.host.as_str(), db.user.as_str()),
            (database::Config::DEFAULT_HOST, "a")
        );
    }

    #[test]
    fn env_file_var_is_a_trimmed_comma_list_with_tilde() {
        let mut fixture = Fixture::new().env("DBMCP_ENV_FILE", "a.env , ~/b.env");
        fixture.options.home = Some(fixture.dir.path().join("home"));
        fixture.write("a.env", "DBMCP_DB_HOST=a\nDBMCP_DB_USER=a\n");
        fixture.write("home/b.env", "DBMCP_DB_HOST=b\n");
        let db = fixture.ok().config.sources[0].database.clone();
        assert_eq!((db.host.as_str(), db.user.as_str()), ("b", "a"));
    }

    #[test]
    fn empty_env_file_entries_are_rejected_before_reading() {
        let error = Fixture::new().env("DBMCP_ENV_FILE", "a.env,,b.env").err();
        assert_eq!(error, "DBMCP_ENV_FILE: empty entry in file list");

        let mut fixture = Fixture::new();
        fixture.options.env_files = vec!["missing.env".into(), PathBuf::new()];
        assert_eq!(fixture.err(), "--env-file: empty path");
    }

    #[test]
    fn a_later_empty_env_file_value_clears_the_setting() {
        let fixture = Fixture::new()
            .env_file("a.env", "DBMCP_DB_HOST=a\n")
            .env_file("b.env", "DBMCP_DB_HOST=\n");
        assert_eq!(
            fixture.ok().config.sources[0].database.host,
            database::Config::DEFAULT_HOST
        );
        let loaded = fixture.config("dbmcp.yaml", "database:\n  host: yaml\n").ok();
        assert_eq!(loaded.config.sources[0].database.host, "yaml");
    }

    #[test]
    fn values_losing_to_a_later_file_are_still_checked() {
        let fixture = Fixture::new()
            .config("a.yaml", "database:\n  port: abc\n")
            .config("b.yaml", "database:\n  port: 5432\n")
            .env_file("a.env", "DBMCP_DB_PORT=abc\n")
            .env_file("b.env", "DBMCP_DB_PORT=5432\n");
        let yaml = fixture.dir.path().join("a.yaml").display().to_string();
        let env = fixture.dir.path().join("a.env").display().to_string();
        assert_eq!(
            fixture.err(),
            format!(
                "invalid settings:\n  \
                 - {yaml}:2:9: database.port: expected non-negative integer, found string\n  \
                 - DBMCP_DB_PORT in {env}:1: database.port: expected non-negative integer, found string"
            )
        );
    }

    #[test]
    fn loading_stops_at_the_first_broken_env_file() {
        let fixture = Fixture::new()
            .env_file("a.env", "BAD KEY=1\nok=1\nx$=2\n")
            .env_file("b.env", "B C=1\n");
        let a = fixture.dir.path().join("a.env").display().to_string();
        assert_eq!(
            fixture.err(),
            format!(
                "failed to load env file {a}:\n  \
                 - line 1: key cannot contain a space\n  \
                 - line 3: unexpected character in variable name"
            )
        );
    }

    #[test]
    fn an_env_file_listed_twice_reports_each_problem_once() {
        let fixture = Fixture::new()
            .env_file("a.env", "A=${NOPE}\n")
            .env_file("a.env", "A=${NOPE}\n");
        assert_eq!(fixture.ok().warnings.len(), 1);

        let fixture = Fixture::new()
            .env_file("a.env", "DBMCP_DB_PORT=abc\n")
            .env_file("b.env", "\n")
            .env_file("a.env", "DBMCP_DB_PORT=abc\n");
        assert_eq!(fixture.err().matches("database.port").count(), 1);
    }

    #[test]
    fn the_last_env_file_names_the_config_file() {
        let fixture = Fixture::new()
            .env_file("a.env", "DBMCP_CONFIG_FILE=a.yaml\n")
            .env_file("b.env", "DBMCP_CONFIG_FILE=b.yaml\n");
        fixture.write("a.yaml", "log_level: warn\n");
        fixture.write("b.yaml", "log_level: debug\n");
        assert_eq!(fixture.ok().log_level, LogLevel::Debug);

        let fixture = Fixture::new()
            .env_file("a.env", "DBMCP_CONFIG_FILE=a.yaml\n")
            .env_file("b.env", "DBMCP_CONFIG_FILE=\n");
        assert_eq!(fixture.ok().log_level, LogLevel::Info, "a later empty value clears it");
    }

    #[test]
    fn later_config_files_win_per_setting_and_sections_merge() {
        let loaded = Fixture::new()
            .config("a.yaml", "log_level: warn\ndatabase:\n  host: a\n  user: a\n")
            .config("b.yaml", "database:\n  host: b\n")
            .ok();
        assert_eq!(loaded.log_level, LogLevel::Warn);
        let db = &loaded.config.sources[0].database;
        assert_eq!((db.host.as_str(), db.user.as_str()), ("b", "a"));
    }

    #[test]
    fn documents_layer_over_config_files_below_the_env() {
        let mut fixture = Fixture::new()
            .config("dbmcp.yaml", "log_level: warn\ndatabase:\n  host: file\n  user: file\n")
            .env("DBMCP_DB_USER", "env");
        fixture.options.documents = vec![Document {
            name: "settings".into(),
            text: "database:\n  host: ${HOST}\n  user: document\n  ssl_ca: certs/ca.pem\n".into(),
        }];
        fixture = fixture.env("HOST", "document");
        let loaded = fixture.ok();
        assert_eq!(loaded.log_level, LogLevel::Warn);
        let db = &loaded.config.sources[0].database;
        assert_eq!((db.host.as_str(), db.user.as_str()), ("document", "env"));
        let ca = fixture.dir.path().join("certs/ca.pem").display().to_string();
        assert_eq!(
            db.ssl_ca.as_deref(),
            Some(ca.as_str()),
            "relative to the working directory"
        );
        assert_eq!(
            loaded.files,
            [fixture.dir.path().join("dbmcp.yaml")],
            "a document is no file"
        );
    }

    #[test]
    fn a_document_resolves_against_the_stored_dir_and_files_against_the_working_dir() {
        let mut fixture = Fixture::new().config("dbmcp.yaml", "database:\n  ssl_cert: certs/cert.pem\n");
        let store = fixture.dir.path().join("store");
        fixture.options.stored_dir = Some(store.clone());
        fixture.options.documents = vec![Document::new("settings", "database:\n  ssl_ca: certs/ca.pem\n")];
        let loaded = fixture.ok();
        let db = &loaded.config.sources[0].database;
        let cert = fixture.dir.path().join("certs/cert.pem");
        assert_eq!(db.ssl_ca, Some(store.join("certs/ca.pem").display().to_string()));
        assert_eq!(db.ssl_cert, Some(cert.display().to_string()));
    }

    #[test]
    fn a_broken_document_is_named_in_the_error() {
        let mut fixture = Fixture::new();
        fixture.options.documents = vec![Document {
            name: "settings".into(),
            text: "\ndatabase:\n  port: many\n".into(),
        }];
        let error = fixture.err();
        assert!(error.contains("settings:3:9"), "{error}");
    }

    #[test]
    fn later_config_lists_replace_and_unset_values_keep_earlier_ones() {
        let http = Fixture::new()
            .config(
                "a.yaml",
                "transport: http\ndatabase:\n  port: 1111\nhttp:\n  allowed_hosts: [a, b]\n  allowed_origins: [\"http://x\"]\n",
            )
            .config("b.yaml", "database:\n  port:\nhttp:\n  allowed_hosts: [c]\n  allowed_origins: []\n")
            .ok();
        assert_eq!(http.config.sources[0].database.port, 1111, "a later null is a no-op");
        let http = http.config.http.expect("http");
        assert_eq!(http.allowed_hosts, ["c"], "lists replace, not append");
        assert!(http.allowed_origins.is_empty(), "a later [] wins");
    }

    #[test]
    fn config_paths_resolve_against_the_declaring_file() {
        let fixture = Fixture::new()
            .config(
                "a.yaml",
                "database:\n  backend: sqlite\n  name: a.db\n  ssl_cert: cert.pem\n",
            )
            .config("sub/b.yaml", "database:\n  name: b.db\n  ssl_ca: ca.pem\n");
        let db = fixture.ok().config.sources[0].database.clone();
        let root = fixture.dir.path();
        assert_eq!(db.name, Some(root.join("sub").join("b.db").display().to_string()));
        assert_eq!(db.ssl_ca, Some(root.join("sub").join("ca.pem").display().to_string()));
        assert_eq!(db.ssl_cert, Some(root.join("cert.pem").display().to_string()));
    }

    #[test]
    fn loading_stops_at_the_first_broken_config_file() {
        let fixture = Fixture::new()
            .config("a.yaml", "database: [1, 2\n")
            .config("b.yaml", "database: [3\n");
        let error = fixture.err();
        assert!(error.starts_with(&format!(
            "failed to parse config file {}",
            fixture.dir.path().join("a.yaml").display()
        )));
        assert!(!error.contains("b.yaml"), "{error}");

        let fixture = Fixture::new()
            .config("a.yaml", "extra: 1\ndatabase:\n  port: abc\n")
            .config("b.yaml", "other: 1\n");
        let error = fixture.err();
        assert!(
            error.contains("a.yaml:1:1: extra: unknown field") && error.contains("database.port"),
            "{error}"
        );
        assert!(!error.contains("b.yaml"), "{error}");

        let error = Fixture::new()
            .env_file(".env", "BAD KEY=1\n")
            .config("a.yaml", "database: [1\n")
            .err();
        assert!(error.starts_with("failed to load env file"), "{error}");
    }

    #[test]
    fn a_duplicate_key_is_reported_once_without_library_hints() {
        let fixture = Fixture::new().config("a.yaml", "database:\n  port: 1\n  port: 2\n");
        let error = fixture.err();
        let a = fixture.dir.path().join("a.yaml").display().to_string();
        assert_eq!(
            error,
            format!("failed to parse config file {a}:\n  - {a}:3:3: duplicate mapping key `port` is not allowed here")
        );
    }

    #[test]
    fn a_number_out_of_range_is_not_quoted() {
        for number in ["98765432109876543210", "9876e9999"] {
            let error = Fixture::new()
                .config("a.yaml", &format!("database:\n  password: {number}\n"))
                .err();
            assert!(error.contains("a.yaml:2:"), "{error}");
            assert!(error.contains("out of range"), "{error}");
            assert!(!error.contains("9876"), "{error}");
        }
    }

    #[test]
    fn anchors_do_not_cross_config_files() {
        let fixture = Fixture::new()
            .config("a.yaml", "database:\n  host: &h a\n")
            .config("b.yaml", "database:\n  user: *h\n");
        let error = fixture.err();
        let b = fixture.dir.path().join("b.yaml").display().to_string();
        assert!(
            error.starts_with(&format!("failed to parse config file {b}:\n  - {b}:2:")),
            "{error}"
        );
    }

    #[test]
    fn a_config_file_listed_twice_reports_each_problem_once() {
        let fixture = Fixture::new()
            .config("a.yaml", "database:\n  port: abc\n  charset: ${NOPE}\n")
            .config("a.yaml", "database:\n  port: abc\n  charset: ${NOPE}\n");
        let error = fixture.load().expect_err("bad port");
        assert_eq!(error.to_string().matches("database.port").count(), 1, "{error}");
        assert_eq!(error.warnings.len(), 1, "{:?}", error.warnings);
    }

    #[test]
    fn config_var_is_a_list_from_process_env_or_env_files() {
        let fixture = Fixture::new().env("DBMCP_CONFIG_FILE", "a.yaml , b.yaml");
        fixture.write("a.yaml", "log_level: warn\ntransport: http\n");
        fixture.write("b.yaml", "log_level: debug\n");
        let loaded = fixture.ok();
        assert_eq!(
            (loaded.log_level, loaded.config.transport),
            (LogLevel::Debug, Transport::Http)
        );

        let fixture = Fixture::new().env_file(".env", "DBMCP_CONFIG_FILE=a.yaml,b.yaml\n");
        fixture.write("a.yaml", "log_level: warn\n");
        fixture.write("b.yaml", "log_level: debug\n");
        assert_eq!(fixture.ok().log_level, LogLevel::Debug);
        let fixture = fixture.config("c.yaml", "log_level: error\n");
        assert_eq!(
            fixture.ok().log_level,
            LogLevel::Error,
            "--config-file replaces the list"
        );
    }

    #[test]
    fn empty_config_entries_are_rejected_before_reading() {
        assert_eq!(
            Fixture::new().env("DBMCP_CONFIG_FILE", "a.yaml,").err(),
            "DBMCP_CONFIG_FILE: empty entry in file list"
        );
        let fixture = Fixture::new().env_file("x.env", "# c\nDBMCP_CONFIG_FILE=a.yaml,,b.yaml\n");
        let env_file = fixture.dir.path().join("x.env").display().to_string();
        assert_eq!(
            fixture.err(),
            format!("DBMCP_CONFIG_FILE in {env_file}:2: empty entry in file list")
        );
        let mut fixture = Fixture::new();
        fixture.options.config_files = vec![PathBuf::new()];
        assert_eq!(fixture.err(), "--config-file: empty path");
    }

    #[test]
    fn empty_files_are_valid() {
        let loaded = Fixture::new().config("dbmcp.yaml", "").env_file(".env", "").ok();
        assert_eq!(loaded.config.transport, Transport::Stdio);
    }

    #[test]
    fn yaml_values_are_interpolated_from_env_and_env_file() {
        let loaded = Fixture::new()
            .config(
                "dbmcp.yaml",
                "database:\n  password: ${DB_PASS:?set DB_PASS}\n  port: ${PORT}\n  user: $${literal}\n",
            )
            .env_file(".env", "DB_PASS=s3cret\nPORT=6000\n")
            .ok();
        let db = &loaded.config.sources[0].database;
        assert_eq!(db.password.as_ref().map(ExposeSecret::expose_secret), Some("s3cret"));
        assert_eq!(db.port, 6000);
        assert_eq!(db.user, "${literal}");
    }

    #[test]
    fn interpolation_errors_fail_the_load() {
        let error = Fixture::new()
            .config("dbmcp.yaml", "database:\n  password: ${DB_PASS:?set DB_PASS}\n")
            .err();
        assert!(error.contains("failed to interpolate config file"), "{error}");
        assert!(error.contains(":2:13: database.password: required variable DB_PASS is missing a value: set DB_PASS"));
    }

    #[test]
    fn unset_variables_warn() {
        let loaded = Fixture::new()
            .config("dbmcp.yaml", "database:\n  charset: x${NOPE}\n")
            .ok();
        let [warning] = loaded.warnings.as_slice() else {
            panic!("one warning: {:?}", loaded.warnings);
        };
        let file = loaded.files[0].display();
        assert_eq!(
            warning.to_string(),
            format!("{file}:2:12: database.charset: the \"NOPE\" variable is not set; defaulting to a blank string")
        );
        assert_eq!(warning.kind, ProblemKind::UnsetVariable);
        assert_eq!(warning.path.as_deref(), Some("database.charset"));
        assert_eq!(
            warning.location,
            Some(Source::File {
                path: loaded.files[0].clone(),
                line: 2,
                column: 12
            })
        );
        assert_eq!(
            warning.reason,
            "database.charset: the \"NOPE\" variable is not set; defaulting to a blank string"
        );
    }

    #[test]
    fn a_load_lists_the_settings_whose_variable_is_not_set() {
        let yaml = "http:\n  allowed_hosts: [a, \"${NOPE}\"]\nsources:\n  crm:\n    database:\n      user: $A$B\n";
        let fixture = Fixture::new()
            .env_file(".env", "DBMCP_DB_PASSWORD=${NOPE}\nKEY=${NOPE}\n")
            .config("dbmcp.yaml", yaml);
        let loaded = fixture.ok();
        assert_eq!(loaded.warnings.len(), 5, "{:?}", loaded.warnings);
        assert_eq!(
            loaded.unset(),
            [
                "database.password",
                "http.allowed_hosts[1]",
                "sources.crm.database.user"
            ]
        );
        assert!(Fixture::new().ok().unset().is_empty());
    }

    #[test]
    fn a_failed_load_lists_the_settings_whose_variable_is_not_set() {
        let fixture = Fixture::new().config("a.yaml", "database:\n  user: ${NOPE}\n").config(
            "b.yaml",
            "database:\n  host: ${NOPE:?}\n  name: \"${\"\n  charset: ${NOPE}\n",
        );
        let error = fixture.load().expect_err("a required variable");
        assert_eq!(error.unset(), ["database.user", "database.charset", "database.host"]);
        let kinds: Vec<_> = (error.problems().iter())
            .map(|problem| (problem.kind, problem.path.clone().expect("a setting")))
            .collect();
        assert_eq!(
            kinds,
            [
                (ProblemKind::UnsetVariable, "database.host".to_owned()),
                (ProblemKind::Malformed, "database.name".to_owned()),
            ]
        );
    }

    #[test]
    fn a_failed_reference_in_an_env_file_names_its_kind_and_setting() {
        let fixture = Fixture::new().env_file(
            ".env",
            "DBMCP_DB_PASSWORD=${NOPE:?MARKER}\nKEY=${NOPE:?}\nOTHER=${\nBAD KEY=1\n",
        );
        let file = fixture.dir.path().join(".env").display().to_string();
        let error = fixture.load().expect_err("a required variable");
        let problems = error.problems();
        let facts: Vec<_> = (problems.iter())
            .map(|problem| (problem.kind, problem.path.as_deref(), problem.value.as_deref()))
            .collect();
        assert_eq!(
            facts,
            [
                (ProblemKind::UnsetVariable, Some("database.password"), Some("MARKER")),
                (ProblemKind::UnsetVariable, None, None),
                (ProblemKind::Malformed, None, None),
                (ProblemKind::Syntax, None, None),
            ]
        );
        assert_eq!(
            problems[0].to_string(),
            format!("{file}: line 1: DBMCP_DB_PASSWORD: required variable NOPE is missing a value: MARKER")
        );
        assert_eq!(
            problems[0].value_free().to_string(),
            format!("{file}: line 1: DBMCP_DB_PASSWORD: required variable NOPE is missing a value")
        );
        assert_eq!(error.unset(), ["database.password"]);
    }

    #[test]
    fn an_isolating_load_lists_the_unset_variables_of_its_broken_entries() {
        let fixture = isolating(
            "sources:\n  sales: {}\n  crm:\n    database:\n      host: ${CRM_HOST:?}\n      port: abc\n  \
             hr:\n    database:\n      backend: sqlite\n",
        );
        let loaded = fixture.ok();
        let facts: Vec<_> = (loaded.broken.iter())
            .flat_map(|entry| &entry.problems)
            .map(|problem| (problem.kind, problem.path.as_deref(), problem.location.is_some()))
            .collect();
        assert_eq!(
            facts,
            [
                (ProblemKind::UnsetVariable, Some("sources.crm.database.host"), true),
                (ProblemKind::Invalid, Some("sources.hr.database.name"), false),
            ]
        );
        assert_eq!(loaded.unset(), ["sources.crm.database.host"]);

        let mut strict = fixture;
        strict.options.isolates = false;
        assert_eq!(strict.load().expect_err("strict").unset(), loaded.unset());
    }

    #[test]
    fn each_stage_names_the_kind_of_its_problems() {
        let kinds = |fixture: Fixture| kinds(&fixture.load().expect_err("load must fail").problems());
        let mut missing = Fixture::new();
        missing.options.config_files = vec!["nope.yaml".into()];
        let mut directory = Fixture::new();
        directory.options.config_files = vec![directory.dir.path().to_path_buf()];
        for (fixture, expected) in [
            (missing, ProblemKind::MissingFile),
            (directory, ProblemKind::Unreadable),
            (
                Fixture::new().env("DBMCP_CONFIG_FILE", "a.yaml,,b.yaml"),
                ProblemKind::Invalid,
            ),
            (Fixture::new().env_file(".env", "not a variable\n"), ProblemKind::Syntax),
            (Fixture::new().config("a.yaml", "database: [\n"), ProblemKind::Syntax),
            (
                Fixture::new().config("a.yaml", "database:\n  port: x\n"),
                ProblemKind::Invalid,
            ),
            (Fixture::new().env("DBMCP_DB_BACKEND", "sqlite"), ProblemKind::Invalid),
            (
                Fixture::new().config("a.yaml", "database:\n  ssl: true\n  ssl_ca: nope.pem\n"),
                ProblemKind::MissingFile,
            ),
        ] {
            assert_eq!(kinds(fixture), [expected]);
        }
    }

    #[test]
    fn yaml_cast_errors_name_path_and_location_without_the_value() {
        let fixture = Fixture::new().config("dbmcp.yaml", "database:\n  port: \"abc-secret\"\n  ssl: yes\n");
        let error = fixture.err();
        let file = fixture.dir.path().join("dbmcp.yaml").display().to_string();
        assert!(error.starts_with("invalid settings:"), "{error}");
        assert!(error.contains(&format!(
            "{file}:2:9: database.port: expected non-negative integer, found string"
        )));
        assert!(error.contains(&format!(
            "{file}:3:8: database.ssl: expected boolean (true/false/1/0/t/f), found string"
        )));
        assert!(!error.contains("abc-secret"));
    }

    #[test]
    fn empty_yaml_values_at_typed_settings_are_unset() {
        let loaded = Fixture::new()
            .config(
                "dbmcp.yaml",
                "database:\n  port: ${PORT}\n  readonly: \"\"\n  charset: ${NOPE}\n",
            )
            .ok();
        let db = &loaded.config.sources[0].database;
        assert_eq!(db.port, 3306, "an unset variable falls back to the default");
        assert!(db.readonly);
        assert_eq!(db.charset.as_deref(), Some(""), "strings keep the empty value");
        assert_eq!(loaded.warnings.len(), 2, "{:?}", loaded.warnings);

        let loaded = Fixture::new()
            .config("dbmcp.yaml", "database:\n  port: ${PORT}\n")
            .env_file(".env", "DBMCP_DB_PORT=6000\n")
            .ok();
        assert_eq!(loaded.config.sources[0].database.port, 6000);
    }

    #[test]
    fn env_type_errors_name_path_and_source_without_the_value() {
        let error = Fixture::new()
            .env("DBMCP_DB_PORT", "abc-secret")
            .env("DBMCP_DB_READONLY", "on")
            .err();
        assert_eq!(
            error,
            "invalid settings:\n  \
             - DBMCP_DB_PORT: database.port: expected non-negative integer, found string\n  \
             - DBMCP_DB_READONLY: database.readonly: expected boolean (true/false/1/0/t/f), found string"
        );
        assert!(!error.contains("abc-secret"));
    }

    #[test]
    fn validation_errors_carry_the_source() {
        let fixture = Fixture::new().config("dbmcp.yaml", "transport: http\nhttp:\n  host: \"\"\n");
        let error = fixture.err();
        let file = fixture.dir.path().join("dbmcp.yaml").display().to_string();
        assert!(
            error.contains(&format!("http.host must not be empty (from {file}:3:9)")),
            "{error}"
        );
    }

    #[test]
    fn missing_required_settings_name_every_route() {
        let error = Fixture::new().env("DBMCP_DB_BACKEND", "sqlite").err();
        assert!(
            error.contains(
                "database.name (file path) is required for sqlite; set DBMCP_DB_NAME or database.name in the config file \
                 (from DBMCP_DB_BACKEND)"
            ),
            "{error}"
        );
    }

    #[test]
    fn file_paths_resolve_against_the_config_directory() {
        let fixture = Fixture::new().config(
            "conf/dbmcp.yaml",
            "database:\n  backend: sqlite\n  name: data/app.db\n  ssl_ca: certs/ca.pem\nprivacy:\n  mode: full\n  model: ~/models\n",
        );
        let loaded = fixture.ok();
        let conf = fixture.dir.path().join("conf");
        assert_eq!(
            loaded.config.sources[0].database.name,
            Some(conf.join("data/app.db").display().to_string())
        );
        assert_eq!(
            loaded.config.sources[0].database.ssl_ca,
            Some(conf.join("certs/ca.pem").display().to_string())
        );
        assert_eq!(
            loaded.config.sources[0].privacy.as_ref().expect("privacy").model,
            Some(fixture.dir.path().join("home").join("models"))
        );
    }

    #[test]
    fn env_file_paths_resolve_against_the_env_file_directory() {
        let fixture = Fixture::new()
            .config("conf/dbmcp.yaml", "database:\n  backend: sqlite\n")
            .env_file("envs/.env", "DBMCP_DB_NAME=data/app.db\nDBMCP_DB_SSL_CA=certs/ca.pem\n");
        let loaded = fixture.ok();
        let envs = fixture.dir.path().join("envs");
        assert_eq!(
            loaded.config.sources[0].database.name,
            Some(envs.join("data/app.db").display().to_string())
        );
        assert_eq!(
            loaded.config.sources[0].database.ssl_ca,
            Some(envs.join("certs/ca.pem").display().to_string())
        );
    }

    #[test]
    fn config_file_flags_expand_tilde() {
        let mut fixture = Fixture::new();
        fixture.write("home/dbmcp.yaml", "database:\n  host: from-home\n");
        fixture.options.config_files.push(Path::new("~").join("dbmcp.yaml"));
        assert_eq!(fixture.ok().config.sources[0].database.host, "from-home");
    }

    #[test]
    fn env_paths_and_special_sqlite_names_stay_as_given() {
        let loaded = Fixture::new()
            .config(
                "conf/dbmcp.yaml",
                "database:\n  backend: sqlite\n  name: \":memory:\"\n",
            )
            .env("DBMCP_DB_SSL_CA", "rel/ca.pem")
            .ok();
        assert_eq!(loaded.config.sources[0].database.name.as_deref(), Some(":memory:"));
        assert_eq!(loaded.config.sources[0].database.ssl_ca.as_deref(), Some("rel/ca.pem"));
    }

    #[test]
    fn lists_come_from_comma_text_or_yaml_sequences() {
        let loaded = Fixture::new()
            .env("DBMCP_TRANSPORT", "http")
            .env("DBMCP_HTTP_ALLOWED_HOSTS", " a , b")
            .config(
                "dbmcp.yaml",
                "http:\n  allowed_origins: []\nprivacy:\n  mode: full\n  categories: [crypto, network]\n",
            )
            .ok();
        let http = loaded.config.http.expect("http");
        assert_eq!(http.allowed_hosts, ["a", "b"]);
        assert!(http.allowed_origins.is_empty(), "[] disables Origin validation");
        assert_eq!(
            loaded.config.sources[0].privacy.as_ref().expect("privacy").categories,
            Some(vec![privacy::Category::Crypto, privacy::Category::Network])
        );
    }

    #[test]
    fn yaml_strings_are_comma_separated_lists() {
        let loaded = Fixture::new()
            .config("dbmcp.yaml", "transport: http\nhttp:\n  allowed_hosts: ${HOSTS}\n")
            .env("HOSTS", "a, b")
            .ok();
        assert_eq!(loaded.config.http.expect("http").allowed_hosts, ["a", "b"]);
    }

    #[test]
    fn list_errors() {
        let error = Fixture::new()
            .env("DBMCP_TRANSPORT", "http")
            .env("DBMCP_HTTP_ALLOWED_HOSTS", "a,,b")
            .env("DBMCP_PRIVACY_MODE", "full")
            .env("DBMCP_PRIVACY_CATEGORIES", "crypto,bogus")
            .err();
        assert!(
            error.contains("DBMCP_HTTP_ALLOWED_HOSTS: http.allowed_hosts: empty item in comma-separated list"),
            "{error}"
        );
        assert!(
            error.contains("DBMCP_PRIVACY_CATEGORIES: privacy.categories: item 1: expected one of personal,"),
            "{error}"
        );

        let error = Fixture::new()
            .config("dbmcp.yaml", "transport: http\nhttp:\n  allowed_hosts: []\n")
            .err();
        assert!(
            error.contains("http.allowed_hosts must not be empty when set"),
            "{error}"
        );
    }

    #[test]
    fn http_settings_are_ignored_under_stdio() {
        let loaded = Fixture::new()
            .config("dbmcp.yaml", "http:\n  host: \"\"\n  allowed_hosts: []\n")
            .ok();
        assert!(loaded.config.http.is_none());
    }

    fn privacy_fixture(operator: &str) -> Fixture {
        Fixture::new()
            .env("DBMCP_PRIVACY_MODE", "full")
            .env("DBMCP_PRIVACY_OPERATOR", operator)
    }

    #[test]
    fn privacy_key_is_kept_only_for_the_hash_operator() {
        let privacy = privacy_section(&privacy_fixture("hash").env("DBMCP_PRIVACY_KEY", PRIVACY_KEY));
        assert_eq!(privacy.key.as_ref().map(ExposeSecret::expose_secret), Some(PRIVACY_KEY));

        let privacy = privacy_section(&privacy_fixture("replace").env("DBMCP_PRIVACY_KEY", PRIVACY_KEY));
        assert!(privacy.key.is_none());
    }

    #[test]
    fn privacy_key_is_checked_in_every_mode_and_for_every_operator() {
        for fixture in [
            privacy_fixture("replace"),
            Fixture::new().env("DBMCP_PRIVACY_MODE", "rules"),
            Fixture::new().env("DBMCP_PRIVACY_MODE", "none"),
            Fixture::new(),
        ] {
            let error = fixture.env("DBMCP_PRIVACY_KEY", "short").err();
            assert!(error.contains("privacy.key must be at least 32 bytes"), "{error}");
        }
    }

    #[test]
    fn privacy_defaults_to_hash_and_keeps_an_unset_key_unset() {
        let loaded = Fixture::new().config("dbmcp.yaml", "privacy:\n  mode: full\n").ok();
        let privacy = loaded.config.sources[0].privacy.as_ref().expect("privacy");
        assert_eq!(privacy.operator, privacy::Operator::Hash);
        assert!(privacy.key.is_none());

        let loaded = Fixture::new()
            .config("dbmcp.yaml", &format!("privacy:\n  mode: full\n  key: {PRIVACY_KEY}\n"))
            .ok();
        assert!(
            loaded.config.sources[0]
                .privacy
                .as_ref()
                .expect("privacy")
                .key
                .is_some()
        );
    }

    #[test]
    fn privacy_key_rules() {
        let error = privacy_fixture("hash").env("DBMCP_PRIVACY_KEY", "s3krt").err();
        assert!(error.contains("privacy.key must be at least 32 bytes"), "{error}");
        assert!(error.contains("DBMCP_PRIVACY_KEY"), "{error}");
        assert!(!error.contains("s3krt"), "key leaked: {error}");

        let error = privacy_fixture("hash").env("DBMCP_PRIVACY_KEY", &" ".repeat(32)).err();
        assert!(error.contains("privacy.key must not be empty when set"), "{error}");
    }

    #[test]
    fn privacy_key_env_overrides_yaml() {
        let env_key = "e".repeat(32);
        let loaded = privacy_fixture("hash")
            .config("dbmcp.yaml", &format!("privacy:\n  key: {}\n", "y".repeat(32)))
            .env("DBMCP_PRIVACY_KEY", &env_key)
            .ok();
        let privacy = loaded.config.sources[0].privacy.as_ref().expect("privacy");
        assert_eq!(
            privacy.key.as_ref().map(ExposeSecret::expose_secret),
            Some(env_key.as_str())
        );
        let debug = format!("{privacy:?}");
        assert!(!debug.contains(&env_key), "key leaked: {debug}");
    }

    #[test]
    fn ssh_activates_on_host_and_requires_it_otherwise() {
        let fixture = Fixture::new()
            .env("DBMCP_SSH_HOST", "bastion")
            .env("DBMCP_SSH_USER", "deploy")
            .env("DBMCP_SSH_PASSWORD", "pw");
        let ssh = fixture.ok().config.sources[0].ssh.clone().expect("ssh");
        assert_eq!(ssh.host, "bastion");
        assert_eq!(
            ssh.known_hosts,
            Some(fixture.dir.path().join("home").join(".ssh").join("known_hosts"))
        );

        let error = Fixture::new().config("dbmcp.yaml", "ssh:\n  user: deploy\n").err();
        assert!(
            error.contains("ssh.host is required when other ssh settings are set"),
            "{error}"
        );
    }

    #[test]
    fn ssh_on_sqlite_names_both_sources() {
        let fixture = Fixture::new()
            .config("dbmcp.yaml", "ssh:\n  host: bastion\n  user: u\n  password: p\n")
            .env("DBMCP_DB_BACKEND", "sqlite")
            .env("DBMCP_DB_NAME", "x.db");
        let error = fixture.err();
        let file = fixture.dir.path().join("dbmcp.yaml").display().to_string();
        assert!(
            error.contains(&format!(
                "ssh.host: not supported with the sqlite backend (ssh.host from {file}:2:9; database.backend from DBMCP_DB_BACKEND)"
            )),
            "{error}"
        );
    }

    #[test]
    fn yaml_syntax_errors_name_the_file() {
        let fixture = Fixture::new().config("dbmcp.yaml", "database: [1, 2\n");
        let error = fixture.err();
        assert!(error.starts_with("failed to parse config file"), "{error}");
    }

    #[test]
    fn diagnostics_are_typed_and_carry_their_sources() {
        let fixture = Fixture::new()
            .config("dbmcp.yaml", "ssh:\n  user: deploy\n")
            .env("DBMCP_SSH_PORT", "2222");
        let error = fixture.load().expect_err("ssh without host");
        let [diagnostic] = diagnostics(&error) else {
            panic!("one diagnostic: {error}");
        };
        assert_matches!(diagnostic.error, ConfigError::MissingSshHost);
        assert_eq!(diagnostic.missing, [registry::SSH_HOST]);
        let file = fixture.dir.path().join("dbmcp.yaml");
        assert_eq!(
            diagnostic.involved,
            [
                (registry::SSH_PORT, Some(Source::Env("DBMCP_SSH_PORT"))),
                (
                    registry::SSH_USER,
                    Some(Source::File {
                        path: file.clone(),
                        line: 2,
                        column: 9
                    })
                ),
            ]
        );
        assert!(error.to_string().contains(&format!(
            "ssh.host is required when other ssh settings are set; set DBMCP_SSH_HOST or ssh.host in the config file \
             (ssh.port from DBMCP_SSH_PORT; ssh.user from {}:2:9)",
            file.display()
        )));
    }

    #[test]
    fn input_errors_stop_before_validation() {
        let error = Fixture::new()
            .env("DBMCP_DB_PORT", "x")
            .env("DBMCP_DB_BACKEND", "sqlite")
            .load()
            .expect_err("bad port");
        let LoadErrorKind::Settings(errors) = &error.kind else {
            panic!("only the input error: {error}");
        };
        assert_eq!(errors.len(), 1, "{error}");
        assert_eq!(errors[0].path, "database.port");
    }

    #[test]
    fn earlier_stages_have_no_diagnostics() {
        let error = Fixture::new()
            .env("DBMCP_CONFIG_FILE", "missing.yaml")
            .load()
            .expect_err("missing file");
        assert!(diagnostics(&error).is_empty());
    }

    #[test]
    fn unsupported_yaml_tags_are_rejected_where_they_sit() {
        let fixture = Fixture::new().config(
            "dbmcp.yaml",
            "transport: http\nhttp:\n  allowed_origins: !reset []\n  allowed_hosts: [a, !override b]\n  port: abc\nssh: !reset\n",
        );
        let error = fixture.err();
        let file = fixture.dir.path().join("dbmcp.yaml").display().to_string();
        assert_eq!(
            error,
            format!(
                "invalid settings:\n  \
                 - {file}:3:27: http.allowed_origins: YAML tag; quote text that starts with !\n  \
                 - {file}:4:18: http.allowed_hosts: item 1: YAML tag; quote text that starts with !\n  \
                 - {file}:5:9: http.port: expected non-negative integer, found string\n  \
                 - {file}:6:12: ssh: YAML tag; quote text that starts with !"
            )
        );
    }

    #[test]
    fn core_yaml_tags_are_accepted() {
        let loaded = Fixture::new()
            .config("dbmcp.yaml", "database:\n  host: !!str 10\n  port: !!int 6000\n")
            .ok();
        assert_eq!(loaded.config.sources[0].database.host, "10");
        assert_eq!(loaded.config.sources[0].database.port, 6000);
    }

    fn privacy_section(fixture: &Fixture) -> privacy::Config {
        fixture.ok().config.sources[0].privacy.clone().expect("privacy on")
    }

    const RULES: &str = "privacy:
  mode: full
  rules:
    emails:
      columns:
        - def.Shop.Users.Email
        - def.shop.orders.email
      entity: EMAIL_ADDRESS
    cards:
      columns: [def.shop.payments.pan]
      entity: CREDIT_CARD
      operator: mask
";

    fn dotted(key: &[dbmcp_miniglob::Segment; 4]) -> String {
        key.each_ref().map(|s| s.as_exact().expect("exact segment")).join(".")
    }

    /// Renders rules as `(name, item, key, entity, operator)`.
    fn rule_rows(privacy: &privacy::Config) -> Vec<(String, usize, String, &'static str, privacy::Operator)> {
        privacy
            .rules
            .iter()
            .map(|r| (r.name.clone(), r.item, dotted(&r.key), r.entity.as_str(), r.operator))
            .collect()
    }

    #[test]
    fn rules_flatten_one_column_rule_per_listed_column() {
        let privacy = privacy_section(&Fixture::new().config("dbmcp.yaml", RULES));
        assert_eq!(
            rule_rows(&privacy),
            vec![
                (
                    "emails".into(),
                    0,
                    "def.shop.users.email".into(),
                    "EMAIL_ADDRESS",
                    privacy::Operator::Hash
                ),
                (
                    "emails".into(),
                    1,
                    "def.shop.orders.email".into(),
                    "EMAIL_ADDRESS",
                    privacy::Operator::Hash
                ),
                (
                    "cards".into(),
                    0,
                    "def.shop.payments.pan".into(),
                    "CREDIT_CARD",
                    privacy::Operator::Mask
                ),
            ]
        );
        let privacy = privacy_section(&Fixture::new().config("dbmcp.yaml", &format!("{RULES}  operator: redact\n")));
        assert_eq!(
            privacy.rules.iter().next().expect("a rule").operator,
            privacy::Operator::Redact
        );
        let inherit = RULES.replace("      operator: mask\n", "      operator: ~\n");
        let privacy = privacy_section(&Fixture::new().config("dbmcp.yaml", &inherit));
        assert_eq!(
            privacy.rules.iter().nth(2).expect("a third rule").operator,
            privacy::Operator::Hash
        );
    }

    #[test]
    #[expect(clippy::too_many_lines, reason = "one table with a row per rule error")]
    fn rule_value_errors_are_located_in_the_declaring_file() {
        let rule = "      columns: [a.b.c.d]\n      entity: URL\n";
        let cases: Vec<(String, &str)> = vec![
            (
                format!("    Emails:\n{rule}"),
                "rule 0: rule name must use only a-z, 0-9, _ and -",
            ),
            (
                format!("    a b:\n{rule}"),
                "rule 0: rule name must use only a-z, 0-9, _ and -",
            ),
            (
                format!("    emails:\n{rule}    def.shop.users.secret:\n{rule}"),
                "rule 1: rule name must use only a-z, 0-9, _ and -",
            ),
            (
                format!("    '':\n{rule}"),
                "rule 0: rule name must use only a-z, 0-9, _ and -",
            ),
            ("    emails:\n".into(), "emails: expected mapping, found null"),
            (
                "    emails: [a.b.c.d]\n".into(),
                "emails: expected mapping, found sequence",
            ),
            (
                "    emails:\n      columns:\n      entity: URL\n".into(),
                "emails: columns: required",
            ),
            (
                "    emails:\n      columns: [a.b.c.d]\n      entity: ~\n".into(),
                "emails: entity: required",
            ),
            (
                "    emails:\n      columns: a.b.c.d\n      entity: URL\n".into(),
                "emails: columns: expected sequence, found string",
            ),
            (
                "    emails:\n      columns: [a.b.c.d, 1]\n      entity: URL\n".into(),
                "emails: columns: item 1: expected string, found integer",
            ),
            (
                "    emails:\n      columns: [a.b.c.d]\n      entity: [URL]\n".into(),
                "emails: entity: expected string, found sequence",
            ),
            ("    emails: 1\n".into(), "emails: expected mapping, found integer"),
            (
                format!("    emails:\n{rule}      allow: [join]\n"),
                "emails: allow: unknown field; expected one of columns, entity, operator",
            ),
            ("    emails:\n      entity: URL\n".into(), "emails: columns: required"),
            (
                "    emails:\n      columns: [a.b.c.d]\n".into(),
                "emails: entity: required",
            ),
            (
                "    emails:\n      columns: []\n      entity: URL\n".into(),
                "emails: columns: must not be empty",
            ),
            (
                "    emails:\n      columns: [a]\n      entity: URL\n".into(),
                "emails: columns: item 0: expected 2 to 4 dot-separated segments ([[catalog.]schema.]table.column), found 1",
            ),
            (
                "    emails:\n      columns: [a.b.c.d, a.b.c.d.e]\n      entity: URL\n".into(),
                "emails: columns: item 1: expected 2 to 4 dot-separated segments ([[catalog.]schema.]table.column), found 5",
            ),
            (
                "    emails:\n      columns: ['a..c.d']\n      entity: URL\n".into(),
                "emails: columns: item 0: empty segment",
            ),
            (
                "    emails:\n      columns: ['']\n      entity: URL\n".into(),
                "emails: columns: item 0: empty segment",
            ),
            (
                "    emails:\n      columns: ['a.b.c.d.e.f']\n      entity: URL\n".into(),
                "emails: columns: item 0: expected 2 to 4 dot-separated segments ([[catalog.]schema.]table.column), found 6",
            ),
            (
                "    emails:\n      columns: ['a.b.c.d**e']\n      entity: URL\n".into(),
                "emails: columns: item 0: consecutive * in a segment",
            ),
            (
                "    emails:\n      columns: ['a.b. c.d']\n      entity: URL\n".into(),
                "emails: columns: item 0: whitespace in a segment; write [ ] for a literal space",
            ),
            (
                "    emails:\n      columns: ['a.`b`.c.d']\n      entity: URL\n".into(),
                "emails: columns: item 0: quotes are not supported; write the name as the catalog stores it, with [\"] or [`] for a literal quote",
            ),
            (
                format!("    emails:\n{rule}      operator: 1\n"),
                "emails: operator: expected string, found integer",
            ),
            (
                "    emails:\n      columns: [a.b.c.d]\n      entity: NOPE\n".into(),
                "emails: entity: unknown entity type; see the data types page",
            ),
            (
                format!("    emails:\n{rule}      operator: shred\n"),
                "emails: operator: expected one of replace, mask, redact, hash",
            ),
            (
                "    emails: !reset {}\n".into(),
                "emails: YAML tag; quote text that starts with !",
            ),
        ];
        for (body, reason) in cases {
            let fixture = Fixture::new().config("dbmcp.yaml", &format!("privacy:\n  rules:\n{body}"));
            let file = fixture.dir.path().join("dbmcp.yaml").display().to_string();
            assert_eq!(
                fixture.err(),
                format!("invalid settings:\n  - {file}:3:5: privacy.rules: {reason}"),
                "{body}"
            );
        }
    }

    #[test]
    fn rule_errors_never_echo_column_keys() {
        let error = Fixture::new()
            .config(
                "dbmcp.yaml",
                "privacy:\n  rules:\n    emails:\n      columns: [s3cr3t.b.c.d.e]\n      entity: URL\n",
            )
            .err();
        assert!(!error.contains("s3cr3t"), "key leaked: {error}");
        let error = Fixture::new()
            .config(
                "dbmcp.yaml",
                "privacy:\n  rules:\n    emails:\n      columns: [a.b.c.d]\n      entity: S3CR3T_ENTITY\n",
            )
            .err();
        assert!(!error.contains("S3CR3T_ENTITY"), "entity leaked: {error}");
    }

    #[test]
    fn a_duplicate_rule_name_is_a_parse_error() {
        let rule = "      columns: [a.b.c.d]\n      entity: URL\n";
        let error = Fixture::new()
            .config(
                "dbmcp.yaml",
                &format!("privacy:\n  rules:\n    emails:\n{rule}    emails:\n{rule}"),
            )
            .err();
        assert!(error.starts_with("failed to parse config file"), "{error}");
        assert!(
            error.contains(":6:5: duplicate mapping key `emails` is not allowed here"),
            "{error}"
        );
    }

    #[test]
    fn later_rules_replace_earlier_ones_whole() {
        let fixture = Fixture::new().config("a.yaml", RULES).config(
            "b.yaml",
            "privacy:\n  rules:\n    phones:\n      columns: [def.shop.users.phone]\n      entity: PHONE_NUMBER\n",
        );
        let names: Vec<String> = privacy_section(&fixture).rules.iter().map(|r| r.name.clone()).collect();
        assert_eq!(names, ["phones"]);
    }

    #[test]
    fn null_rules_keep_earlier_ones_and_empty_clears() {
        for null in ["privacy:\n  rules:\n", "privacy:\n  rules: ~\n"] {
            let fixture = Fixture::new().config("a.yaml", RULES).config("b.yaml", null);
            assert_eq!(privacy_section(&fixture).rules.iter().count(), 3, "{null:?}");
        }
        let fixture = Fixture::new()
            .config("a.yaml", RULES)
            .config("b.yaml", "privacy:\n  rules: {}\n");
        assert!(privacy_section(&fixture).rules.is_empty());
    }

    #[test]
    fn a_broken_rule_in_an_overridden_file_still_fails() {
        let fixture = Fixture::new()
            .config(
                "a.yaml",
                "privacy:\n  rules:\n    emails:\n      columns: [a]\n      entity: URL\n",
            )
            .config("b.yaml", "privacy:\n  rules: {}\n");
        let a = fixture.dir.path().join("a.yaml").display().to_string();
        assert_eq!(
            fixture.err(),
            format!(
                "invalid settings:\n  - {a}:3:5: privacy.rules: emails: columns: item 0: \
                 expected 2 to 4 dot-separated segments ([[catalog.]schema.]table.column), found 1"
            )
        );
    }

    #[test]
    fn privacy_rules_has_no_env_var() {
        let env = Fixture::new().env("DBMCP_PRIVACY_RULES", "garbage");
        assert!(privacy_section(&env).rules.is_empty());
        let file = Fixture::new().env_file(".env", "DBMCP_PRIVACY_RULES=garbage\n");
        assert!(privacy_section(&file).rules.is_empty());
    }

    #[test]
    fn rules_are_ignored_under_none() {
        let yaml = RULES.replace("  mode: full\n", "  mode: none\n");
        let loaded = Fixture::new().config("dbmcp.yaml", &yaml).ok();
        assert!(loaded.config.sources[0].privacy.is_none());
    }

    #[test]
    fn malformed_rules_error_under_none() {
        let rule = "      columns: [def.shop.users.email]\n      entity: URL\n";
        for (yaml, reason) in [
            (
                "privacy:\n  mode: none\n  rules:\n    emails:\n      columns: [main.s.t.c]\n      entity: URL\n"
                    .to_owned(),
                "catalog segment must be def on mysql",
            ),
            (
                format!("privacy:\n  mode: none\n  rules:\n    emails:\n{rule}    phones:\n{rule}"),
                "is also in rule emails",
            ),
        ] {
            let error = Fixture::new().config("dbmcp.yaml", &yaml).err();
            assert!(error.contains(reason), "{error}");
        }
    }

    #[test]
    fn a_short_key_without_database_name_errors_under_none() {
        let error = Fixture::new()
            .config(
                "dbmcp.yaml",
                "privacy:\n  mode: none\n  rules:\n    emails:\n      columns: [users.email]\n      entity: URL\n",
            )
            .err();
        assert!(
            error.contains("a key without its database requires database.name on mysql"),
            "{error}"
        );
    }

    #[test]
    fn rules_mode_accepts_no_rules() {
        for yaml in ["privacy:\n  mode: rules\n", "privacy:\n  mode: rules\n  rules: {}\n"] {
            let privacy = privacy_section(&Fixture::new().config("dbmcp.yaml", yaml));
            assert_eq!(privacy.mode, privacy::Mode::Rules);
            assert!(privacy.rules.is_empty());
        }
    }

    #[test]
    fn each_mode_resolves_its_section() {
        let model = "privacy:\n  model: models/ner\n  categories: [crypto]\n";
        let none = Fixture::new()
            .config("dbmcp.yaml", model)
            .env("DBMCP_PRIVACY_MODE", "none");
        assert!(none.ok().config.sources[0].privacy.is_none());
        let empty = Fixture::new().config("dbmcp.yaml", model).env("DBMCP_PRIVACY_MODE", "");
        assert_eq!(
            privacy_section(&empty).mode,
            privacy::Mode::Full,
            "empty env value falls back to the default"
        );

        for (name, mode) in [("rules", privacy::Mode::Rules), ("full", privacy::Mode::Full)] {
            let fixture = Fixture::new()
                .config("dbmcp.yaml", model)
                .env("DBMCP_PRIVACY_MODE", name);
            let privacy = privacy_section(&fixture);
            assert_eq!(privacy.mode, mode);
            assert_eq!(privacy.operator, privacy::Operator::Hash);
            assert_eq!(privacy.categories, Some(vec![privacy::Category::Crypto]));
            assert_eq!(privacy.model, Some(fixture.dir.path().join("models/ner")));
        }
    }

    #[test]
    fn unset_mode_resolves_to_full() {
        let privacy = privacy_section(&Fixture::new());
        assert_eq!(privacy.mode, privacy::Mode::Full);
        assert!(privacy.model.is_none() && privacy.rules.is_empty());
    }

    #[test]
    fn privacy_categories_are_checked_in_every_mode() {
        for mode in ["none", "rules", "full"] {
            let error = Fixture::new()
                .env("DBMCP_PRIVACY_MODE", mode)
                .config("dbmcp.yaml", "privacy:\n  categories: [crypto, crypto]\n")
                .err();
            assert!(
                error.contains("privacy.categories: duplicate entry 'crypto'"),
                "{mode}: {error}"
            );
            let error = Fixture::new()
                .env("DBMCP_PRIVACY_MODE", mode)
                .config("dbmcp.yaml", "privacy:\n  categories: []\n")
                .err();
            assert!(error.contains("privacy.categories"), "{mode}: {error}");
        }
    }

    #[test]
    fn unknown_mode_lists_the_choices() {
        let error = Fixture::new().env("DBMCP_PRIVACY_MODE", "off").err();
        assert!(
            error.contains("DBMCP_PRIVACY_MODE: privacy.mode: expected one of none, rules, full"),
            "{error}"
        );
    }

    #[test]
    fn old_pii_section_is_an_unknown_field() {
        let error = Fixture::new().config("dbmcp.yaml", "pii:\n  enabled: true\n").err();
        assert!(
            error.contains(
                "pii: unknown field; expected one of transport, log_level, hotreload, database, http, privacy, ssh, telemetry"
            ),
            "{error}"
        );
    }

    #[test]
    fn privacy_key_is_kept_when_a_rule_hashes() {
        let hashing = "  rules:\n    emails:\n      columns: [def.shop.users.email]\n      entity: EMAIL_ADDRESS\n";
        let fixture = privacy_fixture("mask")
            .env("DBMCP_PRIVACY_KEY", PRIVACY_KEY)
            .config("dbmcp.yaml", &format!("privacy:\n{hashing}      operator: hash\n"));
        let privacy = privacy_section(&fixture);
        assert_eq!(privacy.key.as_ref().map(ExposeSecret::expose_secret), Some(PRIVACY_KEY));

        let fixture = privacy_fixture("mask")
            .env("DBMCP_PRIVACY_KEY", PRIVACY_KEY)
            .config("dbmcp.yaml", &format!("privacy:\n{hashing}"));
        assert!(privacy_section(&fixture).key.is_none());
    }

    #[test]
    fn column_rules_load_expanded_on_every_backend() {
        let cases = [
            ("mysql", "app", "def.app.users.email", "def.app.users.email"),
            ("mariadb", "app", "def.app.users.email", "def.app.users.email"),
            ("mysql", "shop", "users.email", "def.shop.users.email"),
            ("sqlite", "app.db", "main.main.users.email", "main.main.users.email"),
            ("postgres", "app", "app.public.users.email", "app.public.users.email"),
        ];
        for (backend, name, key, expanded) in cases {
            let fixture = Fixture::new()
                .env("DBMCP_DB_BACKEND", backend)
                .env("DBMCP_DB_NAME", name)
                .env("DBMCP_PRIVACY_KEY", PRIVACY_KEY)
                .config(
                    "dbmcp.yaml",
                    &format!("privacy:\n  mode: full\n  rules:\n    emails:\n      columns: [{key}]\n      entity: EMAIL_ADDRESS\n"),
                );
            let keys: Vec<String> = privacy_section(&fixture).rules.iter().map(|r| dotted(&r.key)).collect();
            assert_eq!(keys, [expanded], "{backend} {key}");
        }
    }

    #[test]
    fn a_short_key_without_database_name_names_where_to_set_it() {
        let fixture = Fixture::new().env("DBMCP_DB_BACKEND", "postgres").config(
            "dbmcp.yaml",
            "privacy:\n  mode: full\n  rules:\n    emails:\n      columns: [users.email]\n      entity: URL\n",
        );
        let file = fixture.dir.path().join("dbmcp.yaml").display().to_string();
        let messages: Vec<String> = diagnostics(&fixture.load().expect_err("needs database.name"))
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            messages,
            [format!(
                "privacy.rules: emails: columns: item 0: a key without its database requires database.name on postgres; \
                 set DBMCP_DB_NAME or database.name in the config file \
                 (privacy.rules from {file}:4:5; database.backend from DBMCP_DB_BACKEND)"
            )]
        );
    }

    #[test]
    fn rule_key_errors_show_under_none() {
        let fixture = Fixture::new()
            .env("DBMCP_DB_BACKEND", "sqlite")
            .env("DBMCP_DB_NAME", "app.db")
            .config(
                "dbmcp.yaml",
                "privacy:\n  rules:\n    emails:\n      columns: [def.main.users.email]\n      entity: URL\n",
            );
        let messages: Vec<String> = diagnostics(&fixture.load().expect_err("malformed rules"))
            .iter()
            .map(|d| d.error.to_string())
            .collect();
        assert_eq!(
            messages,
            ["privacy.rules: emails: columns: item 0: catalog segment must be main on sqlite"]
        );
    }

    #[track_caller]
    fn resolved(fixture: &Fixture) -> Result<telemetry::Config, telemetry::Off> {
        fixture.ok().config.telemetry
    }

    const ENDPOINT: &str = "DBMCP_TELEMETRY_ENDPOINT";
    const MODE: &str = "DBMCP_TELEMETRY_MODE";
    const DO_NOT_TRACK: &str = "DO_NOT_TRACK";

    /// Whether `destination` is the user's collector without extras.
    fn is_bare_own(destination: &telemetry::Destination) -> bool {
        matches!(
            destination,
            telemetry::Destination::Own { headers, ssl_ca: None, resource_attributes, .. }
                if headers.is_empty() && resource_attributes.is_empty()
        )
    }

    fn otlp() -> Fixture {
        Fixture::new().env(MODE, "otlp")
    }

    #[test]
    fn telemetry_defaults_to_off_even_with_an_endpoint() {
        assert_eq!(resolved(&Fixture::new()).err(), Some(telemetry::Off::Mode));
        let fixture = Fixture::new().env(ENDPOINT, "https://otel.example:4318");
        assert_eq!(resolved(&fixture).err(), Some(telemetry::Off::Mode));
    }

    #[test]
    fn telemetry_settings_without_a_mode_warn() {
        let loaded = Fixture::new().env(ENDPOINT, "https://otel.example:4318").ok();
        assert_eq!(
            texts(&loaded.warnings),
            [
                "telemetry.endpoint set but telemetry.mode is unset, so telemetry is off; set telemetry.mode: otlp to send"
            ]
        );
        assert_eq!(loaded.warnings[0].kind, ProblemKind::Ignored);
        let yaml = Fixture::new()
            .config(
                "dbmcp.yaml",
                "telemetry:\n  endpoint: https://otel.example:4318\n  headers: {a: secret}\n",
            )
            .ok();
        assert_eq!(yaml.warnings.len(), 1, "{:?}", yaml.warnings);
        let warning = yaml.warnings[0].to_string();
        assert!(warning.starts_with("telemetry.endpoint, telemetry.headers set "));
        assert!(!warning.contains("secret"));
        for mode in ["otlp", "log"] {
            let loaded = Fixture::new()
                .env(ENDPOINT, "https://otel.example:4318")
                .env(MODE, mode)
                .ok();
            assert!(loaded.warnings.is_empty(), "{mode}: {:?}", loaded.warnings);
        }
        assert!(Fixture::new().ok().warnings.is_empty());
    }

    #[test]
    fn otlp_sends_to_the_default_endpoint() {
        let config = resolved(&otlp()).expect("on");
        assert_eq!(config.sink, telemetry::Sink::Otlp);
        assert_matches!(config.destination, telemetry::Destination::Default);
    }

    #[test]
    fn default_metrics_url_is_the_default_endpoint_with_its_path() {
        assert_eq!(
            validate::telemetry::metrics_url(telemetry::Config::DEFAULT_ENDPOINT)
                .ok()
                .as_deref(),
            Some(telemetry::Config::DEFAULT_METRICS)
        );
    }

    #[test]
    fn an_endpoint_replaces_the_default() {
        let config = resolved(&otlp().env(ENDPOINT, "https://otel.example:4318")).expect("on");
        assert_eq!(config.sink, telemetry::Sink::Otlp);
        assert!(is_bare_own(&config.destination));
        assert_eq!(config.destination.endpoint(), "https://otel.example:4318/v1/metrics");
    }

    #[test]
    fn off_and_log_load_with_an_endpoint() {
        let off = Fixture::new().env(ENDPOINT, "http://localhost:4318").env(MODE, "off");
        assert_eq!(resolved(&off).err(), Some(telemetry::Off::Mode));
        let log = resolved(&Fixture::new().env(ENDPOINT, "http://localhost:4318").env(MODE, "log")).expect("on");
        assert_eq!(
            (log.sink, log.destination.endpoint()),
            (telemetry::Sink::Log, "http://localhost:4318/v1/metrics")
        );
        let log = resolved(&Fixture::new().env(MODE, "log")).expect("on");
        assert_eq!(log.sink, telemetry::Sink::Log);
        assert_matches!(log.destination, telemetry::Destination::Default);
    }

    #[test]
    fn endpoints_are_base_urls() {
        for (base, metrics) in [
            ("http://localhost:4318/", "http://localhost:4318/v1/metrics"),
            ("https://otel.example/otlp/", "https://otel.example/otlp/v1/metrics"),
            ("https://otel.example/otlp//", "https://otel.example/otlp//v1/metrics"),
            (
                "https://otel.example/otlp?tenant=a",
                "https://otel.example/otlp/v1/metrics?tenant=a",
            ),
        ] {
            let config = resolved(&otlp().env(ENDPOINT, base)).expect("on");
            assert_eq!(config.destination.endpoint(), metrics, "{base}");
        }
    }

    #[test]
    fn bad_endpoints_are_rejected_without_the_value() {
        for (endpoint, reason) in [
            (
                "https://user:secret@otel.example",
                "must not contain a user name or password",
            ),
            (
                "https://secret@otel.example",
                "must not contain a user name or password",
            ),
            ("otel.example/secret", "must be a valid absolute http or https URL"),
            ("/v1/secret", "must be a valid absolute http or https URL"),
            (
                "ftp://otel.example/secret",
                "must be a valid absolute http or https URL",
            ),
            (
                "mailto:secret@example.com",
                "must be a valid absolute http or https URL",
            ),
            (
                "https://otel.example/secret/v1/metrics",
                "must be a base URL; dbmcp appends /v1/metrics itself",
            ),
            (
                "https://otel.example/secret/v1/metrics/",
                "must be a base URL; dbmcp appends /v1/metrics itself",
            ),
        ] {
            let error = Fixture::new().env(ENDPOINT, endpoint).env(MODE, "off").err();
            assert!(
                error.contains(&format!("telemetry.endpoint: {reason}")),
                "{endpoint}: {error}"
            );
            assert!(!error.contains("secret"), "{error}");
        }
    }

    #[test]
    fn no_otel_variable_changes_telemetry() {
        let otel = |fixture: Fixture| {
            fixture
                .env("OTEL_SDK_DISABLED", "true")
                .env("OTEL_EXPORTER_OTLP_ENDPOINT", "http://otel.example:4318")
                .env(
                    "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT",
                    "http://otel.example:4318/v1/metrics",
                )
                .env("OTEL_RESOURCE_ATTRIBUTES", "service.name=x")
                .env("OTEL_EXPORTER_OTLP_HEADERS", "a=b")
        };
        let default = resolved(&otel(otlp())).expect("OTEL_SDK_DISABLED is not read");
        assert_matches!(
            default.destination,
            telemetry::Destination::Default,
            "OTEL_* never changes the endpoint"
        );
        let own = resolved(&otel(otlp().env(ENDPOINT, "http://localhost:4318"))).expect("on");
        assert!(is_bare_own(&own.destination));
        assert_eq!(own.destination.endpoint(), "http://localhost:4318/v1/metrics");
    }

    #[test]
    fn do_not_track_overrides_an_explicit_otlp_mode() {
        let off = resolved(&Fixture::new().env(MODE, "otlp").env(DO_NOT_TRACK, "1")).err();
        assert_eq!(off, Some(telemetry::Off::DoNotTrack));
        let yaml = Fixture::new()
            .config("dbmcp.yaml", "telemetry:\n  mode: otlp\n")
            .env(DO_NOT_TRACK, "1");
        assert_eq!(resolved(&yaml).err(), Some(telemetry::Off::DoNotTrack));
    }

    #[test]
    fn do_not_track_leaves_the_users_collector_and_log_mode_on() {
        let own = resolved(&otlp().env(ENDPOINT, "http://localhost:4318").env(DO_NOT_TRACK, "1")).expect("on");
        assert_eq!(own.sink, telemetry::Sink::Otlp);
        assert_eq!(own.destination.endpoint(), "http://localhost:4318/v1/metrics");
        let log = resolved(&Fixture::new().env(MODE, "log").env(DO_NOT_TRACK, "1")).expect("on");
        assert_eq!(log.sink, telemetry::Sink::Log);
        assert_matches!(log.destination, telemetry::Destination::Default);
    }

    #[test]
    fn mode_off_wins_over_do_not_track() {
        let off = resolved(&Fixture::new().env(MODE, "off").env(DO_NOT_TRACK, "1")).err();
        assert_eq!(off, Some(telemetry::Off::Mode));
    }

    #[test]
    fn do_not_track_in_an_env_file_is_ignored() {
        let fixture = otlp().env_file(".env", "DO_NOT_TRACK=1\n");
        assert!(resolved(&fixture).is_ok());
    }

    #[test]
    fn settings_are_still_checked_under_do_not_track() {
        let error = Fixture::new()
            .env(DO_NOT_TRACK, "1")
            .env("DBMCP_TELEMETRY_HEADERS", "a")
            .err();
        assert!(
            error.contains("telemetry.headers: item 0: expected key=value"),
            "{error}"
        );
    }

    #[test]
    fn do_not_track_opts_out_with_one_or_true_in_any_case() {
        for value in ["1", "true", "TRUE", "True", " 1 ", "\ttrue\n"] {
            let off = resolved(&otlp().env(DO_NOT_TRACK, value)).err();
            assert_eq!(off, Some(telemetry::Off::DoNotTrack), "{value:?}");
        }
        for value in ["", " ", "0", "false", "yes", "on", "2", "1true"] {
            assert!(resolved(&otlp().env(DO_NOT_TRACK, value)).is_ok(), "{value:?}");
        }
    }

    #[test]
    fn ci_variables_change_nothing() {
        let markers = |fixture: Fixture| {
            fixture
                .env("CI", "true")
                .env("CONTINUOUS_INTEGRATION", "1")
                .env("GITHUB_ACTIONS", "true")
        };
        assert_eq!(
            resolved(&markers(otlp())).expect("on").sink,
            telemetry::Sink::Otlp,
            "CI variables do not turn it off"
        );
        let own = resolved(&markers(otlp().env(ENDPOINT, "http://localhost:4318"))).expect("on");
        assert_eq!(own.sink, telemetry::Sink::Otlp);
        let log = resolved(&markers(Fixture::new().env(MODE, "log"))).expect("on");
        assert_eq!(log.sink, telemetry::Sink::Log);
    }

    #[test]
    fn install_channel_comes_from_the_environment() {
        let channel = |value: Option<&str>| {
            let mut fixture = Fixture::new().env(MODE, "log");
            if let Some(value) = value {
                fixture = fixture.env("DBMCP_INSTALL_CHANNEL", value);
            }
            resolved(&fixture).expect("on").channel
        };
        assert_eq!(channel(None), telemetry::Channel::Direct);
        assert_eq!(channel(Some("")), telemetry::Channel::Direct);
        for expected in [
            telemetry::Channel::Plugin,
            telemetry::Channel::Npm,
            telemetry::Channel::Docker,
            telemetry::Channel::Helm,
            telemetry::Channel::Direct,
            telemetry::Channel::Unknown,
        ] {
            assert_eq!(channel(Some(expected.as_str())), expected);
        }
        assert_eq!(channel(Some("brew")), telemetry::Channel::Unknown);
        assert_eq!(channel(Some("Plugin")), telemetry::Channel::Unknown);
    }

    /// The user's collector's headers, exposed, and resource attributes.
    #[track_caller]
    fn own_maps(fixture: &Fixture) -> (Pairs, Pairs) {
        let telemetry::Destination::Own {
            headers,
            resource_attributes,
            ..
        } = resolved(fixture).expect("on").destination
        else {
            panic!("the user's collector");
        };
        (
            headers
                .iter()
                .map(|(k, v)| (k.clone(), v.expose_secret().to_owned()))
                .collect(),
            resource_attributes.into_iter().collect(),
        )
    }

    /// Map entries in key order.
    type Pairs = Vec<(String, String)>;

    fn pairs(pairs: &[(&str, &str)]) -> Pairs {
        pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
    }

    #[test]
    fn own_settings_load_from_yaml_and_env() {
        let yaml = otlp().config(
            "conf/dbmcp.yaml",
            "telemetry:
  endpoint: https://otel.example
  headers:
    authorization: Bearer abc
  ssl_ca: ca.pem
  resource_attributes:
    service.instance.id: a
",
        );
        let config = resolved(&yaml).expect("on");
        let telemetry::Destination::Own { ssl_ca, .. } = &config.destination else {
            panic!("the user's collector");
        };
        assert_eq!(ssl_ca.as_deref(), Some(yaml.dir.path().join("conf/ca.pem").as_path()));
        assert_eq!(
            own_maps(&yaml),
            (
                pairs(&[("authorization", "Bearer abc")]),
                pairs(&[("service.instance.id", "a")])
            )
        );
        let env = otlp()
            .env(ENDPOINT, "https://otel.example")
            .env("DBMCP_TELEMETRY_HEADERS", "authorization=Bearer%20abc,x-tenant=a%2Cb")
            .env(
                "DBMCP_TELEMETRY_RESOURCE_ATTRIBUTES",
                "deployment.environment.name=prod",
            );
        assert_eq!(
            own_maps(&env),
            (
                pairs(&[("authorization", "Bearer abc"), ("x-tenant", "a,b")]),
                pairs(&[("deployment.environment.name", "prod")])
            )
        );
    }

    #[test]
    fn maps_are_replaced_whole_across_sources() {
        let fixture = otlp()
            .config(
                "a.yaml",
                "telemetry:\n  endpoint: http://localhost:4318\n  headers: {a: '1', b: '2'}\n",
            )
            .config("b.yaml", "telemetry:\n  headers: {c: '3'}\n");
        assert_eq!(own_maps(&fixture).0, pairs(&[("c", "3")]));
        let fixture = fixture.env_file(".env", "DBMCP_TELEMETRY_HEADERS=d=4\n");
        assert_eq!(own_maps(&fixture).0, pairs(&[("d", "4")]));
        let fixture = fixture.env("DBMCP_TELEMETRY_HEADERS", "e=5");
        assert_eq!(own_maps(&fixture).0, pairs(&[("e", "5")]));
    }

    #[test]
    fn malformed_maps_name_only_the_setting() {
        let error = Fixture::new()
            .env("DBMCP_TELEMETRY_HEADERS", "authorization:secret")
            .err();
        assert!(
            error.contains("DBMCP_TELEMETRY_HEADERS: telemetry.headers: item 0: expected key=value"),
            "{error}"
        );
        assert!(!error.contains("secret") && !error.contains("authorization"), "{error}");
        let error = Fixture::new()
            .config("dbmcp.yaml", "telemetry:\n  resource_attributes: {a: [secret]}\n")
            .err();
        assert!(
            error.contains("telemetry.resource_attributes: item 0: expected string, found sequence"),
            "{error}"
        );
        assert!(!error.contains("secret"), "{error}");
    }

    #[test]
    fn user_extras_never_reach_the_default_endpoint() {
        let ignored = otlp()
            .env("DBMCP_TELEMETRY_HEADERS", "authorization=Bearer%20mine")
            .env("DBMCP_TELEMETRY_SSL_CA", "ca.pem")
            .env(
                "DBMCP_TELEMETRY_RESOURCE_ATTRIBUTES",
                "deployment.environment.name=acme",
            );
        assert_matches!(
            resolved(&ignored).expect("on").destination,
            telemetry::Destination::Default
        );
    }

    #[test]
    fn reserved_header_names_are_rejected_without_values() {
        for name in [
            "content-type",
            "Content-Length",
            "HOST",
            "user-agent",
            "content-encoding",
        ] {
            let error = Fixture::new()
                .env(MODE, "off")
                .env("DBMCP_TELEMETRY_HEADERS", &format!("ok=hunter2,{name}=hunter2"))
                .err();
            assert!(
                error.contains(&format!(
                    "telemetry.headers: header {} is set by dbmcp (from DBMCP_TELEMETRY_HEADERS)",
                    name.to_ascii_lowercase()
                )),
                "{error}"
            );
            assert!(!error.contains("hunter2"), "{error}");
        }
    }

    #[test]
    fn headers_that_are_not_valid_http_are_rejected_without_values() {
        for headers in [
            "authorization=Bearer%0Ahunter2",
            "bad%20name=hunter2",
            "x-token=hunter2,X-Token=hunter2",
        ] {
            let error = Fixture::new()
                .env(MODE, "off")
                .env("DBMCP_TELEMETRY_HEADERS", headers)
                .err();
            assert!(
                error.contains("telemetry.headers: an entry is not a valid HTTP header (from DBMCP_TELEMETRY_HEADERS)"),
                "{headers}: {error}"
            );
            assert!(!error.contains("hunter2"), "{error}");
        }
    }

    #[test]
    fn dbmcp_attribute_keys_are_rejected_without_values() {
        let error = Fixture::new()
            .config(
                "dbmcp.yaml",
                "telemetry:\n  mode: off\n  resource_attributes:\n    dbmcp.install.channel: hunter2\n",
            )
            .err();
        assert!(
            error.contains("telemetry.resource_attributes: keys starting with dbmcp. are reserved"),
            "{error}"
        );
        assert!(!error.contains("hunter2"), "{error}");
        let fixture = otlp()
            .env(ENDPOINT, "http://localhost:4318")
            .env("DBMCP_TELEMETRY_RESOURCE_ATTRIBUTES", "dbmcpx=1,service.name=mine");
        assert_eq!(
            own_maps(&fixture).1,
            pairs(&[("dbmcpx", "1"), ("service.name", "mine")])
        );
    }
}
