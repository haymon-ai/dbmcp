//! Reads every source, checks every setting value, and picks each winner.
//!
//! [`read`] is the loader's one entry point. It picks the env files
//! (`--env-file` list > process `DBMCP_ENV_FILE` list, see [`pick`]) and
//! reads them into the env layers (see [`layers`]), then picks the config
//! files (`--config-file` list > `DBMCP_CONFIG_FILE` list in the env layers'
//! setting view) and reads them, then the documents (see [`files`]). Each reader stops at the first broken file.
//!
//! [`check`] then takes the config files' structure errors from the config
//! schema and checks every set value with its [`Kind`]: each leaf of every
//! config file, each non-empty entry of every env file, and each non-empty
//! process env var, even values that lose to a higher source, are
//! overwritten by a later file, or sit in a section that is not active.
//! Path values come out resolved: config and env file paths against their
//! own file's directory. Every failure is an [`InputError`]; when there are
//! none, [`Settings`] holds each setting's winning value and its
//! [`Source`]: the env layers' setting view (see [`layers::candidates`])
//! > the last config file setting it.
//!
//! `sources:` entries are checked from config files alone, then filled from the root's winners.
//!
//! [`Kind`]: crate::registry::Kind
//! [`files`]: super::files

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use dbmcp_env::{EnvFile, Layers};
use dbmcp_types::Transport;

use super::files::ConfigFiles;
use super::pick::FileKind;
use super::{layers, pick};
use crate::choices;
use crate::error::{InputError, LoadErrorKind};
use crate::loader::choose;
use crate::options::LoadOptions;
use crate::registry::{CONFIG_FILE_VAR, ENV_FILE_VAR, Kind, Raw, SETTINGS, Setting, TRANSPORT, Value};
use crate::schema::Compiled;
use crate::source::Source;

impl InputError {
    /// Orders errors by config file, then env file, then process env.
    ///
    /// Files rank by their position in `files` or `layers`.
    fn order(&self, files: &ConfigFiles, layers: &Layers<'_>) -> (u8, usize, u64, u64, &str) {
        match &self.from {
            Source::File { path, line, column } => (0, files.position(path).unwrap_or(0), *line, *column, &self.path),
            Source::EnvFile { path, line, .. } => (1, layers.position(path).unwrap_or(0), *line as u64, 0, &self.path),
            Source::Env(name) => (2, 0, 0, 0, name),
        }
    }
}

/// Each set setting's winning value and its source.
#[derive(Debug, Default)]
pub(crate) struct Settings {
    values: HashMap<&'static str, Value>,
    sources: HashMap<&'static str, Source>,
    /// Each `sources:` entry's settings, filled from the root; empty without `sources:`.
    entries: Vec<(String, Settings)>,
}

impl Settings {
    /// Returns the winning value of `setting`, if any source sets it.
    pub(crate) fn get(&self, setting: Setting) -> Option<&Value> {
        self.values.get(setting.path)
    }

    /// Returns where the winning value of `setting` came from.
    pub(crate) fn source(&self, setting: Setting) -> Option<&Source> {
        self.sources.get(setting.path)
    }

    /// Returns the source of every set setting, by path.
    pub(crate) fn sources(&self) -> &HashMap<&'static str, Source> {
        &self.sources
    }

    /// Returns each `sources:` entry's id and filled settings, in config order.
    pub(crate) fn entries(&self) -> &[(String, Self)] {
        &self.entries
    }

    /// Checks each `(raw, source, eligible)` candidate of `path`; the first eligible value wins.
    ///
    /// Failures go to `errors` under the key `shown`.
    fn take<'a>(
        &mut self,
        path: &'static str,
        shown: &str,
        kind: Kind,
        candidates: impl Iterator<Item = (Raw<'a>, Source, bool)>,
        home: Option<&Path>,
        errors: &mut Vec<InputError>,
    ) {
        for (raw, source, eligible) in candidates {
            match kind.check(raw, home) {
                Ok(Some(value)) if eligible && !self.values.contains_key(path) => {
                    self.values.insert(path, value);
                    self.sources.insert(path, source);
                }
                Ok(_) => {}
                Err(reason) => errors.push(InputError {
                    from: source,
                    path: shown.to_owned(),
                    reason,
                }),
            }
        }
    }

    /// Gives every entry the root's winner of each setting it leaves unset.
    fn fill(&mut self) {
        for (_, entry) in &mut self.entries {
            for (path, source) in &self.sources {
                if !entry.values.contains_key(path)
                    && let Some(value) = self.values.get(path)
                {
                    entry.values.insert(path, value.clone());
                    entry.sources.insert(path, source.clone());
                }
            }
        }
    }

    /// Returns the transport a valid `transport` value selects, if any source sets one.
    pub(crate) fn transport(&self) -> Option<Transport> {
        transport_of(self.get(TRANSPORT)?)
    }
}

fn transport_of(value: &Value) -> Option<Transport> {
    match value {
        Value::Choice(name) => Some(choose(choices::TRANSPORT, name)),
        _ => None,
    }
}

/// Returns the transport the first valid value in `values` selects.
fn first_transport<'a>(mut values: impl Iterator<Item = Raw<'a>>, home: Option<&Path>) -> Option<Transport> {
    let value = values.find_map(|raw| TRANSPORT.kind.check(raw, home).ok().flatten())?;
    transport_of(&value)
}

fn env_values<'a>(layers: &'a Layers<'_>, env: &'static str) -> impl Iterator<Item = (Raw<'a>, Source, bool)> {
    layers::candidates(layers, env).map(|(text, dir, source, eligible)| {
        let raw = dir.map_or(Raw::Text(text), |dir| Raw::EnvFile { text, dir });
        (raw, source, eligible)
    })
}

/// What [`read`] found in every source.
#[derive(Debug)]
pub(crate) struct Read {
    pub(crate) settings: Settings,
    pub(crate) files: Vec<PathBuf>,
    /// The caller sections merged over every config file.
    pub(crate) sections: serde_json::Map<String, serde_json::Value>,
}

/// Reads every source named by `options` into a [`Read`].
///
/// Warnings of the files read go to `warnings`, even on failure, and the
/// transport known so far to `transport` (see [`crate::LoadError::transport`]).
///
/// # Errors
///
/// Returns the first file list, read, parse, or interpolation failure,
/// else [`LoadErrorKind::Settings`] with every [`InputError`].
pub(crate) fn read(
    options: &LoadOptions,
    schema: &Compiled,
    warnings: &mut Vec<String>,
    transport: &mut Option<Transport>,
) -> Result<Read, LoadErrorKind> {
    let working_dir = options.working_dir.as_path();
    let env_list =
        layers::non_empty(&options.environment, ENV_FILE_VAR).map(|list| (list, ENV_FILE_VAR.to_owned(), working_dir));
    let home = options.home.as_deref();
    let transport_env = TRANSPORT.env.expect("transport has an env name");
    // No file can override the process env, nor a config file the env files.
    *transport = first_transport(
        layers::non_empty(&options.environment, transport_env)
            .map(Raw::Text)
            .into_iter(),
        home,
    );
    let env_files = pick::files(FileKind::Env, &options.env_files, env_list, working_dir, home)?;
    let layers = layers::read(&options.environment, env_files, warnings)?;
    let eligible = env_values(&layers, transport_env).filter(|(.., eligible)| *eligible);
    *transport = first_transport(eligible.map(|(raw, ..)| raw), home);
    let config_list = layers::candidates(&layers, CONFIG_FILE_VAR)
        .find(|(.., eligible)| *eligible)
        // A list from an env file resolves against that file's directory.
        .map(|(list, dir, source, _)| (list, source.to_string(), dir.unwrap_or(working_dir)));
    let config_files = pick::files(FileKind::Config, &options.config_files, config_list, working_dir, home)?;
    let documents =
        (options.documents.iter()).map(|document| Ok((working_dir.join(&document.name), document.text.clone())));
    let files = ConfigFiles::read(
        config_files.chain(documents),
        &|name| layers.var(name),
        schema,
        warnings,
    )?;
    let mut settings = check(&files, &layers, home).map_err(|(errors, partial_transport)| {
        // A structure error stops reading at its file; later files are unknown.
        if files.structure().is_empty() {
            *transport = partial_transport;
        }
        LoadErrorKind::Settings(errors)
    })?;
    settings.fill();
    // Every file was read, the documents last.
    let read = files.paths().count() - options.documents.len();
    Ok(Read {
        settings,
        files: layers
            .files()
            .iter()
            .map(EnvFile::path)
            .chain(files.paths().take(read))
            .map(Path::to_path_buf)
            .collect(),
        sections: files.merged(&schema.sections),
    })
}

/// Checks every source's values and returns each setting's winner.
///
/// `home` expands `~` in paths.
///
/// # Errors
///
/// Returns the config files' structure errors and every value that fails its setting's checks,
/// from any source, sorted by [`InputError::order`], beside the transport the valid values select.
fn check(
    files: &ConfigFiles,
    layers: &Layers<'_>,
    home: Option<&Path>,
) -> Result<Settings, (Vec<InputError>, Option<Transport>)> {
    let mut errors = files.structure().to_vec();
    let mut settings = Settings::default();
    for &Setting { path, env, kind } in SETTINGS {
        // A YAML-only setting has no env candidates.
        let candidates = env
            .into_iter()
            .flat_map(|env| env_values(layers, env))
            // A later config file wins where it sets a value; unset ones let earlier files through.
            .chain(files.candidates(path).map(|(raw, source)| (raw, source, true)));
        settings.take(path, path, kind, candidates, home, &mut errors);
    }
    for (id, key) in files.entries() {
        if !valid_id(id) {
            errors.push(InputError {
                from: key,
                path: format!("sources.{id}"),
                reason: "source id must be 1 to 32 characters of a-z, 0-9 and -, \
                         starting and ending with a letter or digit"
                    .into(),
            });
            continue;
        }
        let mut entry = Settings::default();
        for &Setting { path, kind, .. } in SETTINGS.iter().filter(|setting| setting.per_source()) {
            let shown = format!("sources.{id}.{path}");
            let candidates = files.candidates(&shown).map(|(raw, source)| (raw, source, true));
            entry.take(path, &shown, kind, candidates, home, &mut errors);
        }
        settings.entries.push((id.to_owned(), entry));
    }
    if errors.is_empty() {
        return Ok(settings);
    }
    errors.sort_by(|a, b| a.order(files, layers).cmp(&b.order(files, layers)));
    Err((errors, settings.transport()))
}

/// Returns whether `id` matches `^[a-z0-9]([a-z0-9-]{0,30}[a-z0-9])?$`.
///
/// Tool names join the id with `_`, so it never holds one.
fn valid_id(id: &str) -> bool {
    let alphanumeric = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    let bytes = id.as_bytes();
    (1..=32).contains(&bytes.len())
        && bytes.first().is_some_and(|byte| alphanumeric(*byte))
        && bytes.last().is_some_and(|byte| alphanumeric(*byte))
        && bytes.iter().all(|byte| alphanumeric(*byte) || *byte == b'-')
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::fs;

    use tempfile::TempDir;

    use super::*;
    use crate::registry;
    use crate::schema::CORE;

    /// Inputs for [`check`]; the files are written to a scratch directory.
    struct Inputs {
        dir: TempDir,
        yaml: Option<&'static str>,
        env_file: Option<&'static str>,
        environment: HashMap<String, String>,
    }

    impl Default for Inputs {
        fn default() -> Self {
            Self {
                dir: tempfile::tempdir().expect("tempdir"),
                yaml: None,
                env_file: None,
                environment: HashMap::new(),
            }
        }
    }

    impl Inputs {
        fn yaml(mut self, yaml: &'static str) -> Self {
            self.yaml = Some(yaml);
            self
        }

        fn env_file(mut self, text: &'static str) -> Self {
            self.env_file = Some(text);
            self
        }

        fn env(mut self, name: &str, value: &str) -> Self {
            self.environment.insert(name.into(), value.into());
            self
        }

        /// Returns the env file's absolute path.
        fn env_path(&self) -> PathBuf {
            self.dir.path().join(".env")
        }

        /// Returns the config file's absolute path.
        fn yaml_path(&self) -> String {
            self.dir.path().join("dbmcp.yaml").display().to_string()
        }

        /// Returns a config file source at `line` and `column`.
        fn file(&self, line: u64, column: u64) -> Source {
            Source::File {
                path: self.dir.path().join("dbmcp.yaml"),
                line,
                column,
            }
        }

        fn check(&self) -> Result<Settings, Vec<InputError>> {
            let mut options = LoadOptions {
                environment: self.environment.clone(),
                working_dir: self.dir.path().to_path_buf(),
                ..LoadOptions::default()
            };
            if let Some(text) = self.env_file {
                fs::write(self.env_path(), text).expect("write env file");
                options.env_files.push(".env".into());
            }
            if let Some(yaml) = self.yaml {
                fs::write(self.yaml_path(), yaml).expect("write config file");
                options.config_files.push("dbmcp.yaml".into());
            }
            match read(&options, &CORE, &mut Vec::new(), &mut None) {
                Ok(read) => Ok(read.settings),
                Err(LoadErrorKind::Settings(errors)) => Err(errors),
                Err(error) => panic!("readable inputs: {error}"),
            }
        }

        #[track_caller]
        fn errors(&self) -> Vec<String> {
            self.check()
                .expect_err("invalid")
                .iter()
                .map(ToString::to_string)
                .collect()
        }
    }

    #[test]
    fn winner_is_process_env_then_env_file_then_yaml() {
        let inputs = Inputs::default()
            .yaml("database:\n  host: yaml\n  user: yaml\n  port: 1111\n")
            .env_file("DBMCP_DB_HOST=file\nDBMCP_DB_USER=file\nDBMCP_DB_PORT=\n")
            .env("DBMCP_DB_HOST", "process")
            .env("DBMCP_DB_USER", "");
        let settings = inputs.check().expect("valid");
        assert_eq!(settings.get(registry::DB_HOST), Some(&Value::Text("process".into())));
        assert_eq!(settings.source(registry::DB_HOST), Some(&Source::Env("DBMCP_DB_HOST")));
        assert_eq!(settings.get(registry::DB_USER), Some(&Value::Text("file".into())));
        assert_matches!(
            settings.source(registry::DB_USER),
            Some(Source::EnvFile { line: 2, .. })
        );
        assert_eq!(settings.get(registry::DB_PORT), Some(&Value::Int(1111)));
        assert_eq!(settings.source(registry::DB_PORT), Some(&inputs.file(4, 9)));
        assert_eq!(settings.get(registry::DB_NAME), None);
    }

    #[test]
    fn unset_yaml_values_let_lower_sources_through() {
        let settings = Inputs::default()
            .yaml("database:\n  port: \"\"\n  charset: \"\"\nssh:\n")
            .check()
            .expect("valid");
        assert_eq!(
            settings.get(registry::DB_PORT),
            None,
            "empty text at an integer is unset"
        );
        assert_eq!(settings.get(registry::DB_CHARSET), Some(&Value::Text(String::new())));
        assert!(settings.sources().keys().all(|path| *path == "database.charset"));
    }

    #[test]
    fn losing_values_are_still_checked() {
        let inputs = Inputs::default()
            .yaml("database:\n  port: abc\n")
            .env_file("DBMCP_DB_PORT=70000\n")
            .env("DBMCP_DB_PORT", "5432");
        let env_file = inputs.env_path().display().to_string();
        let yaml = inputs.yaml_path();
        assert_eq!(
            inputs.errors(),
            [
                format!("{yaml}:2:9: database.port: expected non-negative integer, found string"),
                format!("DBMCP_DB_PORT in {env_file}:1: database.port: must be at most 65535"),
            ]
        );
    }

    #[test]
    fn values_in_inactive_sections_are_checked() {
        let inputs = Inputs::default()
            .yaml("http:\n  port: nope\n")
            .env("DBMCP_SSH_PORT", "0");
        let yaml = inputs.yaml_path();
        assert_eq!(
            inputs.errors(),
            [
                format!("{yaml}:2:9: http.port: expected non-negative integer, found string"),
                "DBMCP_SSH_PORT: ssh.port: must be at least 1".to_owned(),
            ]
        );
    }

    #[test]
    fn errors_are_sorted_file_then_env_file_then_env() {
        let inputs = Inputs::default()
            .yaml("ssh:\n  port: 0\ndatabase:\n  pasword: x\n  backend: oracle\n")
            .env_file("# c\nDBMCP_DB_SSL=on\nDBMCP_DB_PAGE_SIZE=0\n")
            .env("DBMCP_TRANSPORT", "sse")
            .env("DBMCP_DB_READONLY", "on");
        let env_file = inputs.env_path().display().to_string();
        let yaml = inputs.yaml_path();
        assert_eq!(
            inputs.errors(),
            [
                format!("{yaml}:2:9: ssh.port: must be at least 1"),
                format!(
                    "{yaml}:4:3: database.pasword: unknown field; expected one of backend, host, port, user, \
                     password, name, charset, ssl, ssl_ca, ssl_cert, ssl_key, ssl_verify_cert, readonly, \
                     max_pool_size, connection_timeout, query_timeout, max_query_timeout, page_size, \
                     max_cell_chars, max_response_chars"
                ),
                format!("{yaml}:5:12: database.backend: expected one of mysql, mariadb, postgres, sqlite"),
                format!(
                    "DBMCP_DB_SSL in {env_file}:2: database.ssl: expected boolean (true/false/1/0/t/f), found string"
                ),
                format!("DBMCP_DB_PAGE_SIZE in {env_file}:3: database.page_size: must be at least 1"),
                "DBMCP_DB_READONLY: database.readonly: expected boolean (true/false/1/0/t/f), found string".to_owned(),
                "DBMCP_TRANSPORT: transport: expected one of stdio, http".to_owned(),
            ]
        );
    }

    #[test]
    fn errors_never_echo_values() {
        let errors = Inputs::default()
            .yaml("database:\n  password: 12345\n  backend: s3cret\n")
            .env("DBMCP_DB_PORT", "s3cret")
            .errors();
        assert_eq!(errors.len(), 3, "{errors:?}");
        assert!(!errors.concat().contains("s3cret") && !errors.concat().contains("12345"));
    }

    #[test]
    fn values_under_a_malformed_section_are_skipped() {
        let inputs = Inputs::default().yaml("privacy: []\n");
        let yaml = inputs.yaml_path();
        assert_eq!(
            inputs.errors(),
            [format!("{yaml}:1:10: privacy: expected mapping, found sequence")]
        );
    }

    #[test]
    fn error_source_is_where_the_value_is() {
        let inputs = Inputs::default().yaml("database:\n  ssl: 1\n");
        let error = inputs.check().expect_err("invalid");
        assert_eq!(
            error,
            [InputError {
                from: inputs.file(2, 8),
                path: "database.ssl".into(),
                reason: "expected boolean (true/false/1/0/t/f), found integer".into(),
            }]
        );
    }
}
