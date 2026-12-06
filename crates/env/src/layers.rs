//! The process env stacked above env files, in list order.
//!
//! Each pushed file's `${}` and bare `KEY` lines see the process env, then
//! the file's own earlier lines, then the files pushed before it.
//! [`Layers::var`] reads a name as a shell would: an empty value is still a
//! value, which is what makes `${VAR-default}` differ from `${VAR:-default}`.

use std::collections::HashMap;
use std::fmt;
use std::path::Path;

use crate::file::{self, EnvFile};

/// The process env above the env files pushed so far.
///
/// `Debug` shows the variable names and the files, never a value.
pub struct Layers<'a> {
    process: &'a HashMap<String, String>,
    files: Vec<EnvFile>,
}

impl fmt::Debug for Layers<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut names: Vec<_> = self.process.keys().collect();
        names.sort_unstable();
        f.debug_struct("Layers")
            .field("process", &names)
            .field("files", &self.files)
            .finish()
    }
}

impl<'a> Layers<'a> {
    /// Starts with the `process` env and no env file.
    #[must_use]
    pub fn new(process: &'a HashMap<String, String>) -> Self {
        Self {
            process,
            files: Vec::new(),
        }
    }

    /// Parses env file `text` read from `path` and stacks it on top.
    ///
    /// Returns the file's unset `${}` warnings.
    ///
    /// # Errors
    ///
    /// Returns the file's `line N: reason` messages; the layers stay unchanged.
    pub fn push(&mut self, path: &Path, text: &str) -> Result<Vec<String>, Vec<String>> {
        let process = |name: &str| self.process.get(name).cloned();
        let earlier = |name: &str| self.latest(name).map(str::to_owned);
        let parsed = file::parse(path, text, &process, &earlier)?;
        self.files.push(parsed.file);
        Ok(parsed.warnings)
    }

    /// Returns `name` from the process env, else from the last env file setting it.
    ///
    /// An empty value is returned as such, not skipped.
    #[must_use]
    pub fn var(&self, name: &str) -> Option<String> {
        self.process
            .get(name)
            .cloned()
            .or_else(|| self.latest(name).map(str::to_owned))
    }

    /// Returns the process env the layers were started with.
    #[must_use]
    pub fn process(&self) -> &'a HashMap<String, String> {
        self.process
    }

    /// Returns the env files pushed so far, first pushed first.
    #[must_use]
    pub fn files(&self) -> &[EnvFile] {
        &self.files
    }

    /// Returns the list position of the first env file read from `path`.
    #[must_use]
    pub fn position(&self, path: &Path) -> Option<usize> {
        self.files.iter().position(|file| file.path() == path)
    }

    /// Returns the value of `name` in the last env file that sets it.
    fn latest(&self, name: &str) -> Option<&str> {
        self.files.iter().rev().find_map(|file| file.get(name))
    }
}
