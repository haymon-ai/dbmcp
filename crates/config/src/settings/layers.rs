//! The env layers' dbmcp side: reading the picked env files and the setting view.
//!
//! Unlike [`Layers::var`], the setting view ([`candidates`]) reads a
//! `DBMCP_*` name with an empty value as unset, so a non-empty process value
//! wins, else the last env file setting the name decides it, and an empty
//! value there clears it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use dbmcp_env::Layers;

use crate::error::LoadErrorKind;
use crate::problem::Problem;
use crate::source::Source;

/// Stacks the env `files`, in order, below the `process` env.
///
/// The warnings of the files parsed so far go to `warnings`, even on failure.
pub(super) fn read<'a>(
    process: &'a HashMap<String, String>,
    files: impl IntoIterator<Item = Result<(PathBuf, String), LoadErrorKind>>,
    warnings: &mut Vec<Problem>,
) -> Result<Layers<'a>, LoadErrorKind> {
    let mut layers = Layers::new(process);
    for file in files {
        let (path, text) = file?;
        let unset = match layers.push(&path, &text) {
            Ok(unset) => unset,
            Err(errors) => return Err(LoadErrorKind::EnvFile { path, errors }),
        };
        warnings.extend(unset.into_iter().map(|unset| {
            let lead = format!("{}:{}: {}", path.display(), unset.line, unset.key);
            Problem::blank(&lead, &unset.name).about_env(&unset.key)
        }));
    }
    Ok(layers)
}

/// Returns every non-empty value of `name` in the setting view, highest first.
///
/// Yields the process value, then each env file's value from the last
/// file to the first, with that file's directory, which relative paths
/// resolve against. `eligible` marks the values that may win: the
/// process value, and the last env file's value unless that file sets
/// `name` empty. The others lose but must still be checked.
pub(super) fn candidates<'l>(
    layers: &'l Layers<'_>,
    name: &'static str,
) -> impl Iterator<Item = (&'l str, Option<&'l Path>, Source, bool)> {
    let process = non_empty(layers.process(), name).map(|text| (text, None, Source::Env(name), true));
    let files = layers.files();
    let last = files.iter().rposition(|file| file.get(name).is_some());
    let files = files.iter().enumerate().rev().filter_map(move |(i, file)| {
        let (text, line) = file.get_with_line(name).filter(|(text, _)| !text.is_empty())?;
        let source = Source::EnvFile {
            name,
            path: file.path().to_path_buf(),
            line,
        };
        let dir = file.path().parent().unwrap_or(Path::new(""));
        Some((text, Some(dir), source, Some(i) == last))
    });
    process.into_iter().chain(files)
}

pub(super) fn non_empty<'a>(environment: &'a HashMap<String, String>, name: &str) -> Option<&'a str> {
    environment.get(name).map(String::as_str).filter(|v| !v.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::problem::ProblemKind;
    use std::assert_matches;

    fn path(name: &str) -> PathBuf {
        Path::new("dir").join(name)
    }

    #[derive(Default)]
    struct Fixture {
        process: HashMap<String, String>,
        files: Vec<(PathBuf, String)>,
    }

    impl Fixture {
        fn new() -> Self {
            Self::default()
        }

        fn env(mut self, name: &str, value: &str) -> Self {
            self.process.insert(name.into(), value.into());
            self
        }

        fn env_file(mut self, name: &str, text: &str) -> Self {
            self.files.push((path(name), text.into()));
            self
        }

        fn picked(&self) -> impl Iterator<Item = Result<(PathBuf, String), LoadErrorKind>> {
            self.files.clone().into_iter().map(Ok)
        }

        fn layers(&self) -> Layers<'_> {
            read(&self.process, self.picked(), &mut Vec::new()).expect("valid env files")
        }
    }

    #[test]
    fn candidates_list_non_empty_values_highest_first() {
        let fixture = Fixture::new()
            .env("DBMCP_X", "process")
            .env_file("a.env", "DBMCP_X=a\n")
            .env_file("b.env", "\nDBMCP_X=b\n");
        let layers = fixture.layers();
        let candidates: Vec<_> = candidates(&layers, "DBMCP_X").collect();
        assert_eq!(
            candidates,
            [
                ("process", None, Source::Env("DBMCP_X"), true),
                (
                    "b",
                    Some(Path::new("dir")),
                    Source::EnvFile {
                        name: "DBMCP_X",
                        path: path("b.env"),
                        line: 2,
                    },
                    true,
                ),
                (
                    "a",
                    Some(Path::new("dir")),
                    Source::EnvFile {
                        name: "DBMCP_X",
                        path: path("a.env"),
                        line: 1,
                    },
                    false,
                ),
            ]
        );
    }

    #[test]
    fn empty_values_are_unset_and_a_later_empty_env_file_value_clears() {
        let fixture = Fixture::new()
            .env("DBMCP_X", "")
            .env_file("a.env", "DBMCP_X=a\n")
            .env_file("b.env", "DBMCP_X=\n");
        let layers = fixture.layers();
        let candidates: Vec<_> = candidates(&layers, "DBMCP_X")
            .map(|(text, _, _, eligible)| (text, eligible))
            .collect();
        assert_eq!(candidates, [("a", false)], "checked, but cannot win");
    }

    #[test]
    fn warnings_of_files_read_before_a_failure_are_kept() {
        let fixture = Fixture::new()
            .env_file("a.env", "A=${NOPE}\n")
            .env_file("b.env", "B C=1\n");
        let mut warnings = Vec::new();
        let error = read(&fixture.process, fixture.picked(), &mut warnings).expect_err("broken b.env");
        assert_matches!(error, LoadErrorKind::EnvFile { .. }, "{error}");
        assert_eq!(warnings.len(), 1, "{warnings:?}");
    }

    #[test]
    fn an_unset_variable_warning_names_the_setting_of_its_key() {
        let fixture = Fixture::new().env_file("a.env", "A=${NOPE}\nDBMCP_DB_PASSWORD=${NOPE}\n");
        let mut warnings = Vec::new();
        read(&fixture.process, fixture.picked(), &mut warnings).expect("valid env file");
        let facts: Vec<_> = (warnings.iter())
            .map(|warning| (warning.kind, warning.path.as_deref(), warning.to_string()))
            .collect();
        let text = |line: usize, key: &str| {
            let file = path("a.env");
            let file = file.display();
            format!("{file}:{line}: {key}: the \"NOPE\" variable is not set; defaulting to a blank string")
        };
        assert_eq!(
            facts,
            [
                (ProblemKind::UnsetVariable, None, text(1, "A")),
                (
                    ProblemKind::UnsetVariable,
                    Some("database.password"),
                    text(2, "DBMCP_DB_PASSWORD")
                ),
            ]
        );
    }
}
