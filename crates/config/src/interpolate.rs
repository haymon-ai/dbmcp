//! `${}` interpolation over every string value of the YAML tree.
//!
//! Keys are never touched, and errors are sorted by key path. Casting to each
//! setting's type happens afterwards, in `settings::check`.

use std::path::Path;

use dbmcp_env::{Lookup, TemplateError};
use serde_saphyr::Location;

use crate::node::{Node, SpannedNode};
use crate::problem::{Problem, ProblemKind};
use crate::source::Source;

/// The problems of one interpolation pass, each about the setting at its key path.
#[derive(Debug, Default)]
pub(crate) struct Outcome {
    /// Unset variables read without a default.
    pub(crate) warnings: Vec<Problem>,
    /// Malformed templates and failed `?` / `:?` references.
    pub(crate) errors: Vec<Problem>,
}

/// `file` is where `root` was read from; a value without a line gets no location.
///
/// Without a `lookup`, a value that depends on a variable not [`reserved`] becomes [`Node::Unknown`].
pub(crate) fn interpolate(root: &mut SpannedNode, file: Option<&Path>, lookup: Option<Lookup<'_>>) -> Outcome {
    let mut outcome = Outcome::default();
    walk(root, "", file, lookup, &mut outcome);
    outcome.errors.sort_by(|a, b| a.path.cmp(&b.path));
    outcome
}

/// Whether an entry checked on its own never sees the variable, even when it is set.
pub(crate) fn reserved(name: &str) -> bool {
    name.starts_with("DBMCP_")
}

fn walk(node: &mut SpannedNode, path: &str, file: Option<&Path>, lookup: Option<Lookup<'_>>, outcome: &mut Outcome) {
    let at = || match (file, node.referenced) {
        (None, _) | (_, Location::UNKNOWN) => None,
        (Some(file), location) => Some(Source::File {
            path: file.to_path_buf(),
            line: location.line(),
            column: location.column(),
        }),
    };
    match &mut node.value {
        Node::Str(text) => {
            let mut unset = Vec::new();
            let value = match lookup {
                Some(lookup) => dbmcp_env::substitute(text, lookup, &mut unset).map(Some),
                None => dbmcp_env::literal(text, &reserved),
            };
            match value {
                Ok(value) => node.value = value.map_or(Node::Unknown, Node::Str),
                Err(error) => outcome.errors.push(failed(&error, path).about(path).located(at())),
            }
            let unset = unset
                .iter()
                .map(|name| Problem::blank(path, name).about(path).located(at()));
            outcome.warnings.extend(unset);
        }
        Node::Seq(items) => {
            for (i, item) in items.iter_mut().enumerate() {
                walk(item, &format!("{path}[{i}]"), file, lookup, outcome);
            }
        }
        Node::Map(entries) => {
            for (key, (_, value)) in entries.iter_mut() {
                let child = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                walk(value, &child, file, lookup, outcome);
            }
        }
        Node::Null
        | Node::Bool(_)
        | Node::Int(_)
        | Node::UInt(_)
        | Node::Float(_)
        | Node::Unknown
        | Node::Unsupported(_) => {}
    }
}

/// The problem of a failed template, worded `lead: error`.
///
/// The text of a `${VAR:?text}` is the value: it can hold a part of the template's literal text.
pub(crate) fn failed(error: &TemplateError, lead: &str) -> Problem {
    match error {
        TemplateError::Invalid => Problem::new(ProblemKind::Malformed, format!("{lead}: {error}")),
        TemplateError::MissingRequired { name, reason } => {
            let free = TemplateError::MissingRequired {
                name: name.clone(),
                reason: String::new(),
            };
            let problem = Problem::new(ProblemKind::UnsetVariable, format!("{lead}: {free}"));
            if reason.is_empty() {
                problem
            } else {
                problem.quoting(reason, format!("{lead}: {error}"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node;

    fn env(name: &str) -> Option<String> {
        match name {
            "HOST" => Some("db.internal".into()),
            "PORT" => Some("5432".into()),
            _ => None,
        }
    }

    fn get<'a>(root: &'a SpannedNode, path: &[&str]) -> &'a Node {
        path.iter().fold(&root.value, |node, key| match node {
            Node::Map(map) => &map[*key].1.value,
            other => panic!("not a mapping: {other:?}"),
        })
    }

    #[test]
    fn substitutes_values_in_sections_and_sequences() {
        let mut root =
            node::parse("database:\n  host: ${HOST}\n  port: ${PORT}\nhttp:\n  allowed_hosts: [\"$HOST\", x]\n")
                .expect("valid yaml");
        let outcome = interpolate(&mut root, None, Some(&env));
        assert!(outcome.errors.is_empty() && outcome.warnings.is_empty(), "{outcome:?}");
        assert_eq!(get(&root, &["database", "host"]), &Node::Str("db.internal".into()));
        assert_eq!(get(&root, &["database", "port"]), &Node::Str("5432".into()));
        let Node::Seq(items) = get(&root, &["http", "allowed_hosts"]) else {
            panic!("sequence");
        };
        assert_eq!(items[0].value, Node::Str("db.internal".into()));
    }

    #[test]
    fn keys_are_never_substituted() {
        let mut root = node::parse("${HOST}: 1\n").expect("valid yaml");
        interpolate(&mut root, None, Some(&env));
        assert_eq!(get(&root, &["${HOST}"]), &Node::Int(1));
    }

    #[test]
    fn errors_are_collected_sorted_by_path_without_values() {
        let mut root =
            node::parse("ssh:\n  host: ${A:?need A}\ndatabase:\n  password: \"s3cret${\"\n").expect("valid yaml");
        let outcome = interpolate(&mut root, Some(Path::new("f.yaml")), Some(&env));
        let messages: Vec<String> = outcome.errors.iter().map(ToString::to_string).collect();
        assert_eq!(
            messages,
            [
                "f.yaml:4:13: database.password: invalid interpolation format; escape a literal $ as $$",
                "f.yaml:2:9: ssh.host: required variable A is missing a value: need A",
            ]
        );
        assert!(!messages.concat().contains("s3cret"));
        let facts: Vec<_> = (outcome.errors.iter())
            .map(|problem| (problem.kind, problem.path.as_deref(), problem.value.as_deref()))
            .collect();
        assert_eq!(
            facts,
            [
                (ProblemKind::Malformed, Some("database.password"), None),
                (ProblemKind::UnsetVariable, Some("ssh.host"), Some("need A")),
            ]
        );
    }

    #[test]
    fn the_text_of_a_required_reference_stays_out_of_the_value_free_form() {
        let mut root = node::parse("database:\n  password: \"abc${X?MARKER}\"\n").expect("valid yaml");
        let outcome = interpolate(&mut root, Some(Path::new("f.yaml")), Some(&env));
        let [problem] = outcome.errors.as_slice() else {
            panic!("one error: {outcome:?}");
        };
        assert_eq!(problem.value.as_deref(), Some("MARKER"));
        assert_eq!(
            problem.to_string(),
            "f.yaml:2:13: database.password: required variable X is missing a value: MARKER"
        );
        assert_eq!(
            problem.value_free().to_string(),
            "f.yaml:2:13: database.password: required variable X is missing a value"
        );
        assert_eq!(
            problem.reason,
            "database.password: required variable X is missing a value"
        );
    }

    #[test]
    fn unset_variables_warn_and_become_empty() {
        let mut root = node::parse("database:\n  user: ${NOPE}\n").expect("valid yaml");
        let outcome = interpolate(&mut root, None, Some(&env));
        assert_eq!(get(&root, &["database", "user"]), &Node::Str(String::new()));
        let [warning] = outcome.warnings.as_slice() else {
            panic!("one warning: {outcome:?}");
        };
        assert_eq!(
            warning.to_string(),
            "database.user: the \"NOPE\" variable is not set; defaulting to a blank string"
        );
        assert_eq!(warning.kind, ProblemKind::UnsetVariable);
        assert_eq!(warning.path.as_deref(), Some("database.user"));
        assert_eq!(warning.location, None);
    }
}
