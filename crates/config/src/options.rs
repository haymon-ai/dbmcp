//! Loader inputs: the explicit file paths, the process environment, and the home directory.
//!
//! The CLI fills it from its two flags and the process, and the loader
//! never reads `std::env` itself.

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;

/// Inputs to [`load`](crate::load).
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
    /// Home directory for `~` expansion and the default `known_hosts`.
    pub home: Option<PathBuf>,
    /// YAML read after the config files, as one more config file each.
    pub documents: Vec<Document>,
}

/// YAML config text, read as a config file at [`LoadOptions::working_dir`] joined with its name.
///
/// It is not in [`Loaded::files`](crate::Loaded::files). `Debug` leaves out `text`, which can hold secrets.
#[derive(Clone, PartialEq, Eq)]
pub struct Document {
    pub name: String,
    pub text: String,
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
