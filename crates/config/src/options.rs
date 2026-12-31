//! Loader inputs: the explicit file paths, the process environment, and the home directory.
//!
//! The loader never reads `std::env` itself; only [`home_dir`] does, for its caller.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};

/// Inputs to [`load`](crate::load).
#[non_exhaustive]
#[derive(Debug, Clone, Default)]
pub struct LoadOptions {
    /// `--config-file` values in order; non-empty beats `DBMCP_CONFIG_FILE`.
    pub config_files: Vec<PathBuf>,
    /// `--env-file` values in order; non-empty beats `DBMCP_ENV_FILE`.
    pub env_files: Vec<PathBuf>,
    /// Process environment, the highest-ranked settings source.
    pub environment: HashMap<String, String>,
    /// Directory relative `--config-file` / `--env-file` paths resolve against.
    pub working_dir: PathBuf,
    /// Directory relative paths in [`documents`](Self::documents) and [`Entries`](crate::Entries) resolve against.
    ///
    /// `None` is [`working_dir`](Self::working_dir).
    pub stored_dir: Option<PathBuf>,
    /// Home directory for `~` expansion and the default `known_hosts`.
    pub home: Option<PathBuf>,
    /// YAML read after the config files, as one more config file each.
    pub documents: Vec<Document>,
    /// The caller may authenticate HTTP requests itself.
    ///
    /// A non-loopback bind nothing in the config authenticates then loads,
    /// with its refusal in [`Loaded::unauthenticated`](crate::Loaded::unauthenticated).
    pub authenticates: bool,
    /// The caller keeps its sources outside the config.
    ///
    /// [`Config::sources`](dbmcp_types::Config::sources) is then empty. A file may set no
    /// source setting but `privacy.model`; one set by the environment is ignored with a warning.
    pub catalog: bool,
    /// Leaves an invalid `sources:` entry out instead of failing the load.
    ///
    /// Each is in [`Loaded::broken`](crate::Loaded::broken). An invalid id, or an invalid
    /// value the entry takes from the root, still fails the load.
    pub isolates: bool,
}

impl LoadOptions {
    pub(crate) fn stored_base(&self) -> &Path {
        self.stored_dir.as_deref().unwrap_or(&self.working_dir)
    }
}

/// YAML config text, read as a config file at [`LoadOptions::stored_dir`] joined with its name.
///
/// It is not in [`Loaded::files`](crate::Loaded::files). `Debug` leaves out `text`, which can hold secrets.
#[non_exhaustive]
#[derive(Clone, PartialEq, Eq)]
pub struct Document {
    pub name: String,
    pub text: String,
}

impl Document {
    /// A document named `name` holding `text`.
    #[must_use]
    pub fn new(name: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            text: text.into(),
        }
    }
}

impl fmt::Debug for Document {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Document")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// Returns the user's home directory, treating an empty path as absent.
#[must_use]
pub fn home_dir() -> Option<PathBuf> {
    std::env::home_dir().filter(|home| !home.is_empty())
}

#[cfg(test)]
mod tests {
    use super::Document;

    #[test]
    fn document_debug_leaves_out_text() {
        let document = Document {
            name: "extra.yaml".to_owned(),
            text: "database:\n  password: s3cret\n".to_owned(),
        };

        let debug = format!("{document:?}");

        assert!(debug.contains("extra.yaml"), "{debug}");
        assert!(!debug.contains("s3cret"), "{debug}");
    }
}
