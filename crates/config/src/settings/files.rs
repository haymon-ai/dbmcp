//! The config files: each YAML file read, interpolated, and structure-checked.
//!
//! A read or parse failure aborts the load, as does an interpolation failure
//! outside an isolated entry. The first file
//! with structure errors is the last file read: its errors are kept for
//! `check` to report beside every value error, so one load reports every
//! problem at once. When isolating, errors inside a `sources:` entry stop no read.

use std::path::{Path, PathBuf};

use dbmcp_env::Lookup;
use indexmap::IndexMap;
use serde_json::{Map, Value};
use serde_saphyr::{Location, MessageFormatter, UserMessageFormatter};

use crate::error::{InputError, LoadErrorKind};
use crate::interpolate;
use crate::node::{self, Node, SpannedNode, leaf};
use crate::registry::Raw;
use crate::schema::{self, Compiled};
use crate::settings::reader::entry_of;
use crate::source::Source;

/// The interpolated config files in list order, plus the stopping file's structure errors.
#[derive(Debug, Default)]
pub(super) struct ConfigFiles {
    files: Vec<(PathBuf, SpannedNode)>,
    structure: Vec<InputError>,
    /// Why entries could not be interpolated, by id; empty unless isolating.
    broken: IndexMap<String, Vec<String>>,
}

impl ConfigFiles {
    /// Parses, interpolates, and structure-checks the config `files`, in order.
    ///
    /// `${}` reads `lookup` and its warnings go to `warnings`, prefixed with
    /// the file path.
    pub(super) fn read(
        files: impl IntoIterator<Item = Result<(PathBuf, String), LoadErrorKind>>,
        lookup: Lookup<'_>,
        schema: &Compiled,
        isolates: bool,
        warnings: &mut Vec<String>,
    ) -> Result<Self, LoadErrorKind> {
        let own = |path: &str| isolates && entry_of(path).is_some();
        let mut parsed = Vec::new();
        let mut structure = Vec::new();
        let mut broken: IndexMap<String, Vec<String>> = IndexMap::new();
        for file in files {
            let (path, text) = file?;
            let mut tree = node::parse(&text).map_err(|error| {
                let location = error
                    .location()
                    .filter(|l| l.line() > 0)
                    .map_or_default(|l| format!("{}:{}: ", l.line(), l.column()));
                let message = UserMessageFormatter.format_message(&error);
                let message = message.lines().next().unwrap_or_default();
                LoadErrorKind::Parse {
                    errors: vec![format!("{}:{location}{message}", path.display())],
                    path: path.clone(),
                }
            })?;
            let in_file = |messages: &[String]| -> Vec<String> {
                messages.iter().map(|m| format!("{}:{m}", path.display())).collect()
            };
            let outcome = interpolate::interpolate(&mut tree, lookup);
            warnings.extend(in_file(&outcome.warnings));
            if outcome.errors.iter().any(|(key, _)| !own(key)) {
                return Err(LoadErrorKind::Interpolate {
                    errors: in_file(&outcome.messages()),
                    path,
                });
            }
            for (key, message) in &outcome.errors {
                let id = entry_of(key).expect("checked above");
                let reasons = broken.entry(id.to_owned()).or_default();
                reasons.push(format!("{}:{message}", path.display()));
            }
            let errors = schema::validate(&tree, &path, schema);
            parsed.push((path, tree));
            let stops = errors.iter().any(|error| !own(&error.path));
            structure.extend(errors);
            if stops {
                break;
            }
        }
        Ok(Self {
            files: parsed,
            structure,
            broken,
        })
    }

    /// Relative paths in the interpolated `entry` resolve against the parent of `path`.
    pub(super) fn entry(id: &str, entry: SpannedNode, path: PathBuf) -> Self {
        let mapping = |key: &str, value| {
            let entries = IndexMap::from([(key.to_owned(), (Location::UNKNOWN, value))]);
            node::unlocated(Node::Map(entries))
        };
        let tree = mapping("sources", mapping(id, entry));
        Self {
            structure: schema::validate(&tree, &path, &schema::CORE),
            files: vec![(path, tree)],
            broken: IndexMap::new(),
        }
    }

    pub(super) fn broken(&self) -> &IndexMap<String, Vec<String>> {
        &self.broken
    }

    /// Whether a root key like `sources.hr` reads as the path of an entry.
    pub(super) fn ambiguous(&self) -> bool {
        self.files.iter().any(|(_, root)| match &root.value {
            Node::Map(keys) => keys.keys().any(|key| key.starts_with("sources.")),
            _ => false,
        })
    }

    pub(super) fn structure(&self) -> &[InputError] {
        &self.structure
    }

    /// Returns the node at the dotted `path` in each file setting it, last first.
    ///
    /// Each value comes with its file's directory, which relative paths
    /// resolve against. A null or unset value is yielded too; its setting's
    /// check treats it as unset, so an earlier file shows through.
    pub(super) fn candidates(&self, path: &str) -> impl Iterator<Item = (Raw<'_>, Source)> {
        self.files.iter().rev().filter_map(move |(file, root)| {
            let node = leaf(root, path)?;
            let source = Source::File {
                path: file.clone(),
                line: node.referenced.line(),
                column: node.referenced.column(),
            };
            let dir = file.parent().unwrap_or(Path::new(""));
            Some((Raw::Node { node: &node.value, dir }, source))
        })
    }

    /// Returns each `sources:` entry id with its first key, in the order the files first name them.
    ///
    /// A key declares its entry whatever its value, null included.
    pub(super) fn entries(&self) -> Vec<(&str, Source)> {
        let mut entries: Vec<(&str, Source)> = Vec::new();
        for (file, root) in &self.files {
            let Some(SpannedNode {
                value: Node::Map(ids), ..
            }) = leaf(root, "sources")
            else {
                continue;
            };
            for (id, (key, _)) in ids {
                if entries.iter().all(|(seen, _)| seen != id) {
                    let source = Source::File {
                        path: file.clone(),
                        line: key.line(),
                        column: key.column(),
                    };
                    entries.push((id, source));
                }
            }
        }
        entries
    }

    /// Merges the root `sections` of every file in list order: later wins per key, lists replace, null is a no-op.
    pub(super) fn merged(&self, sections: &[String]) -> Map<String, Value> {
        let mut merged = Map::new();
        for (_, root) in &self.files {
            for section in sections {
                if let Some(node) = leaf(root, section) {
                    merge_into(&mut merged, section, &node.value);
                }
            }
        }
        merged
    }

    pub(super) fn paths(&self) -> impl Iterator<Item = &Path> {
        self.files.iter().map(|(path, _)| path.as_path())
    }

    pub(super) fn position(&self, path: &Path) -> Option<usize> {
        self.files.iter().position(|(file, _)| file == path)
    }
}

fn merge_into(map: &mut Map<String, Value>, key: &str, node: &Node) {
    match node {
        Node::Null => {}
        Node::Map(entries) => {
            let slot = map.entry(key).or_insert_with(|| Value::Object(Map::new()));
            if !slot.is_object() {
                *slot = Value::Object(Map::new());
            }
            let Value::Object(inner) = slot else {
                unreachable!("made an object above");
            };
            for (child, (_, value)) in entries {
                merge_into(inner, child, &value.value);
            }
        }
        node => {
            map.insert(key.to_owned(), schema::to_json(node));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::CORE;

    fn path(name: &str) -> PathBuf {
        Path::new("dir").join(name)
    }

    #[derive(Default)]
    struct Fixture {
        files: Vec<(PathBuf, String)>,
    }

    impl Fixture {
        fn new() -> Self {
            Self::default()
        }

        fn config(mut self, name: &str, text: &str) -> Self {
            self.files.push((path(name), text.into()));
            self
        }

        fn read(&self) -> ConfigFiles {
            let picked = self.files.clone().into_iter().map(Ok);
            ConfigFiles::read(picked, &|_| None, &CORE, false, &mut Vec::new()).expect("readable config files")
        }
    }

    fn sources(files: &ConfigFiles, path: &str) -> Vec<(Source, PathBuf)> {
        files
            .candidates(path)
            .map(|(raw, source)| {
                let Raw::Node { dir, .. } = raw else {
                    panic!("config candidates are nodes");
                };
                (source, dir.to_path_buf())
            })
            .collect()
    }

    #[test]
    fn candidates_come_last_file_first_with_source_and_directory() {
        let fixture = Fixture::new()
            .config("a.yaml", "database:\n  host: a\n")
            .config("sub/b.yaml", "\ndatabase:\n    host: b\n");
        let files = fixture.read();
        assert_eq!(
            sources(&files, "database.host"),
            [
                (
                    Source::File {
                        path: path("sub/b.yaml"),
                        line: 3,
                        column: 11,
                    },
                    path("sub"),
                ),
                (
                    Source::File {
                        path: path("a.yaml"),
                        line: 2,
                        column: 9,
                    },
                    path(""),
                ),
            ]
        );
        assert_eq!(files.position(&path("sub/b.yaml")), Some(1));
        assert!(files.structure().is_empty());
    }

    #[test]
    fn files_without_the_key_yield_nothing_and_null_is_yielded() {
        let fixture = Fixture::new()
            .config("a.yaml", "database:\n  host: a\n")
            .config("b.yaml", "database:\n  host:\n")
            .config("c.yaml", "log_level: warn\n");
        let candidates: Vec<_> = fixture
            .read()
            .candidates("database.host")
            .map(|(raw, _)| match raw {
                Raw::Node { node, .. } => node.clone(),
                Raw::Text(_) | Raw::EnvFile { .. } => panic!("config candidates are nodes"),
            })
            .collect();
        assert_eq!(candidates, [Node::Null, Node::Str("a".into())]);
    }

    #[test]
    fn reading_stops_at_the_first_file_with_structure_errors_and_keeps_them() {
        let fixture = Fixture::new()
            .config("a.yaml", "database:\n  host: a\n")
            .config("b.yaml", "database:\n  hots: b\n")
            .config("c.yaml", "database:\n  host: c\n");
        let files = fixture.read();
        assert_eq!(files.candidates("database.host").count(), 1, "c.yaml is not read");
        let structure: Vec<_> = files.structure().iter().map(ToString::to_string).collect();
        assert_eq!(structure.len(), 1, "{structure:?}");
        assert!(structure[0].contains("database.hots"), "{structure:?}");
    }
}
