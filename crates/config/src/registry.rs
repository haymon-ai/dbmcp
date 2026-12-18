//! The setting table: each setting's YAML key, env name, and value kind.
//!
//! Every setting is one constant here, and the loader reads it through that
//! constant, so a misspelt setting is a compile error. Env names are
//! hand-picked, not derived from key paths. Every leaf setting has at most
//! one name and every name maps to exactly one setting; a YAML-only setting
//! has none. The [`Kind`] carries
//! every rule a value must meet: integer ranges, enum choices, and path
//! rules are stated here and nowhere else, and [`Kind::check`] applies them
//! to values from every source.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use serde_saphyr::{Location, Spanned};

use crate::choices;
use crate::node::Node;
use crate::rules::{self, Rule};
use dbmcp_types::source;

/// Env var naming the YAML config files; a loader input, not a setting.
pub const CONFIG_FILE_VAR: &str = "DBMCP_CONFIG_FILE";

/// Env var naming the env files; a loader input, not a setting.
pub const ENV_FILE_VAR: &str = "DBMCP_ENV_FILE";

/// Env var naming the install channel; read by the loader, not a setting.
pub(crate) const INSTALL_CHANNEL_VAR: &str = "DBMCP_INSTALL_CHANNEL";

/// Console Do Not Track opt-out; read by the loader, not a setting.
pub(crate) const DO_NOT_TRACK_VAR: &str = "DO_NOT_TRACK";

/// One setting: its dotted YAML key path, env var name, and value kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Setting {
    /// Dotted YAML key path, e.g. `source.host`.
    pub path: &'static str,
    /// Env var name, e.g. `DBMCP_SOURCE_HOST`; `None` for a YAML-only setting.
    pub env: Option<&'static str>,
    /// How the value is cast and checked.
    pub kind: Kind,
}

impl Setting {
    /// Returns whether each source has its own value: a `source`, `privacy` or `ssh` setting.
    ///
    /// A `sources:` entry may set any of these but `privacy.model`, which
    /// the root alone sets and every entry takes.
    pub(crate) fn per_source(self) -> bool {
        ["source.", "privacy.", "ssh."]
            .iter()
            .any(|section| self.path.starts_with(section))
    }
}

/// The type of a setting's value, with the rules the loader applies when casting it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A string.
    Text,
    /// A boolean (`ParseBool` set for text).
    Bool,
    /// A decimal integer in `min..=max`.
    Int {
        /// Smallest accepted value.
        min: u64,
        /// Largest accepted value.
        max: u64,
    },
    /// A kebab-case enum value, one of `choices`.
    Enum {
        /// Accepted names, in the order error messages list them.
        choices: &'static [&'static str],
    },
    /// A YAML sequence, or comma-separated text.
    List {
        /// Accepted item names, when items are enum values.
        choices: Option<&'static [&'static str]>,
    },
    /// A filesystem path.
    ///
    /// Values from a config or env file expand `~` and resolve against that
    /// file's directory. Process env values stay as given unless
    /// `home_from_env` is set, in which case a leading `~` expands too.
    Path {
        /// Expand `~` in process env values as well.
        home_from_env: bool,
    },
    /// The `privacy.rules` map of named column rules (YAML only).
    Rules,
    /// A string-to-string map: a YAML mapping, or `k=v,k=v` text.
    ///
    /// Each key and value of the text form is trimmed and percent-decoded.
    /// The winning source's map replaces lower ones whole.
    Map,
}

/// A raw setting value: process env or env-file text, or a YAML node.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Raw<'a> {
    /// Text from the process env.
    Text(&'a str),
    /// Text from an env file.
    EnvFile {
        /// The value.
        text: &'a str,
        /// The env file's directory, which relative paths resolve against.
        dir: &'a Path,
    },
    /// A YAML value; strings are cast like env text.
    Node {
        /// The value.
        node: &'a Node,
        /// The config file's directory, which relative paths resolve against.
        dir: &'a Path,
    },
}

/// A setting value that passed its [`Kind`]'s checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Value {
    /// A [`Kind::Text`] value.
    Text(String),
    /// A [`Kind::Path`] value, resolved by where it was found.
    Path(PathBuf),
    /// A [`Kind::Bool`] value.
    Bool(bool),
    /// A [`Kind::Int`] value, within its range.
    Int(u64),
    /// A [`Kind::Enum`] value, one of its choices.
    Choice(&'static str),
    /// A [`Kind::List`] value, each item one of its choices if any.
    List(Vec<String>),
    /// A [`Kind::Rules`] value, in file order.
    Rules(Vec<Rule>),
    /// A [`Kind::Map`] value.
    Map(BTreeMap<String, String>),
}

impl Kind {
    /// Casts `raw` to this kind and checks it against the kind's rules.
    ///
    /// Returns `Ok(None)` for an unset value: YAML `null`, or empty text at
    /// an integer, boolean, list, or map. YAML strings are cast like env text;
    /// list text is split on commas. Paths are resolved by their
    /// [`Kind::Path`] rule, expanding `~` against `home`.
    ///
    /// # Errors
    ///
    /// Returns a value-free reason when `raw` has the wrong type, is out of
    /// range, is not an accepted choice, or carries an unsupported YAML tag.
    pub(crate) fn check(self, raw: Raw<'_>, home: Option<&Path>) -> Result<Option<Value>, String> {
        let node = match raw {
            Raw::Node { node, .. } => Some(node),
            Raw::Text(_) | Raw::EnvFile { .. } => None,
        };
        let text = match (raw, node) {
            (_, Some(Node::Null)) => return Ok(None),
            (_, Some(Node::Unsupported(tag))) => return Err(unsupported_tag(tag)),
            (Raw::Text(text) | Raw::EnvFile { text, .. }, _) => Some(text),
            (_, Some(Node::Str(text))) => Some(text.as_str()),
            _ => None,
        };
        if text == Some("") && matches!(self, Self::Int { .. } | Self::Bool | Self::List { .. } | Self::Map) {
            return Ok(None);
        }
        let found = || node.map_or("string", Node::kind);
        let value = match self {
            Self::Text => Value::Text(
                text.ok_or_else(|| format!("expected string, found {}", found()))?
                    .to_owned(),
            ),
            Self::Path { home_from_env } => {
                let path = Path::new(text.ok_or_else(|| format!("expected string, found {}", found()))?);
                Value::Path(match raw {
                    // An empty value stays empty so the section's checks still see it.
                    _ if path.is_empty() => PathBuf::new(),
                    Raw::Node { dir, .. } | Raw::EnvFile { dir, .. } => resolve_in_file(path, dir, home),
                    Raw::Text(_) if home_from_env => expand_tilde(path, home),
                    Raw::Text(_) => path.to_path_buf(),
                })
            }
            Self::Bool => match (node, text) {
                (Some(Node::Bool(value)), _) => Value::Bool(*value),
                (_, Some(text)) => {
                    Value::Bool(parse_bool(text).ok_or_else(|| format!("{EXPECTED_BOOL}, found {}", found()))?)
                }
                _ => return Err(format!("{EXPECTED_BOOL}, found {}", found())),
            },
            Self::Int { min, max } => {
                let value = match (node, text) {
                    (Some(Node::Int(value)), _) => {
                        u64::try_from(*value).map_err(|_| format!("must be at least {min}"))?
                    }
                    (Some(Node::UInt(value)), _) => *value,
                    (_, Some(text)) => text.parse().map_err(|_| format!("{EXPECTED_INT}, found {}", found()))?,
                    _ => return Err(format!("{EXPECTED_INT}, found {}", found())),
                };
                if value < min {
                    return Err(format!("must be at least {min}"));
                }
                if value > max {
                    return Err(format!("must be at most {max}"));
                }
                Value::Int(value)
            }
            Self::Enum { choices } => {
                let text = text.ok_or_else(|| format!("expected string, found {}", found()))?;
                Value::Choice(choose(choices, text)?)
            }
            Self::Rules => match node {
                Some(Node::Map(entries)) => Value::Rules(rules::cast(entries)?),
                _ => return Err(format!("expected mapping, found {}", found())),
            },
            Self::Map => match (node, text) {
                (Some(Node::Map(entries)), _) => Value::Map(cast_map(entries)?),
                (_, Some(text)) => Value::Map(parse_map(text)?),
                _ => return Err(format!("expected mapping or string, found {}", found())),
            },
            Self::List { choices } => {
                let items: Vec<&str> = match (node, text) {
                    (Some(Node::Seq(items)), _) => items
                        .iter()
                        .enumerate()
                        .map(|(i, item)| match &item.value {
                            Node::Str(text) => Ok(text.as_str()),
                            Node::Unsupported(tag) => Err(format!("item {i}: {}", unsupported_tag(tag))),
                            other => Err(format!("item {i}: expected string, found {}", other.kind())),
                        })
                        .collect::<Result<_, _>>()?,
                    (_, Some(text)) => {
                        let items: Vec<&str> = text.split(',').map(str::trim).collect();
                        if items.iter().any(|item| item.is_empty()) {
                            return Err("empty item in comma-separated list".into());
                        }
                        items
                    }
                    _ => return Err(format!("expected string or sequence, found {}", found())),
                };
                if let Some(choices) = choices {
                    for (i, item) in items.iter().enumerate() {
                        choose(choices, item).map_err(|reason| format!("item {i}: {reason}"))?;
                    }
                }
                Value::List(items.into_iter().map(str::to_owned).collect())
            }
        };
        Ok(Some(value))
    }
}

/// Casts a YAML mapping of strings to a map.
///
/// Errors name the entry's position, never its key or value.
fn cast_map(entries: &IndexMap<String, (Location, Spanned<Node>)>) -> Result<BTreeMap<String, String>, String> {
    let mut map = BTreeMap::new();
    for (i, (key, (_, value))) in entries.iter().enumerate() {
        let value = match &value.value {
            Node::Str(value) => value.clone(),
            Node::Unsupported(tag) => return Err(format!("item {i}: {}", unsupported_tag(tag))),
            other => return Err(format!("item {i}: expected string, found {}", other.kind())),
        };
        if key.is_empty() {
            return Err(format!("item {i}: empty key"));
        }
        map.insert(key.clone(), value);
    }
    Ok(map)
}

/// Parses `k=v,k=v` text, trimming and percent-decoding each key and value.
///
/// Errors name the item's position, never its text.
fn parse_map(text: &str) -> Result<BTreeMap<String, String>, String> {
    let mut map = BTreeMap::new();
    for (i, item) in text.split(',').enumerate() {
        if item.trim().is_empty() {
            return Err("empty item in comma-separated map".into());
        }
        let (key, value) = item
            .split_once('=')
            .ok_or_else(|| format!("item {i}: expected key=value"))?;
        let decode =
            |part: &str| percent_decode(part.trim()).ok_or_else(|| format!("item {i}: invalid percent-encoding"));
        let (key, value) = (decode(key)?, decode(value)?);
        if key.is_empty() {
            return Err(format!("item {i}: empty key"));
        }
        if map.insert(key, value).is_some() {
            return Err(format!("item {i}: repeats an earlier key"));
        }
    }
    Ok(map)
}

/// Percent-decodes `text`; `None` for a bad `%` escape or non-UTF-8 result.
fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let well_formed = bytes.iter().enumerate().all(|(i, byte)| {
        *byte != b'%'
            || bytes
                .get(i + 1..i + 3)
                .is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit))
    });
    if !well_formed {
        return None;
    }
    percent_encoding::percent_decode_str(text)
        .decode_utf8()
        .ok()
        .map(Into::into)
}

/// Returns the entry of `choices` equal to `text`.
fn choose(choices: &'static [&'static str], text: &str) -> Result<&'static str, String> {
    choices
        .iter()
        .find(|name| **name == text)
        .copied()
        .ok_or_else(|| format!("expected one of {}", choices.join(", ")))
}

/// Renders the value-free reason for a node tagged outside the YAML core schema.
pub(crate) fn unsupported_tag(tag: &str) -> String {
    format!("YAML tag {tag} is not supported")
}

/// What an integer setting expects; errors append `, found <type>`.
const EXPECTED_INT: &str = "expected non-negative integer";

/// What a boolean setting expects; errors append `, found <type>`.
const EXPECTED_BOOL: &str = "expected boolean (true/false/1/0/t/f)";

/// Parses a boolean the way Go's `strconv.ParseBool` does.
fn parse_bool(text: &str) -> Option<bool> {
    match text {
        "1" | "t" | "T" | "TRUE" | "true" | "True" => Some(true),
        "0" | "f" | "F" | "FALSE" | "false" | "False" => Some(false),
        _ => None,
    }
}

/// Resolves a path named in a file, or by a file list, against `dir`.
///
/// Expands a leading `~` against `home`, then joins a relative result to `dir`.
#[must_use]
pub(crate) fn resolve_in_file(path: &Path, dir: &Path, home: Option<&Path>) -> PathBuf {
    let path = expand_tilde(path, home);
    if path.is_relative() { dir.join(path) } else { path }
}

/// Expands a leading `~` path component against `home`.
///
/// Requires at least one component after `~`, so `~`, `~/` and `~user`
/// stay literal. Returns `path` unchanged when `home` is `None`.
#[must_use]
pub(crate) fn expand_tilde(path: &Path, home: Option<&Path>) -> PathBuf {
    let Some(home) = home else {
        return path.to_path_buf();
    };
    match path.strip_prefix("~") {
        Ok(rest) if rest.components().next().is_some() => {
            let mut expanded = home.to_path_buf();
            expanded.extend(rest.components());
            expanded
        }
        _ => path.to_path_buf(),
    }
}

const fn int(min: u64, max: u64) -> Kind {
    Kind::Int { min, max }
}

/// Returns the names in a [`crate::choices`] table, in order.
const fn names<T, const N: usize>(choices: &[(&'static str, T)]) -> [&'static str; N] {
    let mut names = [""; N];
    let mut i = 0;
    while i < N {
        names[i] = choices[i].0;
        i += 1;
    }
    names
}

const fn choice(choices: &'static [&'static str]) -> Kind {
    Kind::Enum { choices }
}

const TRANSPORT_NAMES: [&str; choices::TRANSPORT.len()] = names(choices::TRANSPORT);
const LOG_LEVEL_NAMES: [&str; choices::LOG_LEVEL.len()] = names(choices::LOG_LEVEL);
const SOURCE_BACKEND_NAMES: [&str; choices::SOURCE_BACKEND.len()] = names(choices::SOURCE_BACKEND);
pub(crate) const PRIVACY_OPERATOR_NAMES: [&str; choices::PRIVACY_OPERATOR.len()] = names(choices::PRIVACY_OPERATOR);
const PRIVACY_MODE_NAMES: [&str; choices::PRIVACY_MODE.len()] = names(choices::PRIVACY_MODE);
const PRIVACY_CATEGORY_NAMES: [&str; choices::PRIVACY_CATEGORY.len()] = names(choices::PRIVACY_CATEGORY);
const TELEMETRY_MODE_NAMES: [&str; choices::TELEMETRY_MODE.len()] = names(choices::TELEMETRY_MODE);
const STRICT_HOST_KEY_CHECKING_NAMES: [&str; choices::STRICT_HOST_KEY_CHECKING.len()] =
    names(choices::STRICT_HOST_KEY_CHECKING);

/// A list of free-form strings.
const LIST: Kind = Kind::List { choices: None };

/// A path whose process env values stay as given.
const FILE_PATH: Kind = Kind::Path { home_from_env: false };

/// A path whose process env values also expand `~`.
const HOME_PATH: Kind = Kind::Path { home_from_env: true };

const fn setting(path: &'static str, env: &'static str, kind: Kind) -> Setting {
    Setting {
        path,
        env: Some(env),
        kind,
    }
}

/// A setting set only in config files, for values with no sensible env form.
const fn yaml_only(path: &'static str, kind: Kind) -> Setting {
    Setting { path, env: None, kind }
}

/// `transport` / `DBMCP_TRANSPORT`.
pub const TRANSPORT: Setting = setting("transport", "DBMCP_TRANSPORT", choice(&TRANSPORT_NAMES));
/// `log_level` / `DBMCP_LOG_LEVEL`.
pub const LOG_LEVEL: Setting = setting("log_level", "DBMCP_LOG_LEVEL", choice(&LOG_LEVEL_NAMES));
/// `source.backend` / `DBMCP_SOURCE_BACKEND`.
pub const SOURCE_BACKEND: Setting = setting("source.backend", "DBMCP_SOURCE_BACKEND", choice(&SOURCE_BACKEND_NAMES));
/// `source.host` / `DBMCP_SOURCE_HOST`.
pub const SOURCE_HOST: Setting = setting("source.host", "DBMCP_SOURCE_HOST", Kind::Text);
/// `source.port` / `DBMCP_SOURCE_PORT`.
pub const SOURCE_PORT: Setting = setting("source.port", "DBMCP_SOURCE_PORT", int(0, u16::MAX as u64));
/// `source.user` / `DBMCP_SOURCE_USER`.
pub const SOURCE_USER: Setting = setting("source.user", "DBMCP_SOURCE_USER", Kind::Text);
/// `source.password` / `DBMCP_SOURCE_PASSWORD`.
pub const SOURCE_PASSWORD: Setting = setting("source.password", "DBMCP_SOURCE_PASSWORD", Kind::Text);
/// `source.database` / `DBMCP_SOURCE_DATABASE`.
pub const SOURCE_DATABASE: Setting = setting("source.database", "DBMCP_SOURCE_DATABASE", Kind::Text);
/// `source.charset` / `DBMCP_SOURCE_CHARSET`.
pub const SOURCE_CHARSET: Setting = setting("source.charset", "DBMCP_SOURCE_CHARSET", Kind::Text);
/// `source.ssl` / `DBMCP_SOURCE_SSL`.
pub const SOURCE_SSL: Setting = setting("source.ssl", "DBMCP_SOURCE_SSL", Kind::Bool);
/// `source.ssl_ca` / `DBMCP_SOURCE_SSL_CA`.
pub const SOURCE_SSL_CA: Setting = setting("source.ssl_ca", "DBMCP_SOURCE_SSL_CA", FILE_PATH);
/// `source.ssl_cert` / `DBMCP_SOURCE_SSL_CERT`.
pub const SOURCE_SSL_CERT: Setting = setting("source.ssl_cert", "DBMCP_SOURCE_SSL_CERT", FILE_PATH);
/// `source.ssl_key` / `DBMCP_SOURCE_SSL_KEY`.
pub const SOURCE_SSL_KEY: Setting = setting("source.ssl_key", "DBMCP_SOURCE_SSL_KEY", FILE_PATH);
/// `source.ssl_verify_cert` / `DBMCP_SOURCE_SSL_VERIFY_CERT`.
pub const SOURCE_SSL_VERIFY_CERT: Setting =
    setting("source.ssl_verify_cert", "DBMCP_SOURCE_SSL_VERIFY_CERT", Kind::Bool);
/// `source.readonly` / `DBMCP_SOURCE_READONLY`.
pub const SOURCE_READONLY: Setting = setting("source.readonly", "DBMCP_SOURCE_READONLY", Kind::Bool);
/// `source.max_pool_size` / `DBMCP_SOURCE_MAX_POOL_SIZE`.
pub const SOURCE_MAX_POOL_SIZE: Setting = setting(
    "source.max_pool_size",
    "DBMCP_SOURCE_MAX_POOL_SIZE",
    int(1, u32::MAX as u64),
);
/// `source.connection_timeout` / `DBMCP_SOURCE_CONNECTION_TIMEOUT`.
pub const SOURCE_CONNECTION_TIMEOUT: Setting = setting(
    "source.connection_timeout",
    "DBMCP_SOURCE_CONNECTION_TIMEOUT",
    int(1, u64::MAX),
);
/// `source.query_timeout` / `DBMCP_SOURCE_QUERY_TIMEOUT`.
pub const SOURCE_QUERY_TIMEOUT: Setting =
    setting("source.query_timeout", "DBMCP_SOURCE_QUERY_TIMEOUT", int(0, u64::MAX));
/// `source.max_query_timeout` / `DBMCP_SOURCE_MAX_QUERY_TIMEOUT`.
pub const SOURCE_MAX_QUERY_TIMEOUT: Setting = setting(
    "source.max_query_timeout",
    "DBMCP_SOURCE_MAX_QUERY_TIMEOUT",
    int(0, u64::MAX),
);
/// `source.page_size` / `DBMCP_SOURCE_PAGE_SIZE`.
pub const SOURCE_PAGE_SIZE: Setting = setting(
    "source.page_size",
    "DBMCP_SOURCE_PAGE_SIZE",
    int(1, source::Config::MAX_PAGE_SIZE as u64),
);
/// `source.max_cell_chars` / `DBMCP_SOURCE_MAX_CELL_CHARS`.
pub const SOURCE_MAX_CELL_CHARS: Setting = setting(
    "source.max_cell_chars",
    "DBMCP_SOURCE_MAX_CELL_CHARS",
    int(0, usize::MAX as u64),
);
/// `source.max_response_chars` / `DBMCP_SOURCE_MAX_RESPONSE_CHARS`.
pub const SOURCE_MAX_RESPONSE_CHARS: Setting = setting(
    "source.max_response_chars",
    "DBMCP_SOURCE_MAX_RESPONSE_CHARS",
    int(0, usize::MAX as u64),
);
/// `http.host` / `DBMCP_HTTP_HOST`.
pub const HTTP_HOST: Setting = setting("http.host", "DBMCP_HTTP_HOST", Kind::Text);
/// `http.port` / `DBMCP_HTTP_PORT`.
pub const HTTP_PORT: Setting = setting("http.port", "DBMCP_HTTP_PORT", int(0, u16::MAX as u64));
/// `http.allowed_origins` / `DBMCP_HTTP_ALLOWED_ORIGINS`.
pub const HTTP_ALLOWED_ORIGINS: Setting = setting("http.allowed_origins", "DBMCP_HTTP_ALLOWED_ORIGINS", LIST);
/// `http.allowed_hosts` / `DBMCP_HTTP_ALLOWED_HOSTS`.
pub const HTTP_ALLOWED_HOSTS: Setting = setting("http.allowed_hosts", "DBMCP_HTTP_ALLOWED_HOSTS", LIST);
/// `http.auth_token` / `DBMCP_HTTP_AUTH_TOKEN`.
pub const HTTP_AUTH_TOKEN: Setting = setting("http.auth_token", "DBMCP_HTTP_AUTH_TOKEN", Kind::Text);
/// `http.allow_unauthenticated` / `DBMCP_HTTP_DANGEROUSLY_ALLOW_UNAUTHENTICATED`.
pub const HTTP_ALLOW_UNAUTHENTICATED: Setting = setting(
    "http.allow_unauthenticated",
    "DBMCP_HTTP_DANGEROUSLY_ALLOW_UNAUTHENTICATED",
    Kind::Bool,
);
/// `privacy.mode` / `DBMCP_PRIVACY_MODE`.
pub const PRIVACY_MODE: Setting = setting("privacy.mode", "DBMCP_PRIVACY_MODE", choice(&PRIVACY_MODE_NAMES));
/// `privacy.operator` / `DBMCP_PRIVACY_OPERATOR`.
pub const PRIVACY_OPERATOR: Setting = setting(
    "privacy.operator",
    "DBMCP_PRIVACY_OPERATOR",
    choice(&PRIVACY_OPERATOR_NAMES),
);
/// `privacy.key` / `DBMCP_PRIVACY_KEY`.
pub const PRIVACY_KEY: Setting = setting("privacy.key", "DBMCP_PRIVACY_KEY", Kind::Text);
/// `privacy.categories` / `DBMCP_PRIVACY_CATEGORIES`.
pub const PRIVACY_CATEGORIES: Setting = setting(
    "privacy.categories",
    "DBMCP_PRIVACY_CATEGORIES",
    Kind::List {
        choices: Some(&PRIVACY_CATEGORY_NAMES),
    },
);
/// `privacy.model` / `DBMCP_PRIVACY_MODEL`.
pub const PRIVACY_MODEL: Setting = setting("privacy.model", "DBMCP_PRIVACY_MODEL", FILE_PATH);
/// `privacy.rules` (YAML only).
pub const PRIVACY_RULES: Setting = yaml_only("privacy.rules", Kind::Rules);
/// `ssh.host` / `DBMCP_SSH_HOST`.
pub const SSH_HOST: Setting = setting("ssh.host", "DBMCP_SSH_HOST", Kind::Text);
/// `ssh.port` / `DBMCP_SSH_PORT`.
pub const SSH_PORT: Setting = setting("ssh.port", "DBMCP_SSH_PORT", int(1, u16::MAX as u64));
/// `ssh.user` / `DBMCP_SSH_USER`.
pub const SSH_USER: Setting = setting("ssh.user", "DBMCP_SSH_USER", Kind::Text);
/// `ssh.password` / `DBMCP_SSH_PASSWORD`.
pub const SSH_PASSWORD: Setting = setting("ssh.password", "DBMCP_SSH_PASSWORD", Kind::Text);
/// `ssh.key` / `DBMCP_SSH_KEY`.
pub const SSH_KEY: Setting = setting("ssh.key", "DBMCP_SSH_KEY", HOME_PATH);
/// `ssh.key_passphrase` / `DBMCP_SSH_KEY_PASSPHRASE`.
pub const SSH_KEY_PASSPHRASE: Setting = setting("ssh.key_passphrase", "DBMCP_SSH_KEY_PASSPHRASE", Kind::Text);
/// `ssh.known_hosts` / `DBMCP_SSH_KNOWN_HOSTS`.
pub const SSH_KNOWN_HOSTS: Setting = setting("ssh.known_hosts", "DBMCP_SSH_KNOWN_HOSTS", HOME_PATH);
/// `ssh.strict_host_key_checking` / `DBMCP_SSH_STRICT_HOST_KEY_CHECKING`.
pub const SSH_STRICT_HOST_KEY_CHECKING: Setting = setting(
    "ssh.strict_host_key_checking",
    "DBMCP_SSH_STRICT_HOST_KEY_CHECKING",
    choice(&STRICT_HOST_KEY_CHECKING_NAMES),
);
/// `ssh.keepalive_interval` / `DBMCP_SSH_KEEPALIVE_INTERVAL`.
pub const SSH_KEEPALIVE_INTERVAL: Setting = setting(
    "ssh.keepalive_interval",
    "DBMCP_SSH_KEEPALIVE_INTERVAL",
    int(0, u64::MAX),
);
/// `ssh.local_port` / `DBMCP_SSH_LOCAL_PORT`.
pub const SSH_LOCAL_PORT: Setting = setting("ssh.local_port", "DBMCP_SSH_LOCAL_PORT", int(1, u16::MAX as u64));
/// `telemetry.mode` / `DBMCP_TELEMETRY_MODE`.
pub const TELEMETRY_MODE: Setting = setting("telemetry.mode", "DBMCP_TELEMETRY_MODE", choice(&TELEMETRY_MODE_NAMES));
/// `telemetry.endpoint` / `DBMCP_TELEMETRY_ENDPOINT`.
pub const TELEMETRY_ENDPOINT: Setting = setting("telemetry.endpoint", "DBMCP_TELEMETRY_ENDPOINT", Kind::Text);
/// `telemetry.headers` / `DBMCP_TELEMETRY_HEADERS`.
pub const TELEMETRY_HEADERS: Setting = setting("telemetry.headers", "DBMCP_TELEMETRY_HEADERS", Kind::Map);
/// `telemetry.ssl_ca` / `DBMCP_TELEMETRY_SSL_CA`.
pub const TELEMETRY_SSL_CA: Setting = setting("telemetry.ssl_ca", "DBMCP_TELEMETRY_SSL_CA", FILE_PATH);
/// `telemetry.resource_attributes` / `DBMCP_TELEMETRY_RESOURCE_ATTRIBUTES`.
pub const TELEMETRY_RESOURCE_ATTRIBUTES: Setting = setting(
    "telemetry.resource_attributes",
    "DBMCP_TELEMETRY_RESOURCE_ATTRIBUTES",
    Kind::Map,
);

/// Every setting, in documentation order.
pub const SETTINGS: &[Setting] = &[
    TRANSPORT,
    LOG_LEVEL,
    SOURCE_BACKEND,
    SOURCE_HOST,
    SOURCE_PORT,
    SOURCE_USER,
    SOURCE_PASSWORD,
    SOURCE_DATABASE,
    SOURCE_CHARSET,
    SOURCE_SSL,
    SOURCE_SSL_CA,
    SOURCE_SSL_CERT,
    SOURCE_SSL_KEY,
    SOURCE_SSL_VERIFY_CERT,
    SOURCE_READONLY,
    SOURCE_MAX_POOL_SIZE,
    SOURCE_CONNECTION_TIMEOUT,
    SOURCE_QUERY_TIMEOUT,
    SOURCE_MAX_QUERY_TIMEOUT,
    SOURCE_PAGE_SIZE,
    SOURCE_MAX_CELL_CHARS,
    SOURCE_MAX_RESPONSE_CHARS,
    HTTP_HOST,
    HTTP_PORT,
    HTTP_ALLOWED_ORIGINS,
    HTTP_ALLOWED_HOSTS,
    HTTP_AUTH_TOKEN,
    HTTP_ALLOW_UNAUTHENTICATED,
    PRIVACY_MODE,
    PRIVACY_OPERATOR,
    PRIVACY_KEY,
    PRIVACY_CATEGORIES,
    PRIVACY_MODEL,
    PRIVACY_RULES,
    SSH_HOST,
    SSH_PORT,
    SSH_USER,
    SSH_PASSWORD,
    SSH_KEY,
    SSH_KEY_PASSPHRASE,
    SSH_KNOWN_HOSTS,
    SSH_STRICT_HOST_KEY_CHECKING,
    SSH_KEEPALIVE_INTERVAL,
    SSH_LOCAL_PORT,
    TELEMETRY_MODE,
    TELEMETRY_ENDPOINT,
    TELEMETRY_HEADERS,
    TELEMETRY_SSL_CA,
    TELEMETRY_RESOURCE_ATTRIBUTES,
];

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn paths_and_env_names_are_unique() {
        let paths: HashSet<_> = SETTINGS.iter().map(|s| s.path).collect();
        let envs: Vec<_> = SETTINGS.iter().filter_map(|s| s.env).collect();
        let unique: HashSet<_> = envs.iter().collect();
        assert_eq!(paths.len(), SETTINGS.len(), "duplicate YAML path");
        assert_eq!(unique.len(), envs.len(), "duplicate env name");
    }

    #[test]
    fn env_names_use_the_dbmcp_prefix_and_skip_loader_inputs() {
        for env in SETTINGS.iter().filter_map(|s| s.env) {
            assert!(env.starts_with("DBMCP_"), "{env}");
            assert!(![CONFIG_FILE_VAR, ENV_FILE_VAR].contains(&env), "{env}");
        }
    }

    #[test]
    fn int_ranges_are_well_formed() {
        for setting in SETTINGS {
            if let Kind::Int { min, max } = setting.kind {
                assert!(min <= max, "{}", setting.path);
            }
        }
    }

    fn home() -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(r"C:\Users\deploy")
        } else {
            PathBuf::from("/home/deploy")
        }
    }

    /// The config file's directory in tests.
    fn dir() -> PathBuf {
        home().join("conf")
    }

    fn text(kind: Kind, text: &str) -> Result<Option<Value>, String> {
        kind.check(Raw::Text(text), Some(&home()))
    }

    fn env_file(kind: Kind, text: &str) -> Result<Option<Value>, String> {
        kind.check(Raw::EnvFile { text, dir: &dir() }, Some(&home()))
    }

    fn yaml_with(kind: Kind, yaml: &str, home: Option<&Path>) -> Result<Option<Value>, String> {
        let root = crate::node::parse(&format!("x: {yaml}\n")).expect("valid yaml");
        let Node::Map(entries) = root.value else {
            panic!("expected mapping");
        };
        kind.check(
            Raw::Node {
                node: &entries["x"].1.value,
                dir: &dir(),
            },
            home,
        )
    }

    fn yaml(kind: Kind, yaml: &str) -> Result<Option<Value>, String> {
        yaml_with(kind, yaml, Some(&home()))
    }

    const COLORS: Kind = choice(&["red", "green"]);

    #[test]
    fn text_is_cast_by_kind() {
        assert_eq!(text(int(0, 10), "7"), Ok(Some(Value::Int(7))));
        assert_eq!(
            text(int(0, u64::MAX), "18446744073709551615"),
            Ok(Some(Value::Int(u64::MAX)))
        );
        assert_eq!(
            text(LIST, " a , b"),
            Ok(Some(Value::List(vec!["a".into(), "b".into()])))
        );
        assert_eq!(text(COLORS, "red"), Ok(Some(Value::Choice("red"))));
        assert_eq!(text(FILE_PATH, "~/x"), Ok(Some(Value::Path("~/x".into()))));
    }

    #[test]
    fn bools_accept_the_parse_bool_set() {
        for (value, expected) in [
            ("1", true),
            ("t", true),
            ("T", true),
            ("TRUE", true),
            ("true", true),
            ("True", true),
            ("0", false),
            ("f", false),
            ("F", false),
            ("FALSE", false),
            ("false", false),
            ("False", false),
        ] {
            assert_eq!(text(Kind::Bool, value), Ok(Some(Value::Bool(expected))), "{value}");
        }
        assert_eq!(yaml(Kind::Bool, "\"0\""), Ok(Some(Value::Bool(false))));
        assert_eq!(yaml(Kind::Bool, "true"), Ok(Some(Value::Bool(true))));
    }

    #[test]
    fn yaml_strings_are_cast_like_text() {
        assert_eq!(yaml(int(0, 10), "\"5\""), Ok(Some(Value::Int(5))));
        assert_eq!(
            yaml(LIST, "\"a, b\""),
            Ok(Some(Value::List(vec!["a".into(), "b".into()])))
        );
        assert_eq!(
            yaml(LIST, "[a, b]"),
            Ok(Some(Value::List(vec!["a".into(), "b".into()])))
        );
        assert_eq!(yaml(Kind::Text, "\"1\""), Ok(Some(Value::Text("1".into()))));
    }

    #[test]
    fn empty_and_null_are_unset_except_empty_strings() {
        for kind in [int(0, 1), Kind::Bool, LIST] {
            assert_eq!(text(kind, ""), Ok(None), "{kind:?}");
            assert_eq!(yaml(kind, "\"\""), Ok(None), "{kind:?}");
        }
        for kind in [int(0, 1), Kind::Bool, LIST, Kind::Text, COLORS] {
            assert_eq!(yaml(kind, "~"), Ok(None), "{kind:?}");
        }
        assert_eq!(text(Kind::Text, ""), Ok(Some(Value::Text(String::new()))));
    }

    #[test]
    fn integers_are_checked_against_their_range() {
        assert_eq!(text(int(1, 500), "500"), Ok(Some(Value::Int(500))));
        assert_eq!(text(int(1, 500), "501"), Err("must be at most 500".into()));
        assert_eq!(text(int(1, 500), "0"), Err("must be at least 1".into()));
        assert_eq!(yaml(int(0, 9), "-5"), Err("must be at least 0".into()));
    }

    #[test]
    fn choices_are_checked_for_enums_and_list_items() {
        assert_eq!(text(COLORS, "blue"), Err("expected one of red, green".into()));
        let tags = Kind::List {
            choices: Some(&["a", "b"]),
        };
        assert_eq!(text(tags, "b,a"), Ok(Some(Value::List(vec!["b".into(), "a".into()]))));
        assert_eq!(text(tags, "a,c"), Err("item 1: expected one of a, b".into()));
    }

    #[test]
    fn errors_name_the_type_found_without_the_value() {
        let cases = [
            (
                text(int(0, 1), "-1-secret"),
                "expected non-negative integer, found string",
            ),
            (
                text(Kind::Bool, "yes"),
                "expected boolean (true/false/1/0/t/f), found string",
            ),
            (text(LIST, "a,,b"), "empty item in comma-separated list"),
            (yaml(int(0, 9), "1.0"), "expected non-negative integer, found float"),
            (
                yaml(Kind::Bool, "1"),
                "expected boolean (true/false/1/0/t/f), found integer",
            ),
            (yaml(Kind::Text, "[secret]"), "expected string, found sequence"),
            (yaml(COLORS, "1"), "expected string, found integer"),
            (yaml(LIST, "{a: b}"), "expected string or sequence, found mapping"),
            (yaml(LIST, "[a, 1]"), "item 1: expected string, found integer"),
        ];
        for (result, reason) in cases {
            assert_eq!(result, Err(reason.into()));
        }
    }

    #[test]
    fn every_config_field_has_a_setting() {
        // One row per leaf field of `Config` plus the top-level log level.
        assert_eq!(SETTINGS.len(), 49);
    }

    #[test]
    fn rules_cast_through_yaml() {
        assert_eq!(yaml(Kind::Rules, "~"), Ok(None));
        assert_eq!(yaml(Kind::Rules, "{}"), Ok(Some(Value::Rules(Vec::new()))));
        assert_eq!(yaml(Kind::Rules, "[]"), Err("expected mapping, found sequence".into()));
        assert_eq!(yaml(Kind::Rules, "''"), Err("expected mapping, found string".into()));
        assert_eq!(
            yaml(Kind::Rules, "!reset {}"),
            Err("YAML tag !reset is not supported".into())
        );
    }
    fn map(pairs: &[(&str, &str)]) -> Value {
        Value::Map(pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect())
    }

    #[test]
    fn maps_parse_from_text_and_yaml() {
        assert_eq!(
            text(Kind::Map, "a=1, b = x%2Cy "),
            Ok(Some(map(&[("a", "1"), ("b", "x,y")])))
        );
        assert_eq!(text(Kind::Map, "k%3D=v=w"), Ok(Some(map(&[("k=", "v=w")]))));
        assert_eq!(text(Kind::Map, "a="), Ok(Some(map(&[("a", "")]))));
        assert_eq!(env_file(Kind::Map, "a=1"), Ok(Some(map(&[("a", "1")]))));
        assert_eq!(
            yaml(Kind::Map, "{a: \"1\", b: x%2C}"),
            Ok(Some(map(&[("a", "1"), ("b", "x%2C")])))
        );
        assert_eq!(
            yaml(Kind::Map, "\"a=1,b=%20\""),
            Ok(Some(map(&[("a", "1"), ("b", " ")])))
        );
        assert_eq!(yaml(Kind::Map, "{}"), Ok(Some(map(&[]))));
        assert_eq!(text(Kind::Map, ""), Ok(None));
        assert_eq!(yaml(Kind::Map, "~"), Ok(None));
    }

    #[test]
    fn malformed_maps_name_the_reason_without_the_text() {
        let cases = [
            (text(Kind::Map, "secret"), "item 0: expected key=value"),
            (text(Kind::Map, "a=1,,b=2"), "empty item in comma-separated map"),
            (text(Kind::Map, "=secret"), "item 0: empty key"),
            (text(Kind::Map, "a=%zzsecret"), "item 0: invalid percent-encoding"),
            (text(Kind::Map, "a=%FFsecret"), "item 0: invalid percent-encoding"),
            (text(Kind::Map, "a=1,a=secret"), "item 1: repeats an earlier key"),
            (yaml(Kind::Map, "{a: 1}"), "item 0: expected string, found integer"),
            (
                yaml(Kind::Map, "{a: [secret]}"),
                "item 0: expected string, found sequence",
            ),
            (
                yaml(Kind::Map, "[secret]"),
                "expected mapping or string, found sequence",
            ),
            (
                yaml(Kind::Map, "{a: !x secret}"),
                "item 0: YAML tag !x is not supported",
            ),
        ];
        for (result, reason) in cases {
            assert_eq!(result, Err(reason.into()));
        }
    }

    fn path(result: Result<Option<Value>, String>) -> PathBuf {
        match result {
            Ok(Some(Value::Path(path))) => path,
            other => panic!("expected a path, got {other:?}"),
        }
    }

    #[test]
    fn paths_resolve_by_where_they_are_found() {
        let absolute = home().join("ca.pem");
        let cases = [
            (yaml(FILE_PATH, "certs/ca.pem"), dir().join("certs/ca.pem")),
            (yaml(FILE_PATH, "~/ca.pem"), home().join("ca.pem")),
            (yaml(FILE_PATH, &absolute.display().to_string()), absolute.clone()),
            (yaml_with(FILE_PATH, "~/ca.pem", None), dir().join("~/ca.pem")),
            (yaml(FILE_PATH, "\"\""), PathBuf::new()),
            (text(FILE_PATH, "certs/ca.pem"), PathBuf::from("certs/ca.pem")),
            (text(FILE_PATH, "~/ca.pem"), PathBuf::from("~/ca.pem")),
            (text(HOME_PATH, "~/.ssh/id"), home().join(".ssh").join("id")),
            (text(HOME_PATH, ""), PathBuf::new()),
            (env_file(FILE_PATH, "certs/ca.pem"), dir().join("certs/ca.pem")),
            (env_file(FILE_PATH, "~/ca.pem"), home().join("ca.pem")),
            (env_file(FILE_PATH, &absolute.display().to_string()), absolute),
            (env_file(FILE_PATH, ""), PathBuf::new()),
        ];
        for (i, (result, expected)) in cases.into_iter().enumerate() {
            assert_eq!(path(result), expected, "case {i}");
        }
    }

    fn expand(path: &str) -> PathBuf {
        expand_tilde(Path::new(path), Some(&home()))
    }

    #[test]
    fn expand_tilde_slash_prefix() {
        assert_eq!(expand("~/.ssh/id_ed25519"), home().join(".ssh").join("id_ed25519"));
    }

    #[test]
    fn expand_tilde_double_slash_stays_under_home() {
        assert_eq!(expand("~//.ssh/known_hosts"), home().join(".ssh").join("known_hosts"));
    }

    #[test]
    fn expand_tilde_leaves_bare_and_trailing_slash_literal() {
        assert_eq!(expand("~"), PathBuf::from("~"));
        assert_eq!(expand("~/"), PathBuf::from("~/"));
    }

    #[test]
    fn expand_tilde_leaves_tilde_user_literal() {
        assert_eq!(expand("~deploy/.ssh/id"), PathBuf::from("~deploy/.ssh/id"));
    }

    #[test]
    fn expand_tilde_leaves_non_tilde_paths_untouched() {
        assert_eq!(expand("keys/id"), PathBuf::from("keys/id"));
        assert_eq!(expand("a/~/b"), PathBuf::from("a/~/b"));
    }

    #[test]
    fn expand_tilde_without_home_is_literal() {
        assert_eq!(expand_tilde(Path::new("~/.ssh/id"), None), PathBuf::from("~/.ssh/id"));
    }

    #[cfg(windows)]
    #[test]
    fn expand_tilde_backslash_prefix_on_windows() {
        assert_eq!(expand(r"~\.ssh\id_ed25519"), home().join(".ssh").join("id_ed25519"));
        assert_eq!(expand(r"~\"), PathBuf::from(r"~\"));
    }

    #[cfg(not(windows))]
    #[test]
    fn expand_tilde_backslash_is_literal_off_windows() {
        assert_eq!(expand(r"~\.ssh\id"), PathBuf::from(r"~\.ssh\id"));
    }
}
