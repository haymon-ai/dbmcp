//! [`Drafts`] and the `--check` report: load and check a config without serving it.

use std::fmt;
use std::io::Write as _;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use dbmcp_config::{Document, LoadError, LoadOptions, Loaded, Sections, load_with};
use dbmcp_policy::Process;
use dbmcp_types::privacy;

use crate::extension::Checker;
use crate::reload::blocking;

/// Why a config failed its check.
///
/// The message and the warnings can quote values, resolved `${VAR}`s included:
/// show them only to those who may read the process environment.
#[non_exhaustive]
#[derive(Debug, thiserror::Error)]
pub enum CheckError {
    /// The build's storage could not be loaded; the reason is value-free.
    #[error("config storage failed: {0}")]
    Storage(String),

    /// The config does not load.
    #[error(transparent)]
    Load(#[from] LoadError),

    /// Extensions refused their sections.
    #[error("invalid settings: {}", problems.join("; "))]
    Sections {
        /// One value-free entry per extension that refused.
        problems: Vec<String>,
        /// What the loader warned about.
        warnings: Vec<String>,
    },

    /// A privacy model the start would load lacks a file.
    #[error("privacy.model: {reason}")]
    Model {
        /// Which file, and why; names no path.
        reason: String,
        /// What the loader warned about.
        warnings: Vec<String>,
    },
}

impl CheckError {
    /// Returns what the loader warned about before the failure.
    #[must_use]
    pub fn warnings(&self) -> &[String] {
        match self {
            Self::Storage(_) => &[],
            Self::Load(error) => &error.warnings,
            Self::Sections { warnings, .. } | Self::Model { warnings, .. } => warnings,
        }
    }
}

/// Checks draft documents against the running app's inputs and extensions.
///
/// `Debug` shows nothing: the environment can hold secrets.
#[derive(Clone)]
pub struct Drafts(Arc<Inputs>);

struct Inputs {
    options: LoadOptions,
    fragments: Vec<serde_json::Value>,
    checkers: Vec<Checker>,
}

impl fmt::Debug for Drafts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Drafts").finish_non_exhaustive()
    }
}

impl Drafts {
    pub(crate) fn new(options: LoadOptions, fragments: Vec<serde_json::Value>, checkers: Vec<Checker>) -> Self {
        Self(Arc::new(Inputs {
            options,
            fragments,
            checkers,
        }))
    }

    /// Checks the config with `documents` in place of the storage's.
    ///
    /// Reads the config and env files again. Unlike a start or a hotreload, it
    /// refuses an invalid source. It also refuses a missing model file and a
    /// non-loopback bind no extension's sections authenticate. It does not ask
    /// [`Extension::reconfigure`](crate::Extension::reconfigure), nor tell which
    /// changes need a restart.
    ///
    /// A draft can read any environment variable through `${}`, and the error and
    /// the warnings can quote it: accept drafts only from those who may edit the
    /// stored config.
    ///
    /// # Errors
    ///
    /// Why the config would be refused; never [`CheckError::Storage`].
    ///
    /// # Panics
    ///
    /// Panics outside a Tokio runtime, or if an extension's
    /// [`Configuration::validate`](crate::Configuration::validate) does.
    pub async fn check(&self, documents: Vec<Document>) -> Result<(Loaded, Sections), CheckError> {
        self.checked(documents, Stage::Check).await
    }

    /// As [`Self::check`], but leaves invalid sources out, in [`Loaded::broken`],
    /// and checks no file of a model `process` already loaded.
    /// Unlike a start, it accepts a config with no valid source.
    pub(crate) async fn load(
        &self,
        documents: Vec<Document>,
        process: Arc<Process>,
    ) -> Result<(Loaded, Sections), CheckError> {
        self.checked(documents, Stage::Reload(process)).await
    }

    async fn checked(&self, documents: Vec<Document>, stage: Stage) -> Result<(Loaded, Sections), CheckError> {
        let inputs = Arc::clone(&self.0);
        let isolates = !matches!(stage, Stage::Check);
        blocking(move || {
            let (mut loaded, sections) = inputs.read(documents, isolates)?;
            inputs.judge(&mut loaded, &sections, &stage)?;
            Ok((loaded, sections))
        })
        .await
    }

    /// Only loads `documents`; [`Self::judge`] refuses what a start would.
    pub(crate) async fn read(&self, documents: Vec<Document>, isolates: bool) -> Result<(Loaded, Sections), LoadError> {
        let inputs = Arc::clone(&self.0);
        blocking(move || inputs.read(documents, isolates)).await
    }

    /// Refuses what a start would refuse, but leaves the model to the start's own load.
    pub(crate) async fn judge(&self, loaded: Loaded, sections: Sections) -> Result<(Loaded, Sections), CheckError> {
        let inputs = Arc::clone(&self.0);
        blocking(move || {
            let mut loaded = loaded;
            inputs.judge(&mut loaded, &sections, &Stage::Start)?;
            Ok((loaded, sections))
        })
        .await
    }
}

/// What a judged config is for.
enum Stage {
    /// Refuses a config with no valid source; checks no model file.
    Start,
    /// Checks every model's files.
    Check,
    /// Isolates broken sources; checks the files of models the process did not load.
    Reload(Arc<Process>),
}

impl Inputs {
    fn judge(&self, loaded: &mut Loaded, sections: &Sections, stage: &Stage) -> Result<(), CheckError> {
        let start = matches!(stage, Stage::Start);
        let mut problems = Vec::new();
        if start && loaded.config.sources.is_empty() {
            problems.extend(loaded.broken.iter().flat_map(|entry| entry.problems.clone()));
        }
        let mut authenticated = false;
        for check in &self.checkers {
            match check(sections) {
                Ok(answer) => authenticated |= answer,
                Err(problem) => problems.push(problem),
            }
        }
        if !problems.is_empty() {
            return Err(CheckError::Sections {
                problems,
                warnings: std::mem::take(&mut loaded.warnings),
            });
        }
        if let Some(refusal) = loaded.unauthenticated.take()
            && !authenticated
        {
            return Err(refusal.into());
        }
        if start {
            return Ok(());
        }
        // A catalog's sources need the start's model; without a catalog it is only a spare.
        let spare = privacy::Config {
            model: loaded
                .entries
                .model()
                .filter(|_| self.options.catalog)
                .map(Path::to_path_buf),
            ..privacy::Config::default()
        };
        // A model already in memory needs no file.
        let unloaded = |privacy: &&privacy::Config| match stage {
            Stage::Reload(process) => !process.loaded(privacy),
            Stage::Start | Stage::Check => true,
        };
        let configs = loaded
            .config
            .sources
            .iter()
            .filter_map(|source| source.privacy.as_ref())
            .chain([&spare])
            .filter(unloaded);
        Process::check(configs).map_err(|error| CheckError::Model {
            reason: error.to_string(),
            warnings: std::mem::take(&mut loaded.warnings),
        })
    }

    fn read(&self, documents: Vec<Document>, isolates: bool) -> Result<(Loaded, Sections), LoadError> {
        let mut options = self.options.clone();
        options.documents = documents;
        options.isolates = isolates;
        options.authenticates = !self.checkers.is_empty();
        load_with(&options, &self.fragments)
    }
}

/// Returns what the loader warned about, whether the config loaded or not.
pub(crate) fn warnings(checked: &Result<(Loaded, Sections), CheckError>) -> &[String] {
    match checked {
        Ok((loaded, _)) => &loaded.warnings,
        Err(error) => error.warnings(),
    }
}

pub(crate) fn report(checked: &Result<(Loaded, Sections), CheckError>) -> ExitCode {
    // A closed pipe must not change the exit code.
    let mut stderr = std::io::stderr().lock();
    for warning in warnings(checked) {
        let _ = writeln!(stderr, "warning: {warning}");
    }
    match checked {
        Ok(_) => {
            let _ = writeln!(std::io::stdout(), "the config is valid");
            ExitCode::SUCCESS
        }
        Err(error) => {
            let _ = writeln!(stderr, "{error}");
            ExitCode::FAILURE
        }
    }
}

/// Writes every file a model check looks for into `dir`, each empty.
#[cfg(test)]
pub(crate) fn model_files(dir: &Path) {
    for name in ["config.json", "tokenizer.json", "model.onnx"] {
        std::fs::write(dir.join(name), "").expect("write model file");
    }
}
