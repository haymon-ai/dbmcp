//! Reads every source, checks every setting value, and picks each winner.
//!
//! The env files are read first, as they may set `DBMCP_CONFIG_FILE`;
//! `DBMCP_ENV_FILE` counts in the process env only. Each reader stops at the
//! first broken file.
//!
//! [`check`] checks every set value, even one that loses to a higher source,
//! is overwritten by a later file, or sits in a section that is not active.
//! The [crate docs](crate) give the precedence.
//!
//! `sources:` entries are checked from config files alone, then filled from the root's winners.
//! When isolating, an invalid entry is left out, with its reasons in [`Settings::broken`].

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use dbmcp_env::{EnvFile, Layers};
use dbmcp_types::{SourceId, Transport};
use indexmap::IndexMap;

use super::files::ConfigFiles;
use super::pick::FileKind;
use super::{layers, pick};
use crate::choices;
use crate::error::{InputError, LoadErrorKind};
use crate::loader::choose;
use crate::node::{Node, SpannedNode};
use crate::options::LoadOptions;
use crate::problem::{Problem, ProblemKind};
use crate::registry::{CONFIG_FILE_VAR, ENV_FILE_VAR, Kind, PRIVACY_MODEL, Raw, SETTINGS, Setting, TRANSPORT, Value};
use crate::schema::Compiled;
use crate::source::Source;

impl InputError {
    /// Orders errors by config file, then env file, then process env.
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
    /// The settings whose value is [`Node::Unknown`].
    unknown: HashSet<&'static str>,
    /// Each `sources:` entry's settings, filled from the root; empty without `sources:`.
    entries: Vec<(SourceId, Settings)>,
    /// Why each entry left out of `entries` is invalid, by id; empty unless isolating.
    broken: IndexMap<String, Vec<Problem>>,
}

impl Settings {
    pub(crate) fn get(&self, setting: Setting) -> Option<&Value> {
        self.values.get(setting.path)
    }

    pub(crate) fn is_unknown(&self, setting: Setting) -> bool {
        self.unknown.contains(setting.path)
    }

    pub(crate) fn source(&self, setting: Setting) -> Option<&Source> {
        self.sources.get(setting.path)
    }

    pub(crate) fn sources(&self) -> &HashMap<&'static str, Source> {
        &self.sources
    }

    pub(crate) fn entries(&self) -> &[(SourceId, Self)] {
        &self.entries
    }

    pub(crate) fn broken(&self) -> &IndexMap<String, Vec<Problem>> {
        &self.broken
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
            if matches!(
                raw,
                Raw::Node {
                    node: Node::Unknown,
                    ..
                }
            ) {
                self.unknown.insert(path);
            }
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

    fn ignored(&self) -> Option<Problem> {
        let names: Vec<String> = SETTINGS
            .iter()
            .filter(|setting| setting.per_source())
            .filter_map(|setting| self.source(*setting))
            .map(ToString::to_string)
            .collect();
        (!names.is_empty()).then(|| {
            let reason = format!(
                "{} set but ignored: this build keeps its sources outside the config",
                names.join(", ")
            );
            Problem::new(ProblemKind::Ignored, reason)
        })
    }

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

#[derive(Debug)]
pub(crate) struct Read {
    pub(crate) settings: Settings,
    pub(crate) files: Vec<PathBuf>,
    /// The process env above the env files.
    pub(crate) variables: HashMap<String, String>,
    /// The caller sections merged over every config file.
    pub(crate) sections: serde_json::Map<String, serde_json::Value>,
}

/// Warnings of the files read go to `warnings`, even on failure, and the
/// transport known so far to `transport` (see [`crate::LoadError::transport`]).
pub(crate) fn read(
    options: &LoadOptions,
    schema: &Compiled,
    warnings: &mut Vec<Problem>,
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
    let stored_dir = options.stored_base();
    let documents =
        (options.documents.iter()).map(|document| Ok((stored_dir.join(&document.name), document.text.clone())));
    let files = ConfigFiles::read(
        config_files.chain(documents),
        &|name| layers.var(name),
        schema,
        options.isolates,
        warnings,
    )?;
    let mut settings = check(&files, &layers, home, options.isolates).map_err(|(errors, partial_transport)| {
        // A structure error stops reading at its file; later files are unknown.
        if files.structure().is_empty() {
            *transport = partial_transport;
        }
        LoadErrorKind::Settings(errors)
    })?;
    if options.catalog {
        let mut misplaced = misplaced(&files);
        if !misplaced.is_empty() {
            misplaced.sort_by(|a, b| a.order(&files, &layers).cmp(&b.order(&files, &layers)));
            *transport = settings.transport();
            return Err(LoadErrorKind::Settings(misplaced));
        }
        warnings.extend(settings.ignored());
    }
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
        variables: layers.variables(),
        sections: files.merged(&schema.sections),
    })
}

fn misplaced(files: &ConfigFiles) -> Vec<InputError> {
    let settings = SETTINGS.iter().filter(|setting| setting.per_source());
    let root = settings.flat_map(|setting| {
        let set = files
            .candidates(setting.path)
            .filter(|(raw, _)| !matches!(raw, Raw::Node { node: Node::Null, .. }));
        set.map(|(_, from)| (setting.path.to_owned(), from))
    });
    let entries = files.entries().into_iter();
    root.chain(entries.map(|(id, from)| (format!("sources.{id}"), from)))
        .map(|(path, from)| InputError {
            from,
            path,
            reason: "this build keeps its sources outside the config; move it there".into(),
        })
        .collect()
}

/// Checks one `sources:` entry, which inherits only `model`.
///
/// Each error's path is the one inside the entry.
pub(crate) fn entry(
    id: &str,
    entry: SpannedNode,
    dir: &Path,
    home: Option<&Path>,
    model: Option<Value>,
) -> Result<(SourceId, Settings), Vec<Problem>> {
    let files = ConfigFiles::entry(id, entry, dir.join("entry"));
    let mut settings = check(&files, &Layers::new(&HashMap::new()), home, false).map_err(|(errors, _)| {
        let prefix = format!("sources.{id}.");
        errors
            .into_iter()
            .map(|InputError { path, reason, .. }| match path.strip_prefix(&prefix) {
                Some(path) => Problem::setting(ProblemKind::Invalid, path, reason),
                // The id or the entry as a whole.
                None => Problem::new(ProblemKind::Invalid, reason),
            })
            .collect::<Vec<_>>()
    })?;
    let (id, mut entry) = settings.entries.pop().expect("a valid id gives its entry");
    entry.values.extend(model.map(|model| (PRIVACY_MODEL.path, model)));
    Ok((id, entry))
}

/// Checks every source's values and returns each setting's winner.
///
/// The errors include the config files' structure errors and come beside the
/// transport the valid values select.
fn check(
    files: &ConfigFiles,
    layers: &Layers<'_>,
    home: Option<&Path>,
    isolates: bool,
) -> Result<Settings, (Vec<InputError>, Option<Transport>)> {
    let mut errors = files.structure().to_vec();
    let mut settings = Settings::default();
    let mut ids_valid = true;
    for &Setting { path, env, kind, .. } in SETTINGS {
        // A YAML-only setting has no env candidates.
        let candidates = env
            .into_iter()
            .flat_map(|env| env_values(layers, env))
            // A later config file wins where it sets a value; unset ones let earlier files through.
            .chain(files.candidates(path).map(|(raw, source)| (raw, source, true)));
        settings.take(path, path, kind, candidates, home, &mut errors);
    }
    for (id, key) in files.entries() {
        let id = match SourceId::parse(id) {
            Ok(id) => id,
            Err(error) => {
                ids_valid = false;
                errors.push(InputError {
                    from: key,
                    path: format!("sources.{id}"),
                    reason: error.to_string(),
                });
                continue;
            }
        };
        let mut entry = Settings::default();
        for &Setting { path, kind, .. } in SETTINGS.iter().filter(|setting| setting.per_source()) {
            let shown = format!("sources.{id}.{path}");
            let candidates = files.candidates(&shown).map(|(raw, source)| (raw, source, true));
            entry.take(path, &shown, kind, candidates, home, &mut errors);
        }
        settings.entries.push((id, entry));
    }
    errors.sort_by(|a, b| a.order(files, layers).cmp(&b.order(files, layers)));
    if isolates && ids_valid && !files.ambiguous() && errors.iter().all(|error| entry_of(&error.path).is_some()) {
        settings.broken.clone_from(files.broken());
        for error in errors.drain(..) {
            let id = entry_of(&error.path).expect("checked above");
            // An entry left uninterpolated has errors that its author did not make.
            if !files.broken().contains_key(id) {
                let reasons = settings.broken.entry(id.to_owned()).or_default();
                reasons.push(error.problem());
            }
        }
        let Settings { entries, broken, .. } = &mut settings;
        entries.retain(|(id, _)| !broken.contains_key(id.as_str()));
    }
    if errors.is_empty() {
        return Ok(settings);
    }
    Err((errors, settings.transport()))
}

/// The valid id of the `sources:` entry that the key `path` is in.
pub(super) fn entry_of(path: &str) -> Option<&str> {
    let id = path.strip_prefix("sources.")?.split(['.', '[']).next()?;
    SourceId::parse(id).is_ok().then_some(id)
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::fs;

    use tempfile::TempDir;

    use super::*;
    use crate::registry;
    use crate::schema::CORE;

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

        fn env_path(&self) -> PathBuf {
            self.dir.path().join(".env")
        }

        fn yaml_path(&self) -> String {
            self.dir.path().join("dbmcp.yaml").display().to_string()
        }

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
                     password, name, charset, ssl, ssl_ca, ssl_cert, ssl_key, ssl_verify_cert, ssl_verify_identity, \
                     readonly, max_pool_size, connection_timeout, query_timeout, max_query_timeout, page_size, \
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
