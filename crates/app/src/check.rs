//! [`Drafts`] and the `--check` report: load and check a config without serving it.

use std::fmt;
use std::io::Write as _;
use std::process::ExitCode;
use std::sync::{Arc, OnceLock};

use dbmcp_config::{Document, LoadError, LoadOptions, Loaded, Sections, load_with};

use crate::extension::Checker;
use crate::reload::blocking;

/// Why a config failed its check.
///
/// Its message, like the warnings, can quote values, one a `${VAR}` resolved to
/// included: show it only to those who may read the process environment.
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

/// Checks draft documents against the app's command line, files, environment and extensions.
///
/// An extension gets it in [`ExtensionInit::drafts`](crate::ExtensionInit::drafts).
/// `Debug` shows nothing: the environment can hold secrets.
#[derive(Clone)]
pub struct Drafts(Arc<Inputs>);

struct Inputs {
    options: LoadOptions,
    fragments: Vec<serde_json::Value>,
    checkers: Vec<Checker>,
    /// Whether an extension authenticates HTTP requests; unset until every `init` returned.
    authenticated: OnceLock<bool>,
}

impl fmt::Debug for Drafts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Drafts").finish_non_exhaustive()
    }
}

impl Drafts {
    pub(crate) fn new(mut options: LoadOptions, fragments: Vec<serde_json::Value>, checkers: Vec<Checker>) -> Self {
        options.authenticates = !checkers.is_empty();
        Self(Arc::new(Inputs {
            options,
            fragments,
            checkers,
            authenticated: OnceLock::new(),
        }))
    }

    /// Records whether an extension authenticates HTTP requests, once every `init` returned.
    pub(crate) fn authenticated(&self, by_extension: bool) {
        // Only the first answer counts: `authenticates` is read once.
        let _ = self.0.authenticated.set(by_extension);
    }

    /// Checks the config with `documents` in place of the storage's.
    ///
    /// Reads the config and env files again, as a hotreload does, and runs the
    /// same checks as [`App::check`](crate::App::check). It does not tell
    /// which changes need a restart.
    ///
    /// A non-loopback bind only an extension could authenticate is a warning
    /// during `init`; afterwards it is refused unless one does.
    ///
    /// A draft can read any environment variable through `${}`, and the error and
    /// the warnings can quote it. A caller that takes drafts from users must
    /// allow only those who may edit the stored config.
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
        let inputs = Arc::clone(&self.0);
        blocking(move || inputs.load(documents)).await
    }
}

impl Inputs {
    fn load(&self, documents: Vec<Document>) -> Result<(Loaded, Sections), CheckError> {
        let mut options = self.options.clone();
        options.documents = documents;
        let (mut loaded, sections) = load_with(&options, &self.fragments)?;
        let problems: Vec<String> = self
            .checkers
            .iter()
            .filter_map(|check| check(&sections).err())
            .collect();
        if !problems.is_empty() {
            return Err(CheckError::Sections {
                problems,
                warnings: loaded.warnings,
            });
        }
        match (loaded.unauthenticated.take(), self.authenticated.get()) {
            (Some(refusal), Some(false)) => return Err(refusal.into()),
            // Whether an extension authenticates is known only after its `init`.
            (Some(refusal), None) => {
                let unless = |problem| format!("{problem}; the start fails unless an extension authenticates");
                loaded.warnings.extend(refusal.problems().into_iter().map(unless));
                loaded.unauthenticated = Some(refusal);
            }
            (refusal, _) => loaded.unauthenticated = refusal,
        }
        Ok((loaded, sections))
    }
}

/// Prints how a `--check` ended: the verdict on stdout, warnings and problems on stderr.
pub(crate) fn report(checked: &Result<(Loaded, Sections), CheckError>) -> ExitCode {
    let warnings = match checked {
        Ok((loaded, _)) => &loaded.warnings,
        Err(error) => error.warnings(),
    };
    // A closed pipe must not change the exit code.
    let mut stderr = std::io::stderr().lock();
    for warning in warnings {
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
