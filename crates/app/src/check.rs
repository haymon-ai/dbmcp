//! [`Drafts`] and the `--check` report: load and check a config without serving it.

use std::fmt;
use std::io::Write as _;
use std::process::ExitCode;
use std::sync::Arc;

use dbmcp_config::{Document, LoadError, LoadOptions, Loaded, Sections, load_with};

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
}

impl CheckError {
    /// Returns what the loader warned about before the failure.
    #[must_use]
    pub fn warnings(&self) -> &[String] {
        match self {
            Self::Storage(_) => &[],
            Self::Load(error) => &error.warnings,
            Self::Sections { warnings, .. } => warnings,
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
    /// refuses an invalid source. A non-loopback bind is refused unless an
    /// extension's sections in `documents` authenticate. It does not ask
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
        let (mut loaded, sections) = self.read(documents, false).await?;
        self.judge(&mut loaded, &sections, false)?;
        Ok((loaded, sections))
    }

    /// As [`Self::check`], but leaves invalid sources out, in [`Loaded::broken`].
    ///
    /// Unlike a start, it accepts a config whose every source is invalid: a
    /// running process keeps its extensions while the sources are fixed.
    pub(crate) async fn load(&self, documents: Vec<Document>) -> Result<(Loaded, Sections), CheckError> {
        let (mut loaded, sections) = self.read(documents, true).await?;
        self.judge(&mut loaded, &sections, false)?;
        Ok((loaded, sections))
    }

    /// Only loads `documents`; [`Self::judge`] decides whether the result may serve.
    pub(crate) async fn read(&self, documents: Vec<Document>, isolates: bool) -> Result<(Loaded, Sections), LoadError> {
        let inputs = Arc::clone(&self.0);
        blocking(move || inputs.read(documents, isolates)).await
    }

    /// Refuses a loaded config that the extensions' sections or an exposed bind rule out.
    ///
    /// At a `start` it also refuses a config with no valid source.
    pub(crate) fn judge(&self, loaded: &mut Loaded, sections: &Sections, start: bool) -> Result<(), CheckError> {
        let mut problems = Vec::new();
        if start && loaded.config.sources.is_empty() {
            problems.extend(loaded.broken.iter().flat_map(|entry| entry.problems.clone()));
        }
        let mut authenticated = false;
        for check in &self.0.checkers {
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
        match loaded.unauthenticated.take() {
            Some(refusal) if !authenticated => Err(refusal.into()),
            _ => Ok(()),
        }
    }
}

impl Inputs {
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
