//! The startup error as an MCP client shows it.
//!
//! The first line stands alone, since Claude Code shows a model only its
//! first 200 characters. Client text is value-filtered; stderr keeps the full text.

use std::path::Path;

use dbmcp_config::Problem;
use dbmcp_policy::RedactorInitError;
use dbmcp_ssh::SshError;
use dbmcp_types::Config;

use crate::error::{Cause, ErrorKind, SourceError, Unserved};

/// The longest first line, in characters, kept within Claude Code's 200.
const FIRST_LINE: usize = 190;

const HINT: &str = "Fix the problem above, then restart the dbmcp server in your MCP client.";

/// Where a required variable's message starts in a rendered problem.
const REQUIRED: &str = "is missing a value";

const SEE_LOG: &str = "details in the server log";

#[derive(Debug)]
pub(super) struct Report {
    /// E.g. `invalid settings`.
    pub(super) class: String,
    /// One line per problem, unfiltered.
    pub(super) problems: Vec<String>,
    /// Load warnings collected before the failure, unfiltered.
    pub(super) warnings: Vec<String>,
}

impl Report {
    /// `None` for a failure of the serving transport; `config` is `Some` once the build began.
    pub(super) fn new(kind: &ErrorKind, config: Option<&Config>) -> Option<Self> {
        match kind {
            ErrorKind::Config(error) => Some(Self {
                class: error.class(),
                problems: texts(&error.problems()),
                warnings: texts(&error.warnings),
            }),
            ErrorKind::Refused {
                class,
                problems,
                warnings,
            } => Some(Self {
                class: (*class).to_owned(),
                problems: problems.clone(),
                warnings: texts(warnings),
            }),
            ErrorKind::Storage(reason) => Some(Self::stated("storage", reason.clone())),
            ErrorKind::Catalog(_) => Some(Self::stated("catalog", format!("it cannot be read; {SEE_LOG}"))),
            ErrorKind::Unserved { catalog: true, .. } => Some(Self::stated(
                "catalog",
                format!("none of its sources can be set up; {SEE_LOG}"),
            )),
            ErrorKind::Unserved { reasons, .. } => Some(Self {
                class: "no source can be set up".to_owned(),
                problems: reasons
                    .iter()
                    .map(|Unserved { id, cause }| {
                        let cause = match cause {
                            Cause::Invalid(reason) => reason.clone(),
                            Cause::SetUp(error) => source(error, config),
                        };
                        format!("source `{id}`: {cause}")
                    })
                    .collect(),
                warnings: Vec::new(),
            }),
            ErrorKind::Source(error) => {
                let class = match error {
                    SourceError::Ssh(_) => "SSH tunnel",
                    SourceError::Privacy(_) => "privacy",
                    SourceError::Closed => "source",
                };
                Some(Self::stated(class, source(error, config)))
            }
            ErrorKind::Panicked => Some(Self::stated(
                "internal error",
                format!("a start step panicked; {SEE_LOG}"),
            )),
            ErrorKind::Transport(_) | ErrorKind::Bind(_) | ErrorKind::Io(_) | ErrorKind::Task => None,
        }
    }

    pub(super) fn stated(class: &str, problem: String) -> Self {
        Self {
            class: class.into(),
            problems: vec![problem],
            warnings: Vec::new(),
        }
    }

    pub(super) fn render(&self, home: Option<&Path>) -> String {
        // A symlinked home, or Windows' `\\?\` form, shows as its canonical path.
        let canonical = home
            .and_then(|home| home.canonicalize().ok())
            .filter(|canonical| Some(canonical.as_path()) != home);
        let clean = |text: &String| fold_home(&fold_home(&cut_required(text), canonical.as_deref()), home);
        let problems: Vec<String> = self.problems.iter().map(clean).collect();
        let mut message = first_line(&self.class, &problems);
        message.push_str("\n\n");
        message.push_str(&self.class);
        message.push(':');
        for problem in &problems {
            message.push_str("\n  - ");
            message.push_str(problem);
        }
        if !self.warnings.is_empty() {
            message.push_str("\nwarnings:");
            for warning in &self.warnings {
                message.push_str("\n  - ");
                message.push_str(&clean(warning));
            }
        }
        message.push_str("\n\n");
        message.push_str(HINT);
        message
    }
}

fn texts(problems: &[Problem]) -> Vec<String> {
    problems.iter().map(ToString::to_string).collect()
}

fn first_line(class: &str, problems: &[String]) -> String {
    let first = problems.first().map_or_default(String::as_str);
    let more = match problems.len() {
        0 | 1 => String::new(),
        n => format!(" (+{} more)", n - 1),
    };
    let head = format!("dbmcp could not start: {class}: ");
    let room = FIRST_LINE.saturating_sub(head.chars().count() + more.chars().count());
    let first = if first.chars().count() > room {
        let cut: String = first.chars().take(room.saturating_sub(1)).collect();
        format!("{cut}…")
    } else {
        first.to_owned()
    };
    format!("{head}{first}{more}")
}

fn source(error: &SourceError, config: Option<&Config>) -> String {
    match error {
        SourceError::Ssh(error) => ssh(error),
        SourceError::Privacy(error) => privacy(error, config),
        SourceError::Closed => error.to_string(),
    }
}

/// Replaces russh's text with a fixed reason.
fn ssh(error: &SshError) -> String {
    match error {
        SshError::KeyParse { path, .. } => format!("failed to parse SSH key {}; {SEE_LOG}", path.display()),
        other => other.to_string(),
    }
}

/// Replaces a redactor init failure's third-party text with a fixed reason.
fn privacy(error: &RedactorInitError, config: Option<&Config>) -> String {
    let model = config
        .into_iter()
        .flat_map(|config| &config.sources)
        .filter_map(|source| source.privacy.as_ref())
        .find_map(|privacy| privacy.model.as_ref());
    match error {
        RedactorInitError::Ner(_) => match model {
            Some(model) => format!("NER model load failed ({}); {SEE_LOG}", model.display()),
            None => format!("NER model load failed; {SEE_LOG}"),
        },
        RedactorInitError::Rng(_) => format!("failed to generate a random privacy key; {SEE_LOG}"),
        RedactorInitError::ModelNotLoaded => error.to_string(),
    }
}

/// Cuts a `${VAR:?msg}` message, keeping `required variable VAR is missing a value`.
fn cut_required(text: &str) -> String {
    match text.find(REQUIRED) {
        Some(at) => text[..at + REQUIRED.len()].to_owned(),
        None => text.to_owned(),
    }
}

/// Rewrites `home`, and paths under it, to start with `~`.
///
/// Only a whole path is folded: `home` must start the text or follow a
/// space, quote, `(` or `=`, and end it or be followed by a separator or
/// punctuation. A root (`/`, `C:\`) is never folded.
fn fold_home(text: &str, home: Option<&Path>) -> String {
    let Some(home) = home.and_then(Path::to_str) else {
        return text.to_owned();
    };
    let home = home.trim_end_matches(['/', '\\']);
    if home.is_empty() || home.ends_with(':') {
        return text.to_owned();
    }
    let starts = |c: char| c.is_whitespace() || matches!(c, '(' | '\'' | '"' | '`' | '=');
    let ends = |c: char| c.is_whitespace() || matches!(c, '/' | '\\' | ':' | ')' | '\'' | '"' | '`' | ',' | ';');
    let mut folded = String::with_capacity(text.len());
    let mut copied = 0;
    for (at, _) in text.match_indices(home) {
        let after = at + home.len();
        if text[..at].chars().next_back().is_none_or(starts) && text[after..].chars().next().is_none_or(ends) {
            folded.push_str(&text[copied..at]);
            folded.push('~');
            copied = after;
        }
    }
    folded.push_str(&text[copied..]);
    folded
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(problems: &[&str]) -> Report {
        Report {
            class: "invalid settings".into(),
            problems: problems.iter().map(|p| (*p).to_owned()).collect(),
            warnings: Vec::new(),
        }
    }

    #[test]
    fn first_line_counts_further_problems() {
        let message = report(&["a: bad", "b: bad", "c: bad"]).render(None);
        assert!(message.starts_with("dbmcp could not start: invalid settings: a: bad (+2 more)\n\n"));
        assert!(message.ends_with(HINT));
    }

    #[test]
    fn first_line_stays_within_budget() {
        let long = "x".repeat(400);
        let message = report(&[&long, "b"]).render(None);
        let first = message.lines().next().expect("first line");
        assert!(first.chars().count() <= FIRST_LINE, "{}", first.chars().count());
        assert!(first.ends_with("… (+1 more)"));
    }

    #[test]
    fn home_folds_to_tilde() {
        let message = report(&["/home/me/p/dbmcp.yaml:3:9: database.port: bad"]).render(Some(Path::new("/home/me")));
        assert!(message.contains("~/p/dbmcp.yaml:3:9"));
        assert!(!message.contains("/home/me"));
    }

    #[test]
    fn canonical_home_folds_to_tilde() {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        let canonical = manifest.canonicalize().expect("manifest dir exists");
        let home = manifest.join("src").join("..");
        let problem = canonical.join("dbmcp.yaml").display().to_string();
        let message = report(&[&problem]).render(Some(&home));
        assert!(
            message.contains(&format!("~{}dbmcp.yaml", std::path::MAIN_SEPARATOR)),
            "{message}"
        );
        assert!(!message.contains(&canonical.display().to_string()), "{message}");
    }

    #[test]
    fn home_folds_only_whole_directories() {
        let message = report(&["/home/me2/dbmcp.yaml: bad"]).render(Some(Path::new("/home/me")));
        assert!(message.contains("/home/me2/dbmcp.yaml"), "{message}");

        let message = report(&["/etc/dbmcp.yaml: bad"]).render(Some(Path::new("/")));
        assert!(
            message.contains("/etc/dbmcp.yaml"),
            "a home of / is not folded: {message}"
        );
    }

    #[test]
    fn home_folds_only_at_the_start_of_a_path() {
        let home = Some(Path::new("/home/me"));
        assert_eq!(
            fold_home("/mnt/backup/home/me/dbmcp.yaml: bad", home),
            "/mnt/backup/home/me/dbmcp.yaml: bad"
        );
        assert_eq!(
            fold_home(
                "failed to read config file /home/me (from --config-file): Is a directory",
                home
            ),
            "failed to read config file ~ (from --config-file): Is a directory"
        );
        assert_eq!(fold_home("'/home/me/a', /home/me/b", home), "'~/a', ~/b");
        assert_eq!(
            fold_home(r"C:\data\dbmcp.yaml: bad", Some(Path::new(r"C:\"))),
            r"C:\data\dbmcp.yaml: bad",
            "a drive root is not folded"
        );
        assert_eq!(
            fold_home(r"C:\Users\me\dbmcp.yaml: bad", Some(Path::new(r"C:\Users\me"))),
            r"~\dbmcp.yaml: bad"
        );
    }

    #[test]
    fn privacy_failures_get_a_fixed_reason() {
        use dbmcp_types::{Source, SourceId, Transport, database, privacy, telemetry};

        let config = |model: Option<&str>| Config {
            transport: Transport::Stdio,
            sources: vec![Source {
                id: SourceId::default(),
                database: database::Config::default(),
                privacy: Some(privacy::Config {
                    model: model.map(Into::into),
                    ..privacy::Config::default()
                }),
                ssh: None,
            }],
            http: None,
            telemetry: Err(telemetry::Off::Mode),
            hotreload: false,
        };
        let problem = |config: &Config| {
            let error = RedactorInitError::Ner("MARKER-ort".into());
            let report = Report::new(&SourceError::Privacy(error).into(), Some(config)).expect("an init failure");
            assert_eq!(report.class, "privacy");
            report.problems.concat()
        };
        assert_eq!(
            problem(&config(Some("/models/ner"))),
            format!("NER model load failed (/models/ner); {SEE_LOG}")
        );
        assert_eq!(problem(&config(None)), format!("NER model load failed; {SEE_LOG}"));
    }

    #[test]
    fn a_named_source_leads_its_problem() {
        let unserved = |catalog| ErrorKind::Unserved {
            catalog,
            reasons: vec![
                Unserved {
                    id: "hr".into(),
                    cause: Cause::Invalid("sources.hr.database.port: bad".into()),
                },
                Unserved {
                    id: "crm".into(),
                    cause: Cause::SetUp(SourceError::Ssh(Box::new(SshError::MissingCredentials))),
                },
            ],
        };
        let problems = |catalog| Report::new(&unserved(catalog), None).expect("a start failure").problems;
        assert_eq!(
            problems(false),
            [
                "source `hr`: sources.hr.database.port: bad".to_owned(),
                format!("source `crm`: {}", SshError::MissingCredentials)
            ]
        );
        assert!(
            !problems(true).concat().contains("crm"),
            "a catalog's reasons stay in the log"
        );
    }

    #[test]
    fn required_message_is_cut_to_the_name() {
        let message =
            report(&["f.yaml:2:13: database.password: required variable DB is missing a value: MARKER-x"]).render(None);
        assert!(message.contains("required variable DB is missing a value"));
        assert!(!message.contains("MARKER"));
    }

    #[test]
    fn warnings_follow_the_problems() {
        let mut report = report(&["a: bad"]);
        report.warnings = vec!["/home/me/f.yaml: the \"X\" variable is not set".into()];
        let message = report.render(Some(Path::new("/home/me")));
        assert!(message.contains("\nwarnings:\n  - ~/f.yaml: the \"X\" variable is not set"));
    }

    #[test]
    fn an_extension_refusal_keeps_its_class_and_the_warnings() {
        let mut options = dbmcp_config::LoadOptions::default();
        options.documents = vec![dbmcp_config::Document::new(
            "f.yaml",
            "database:\n  user: ${AUDIENCE}\n",
        )];
        let kind = ErrorKind::Refused {
            class: "extension",
            problems: vec!["auth: needs the http transport".into()],
            warnings: dbmcp_config::load(&options).expect("valid").warnings,
        };
        let message = Report::new(&kind, None).expect("a start failure").render(None);
        assert!(
            message.starts_with("dbmcp could not start: extension: auth: needs the http transport\n"),
            "{message}"
        );
        assert!(
            message.contains("\nwarnings:\n  - f.yaml:2:9: database.user: the \"AUDIENCE\" variable is not set"),
            "{message}"
        );
    }

    #[test]
    fn a_storage_failure_names_the_storage() {
        let kind = ErrorKind::Storage("store unreachable".into());
        let message = Report::new(&kind, None).expect("a start failure").render(None);
        assert!(
            message.starts_with("dbmcp could not start: storage: store unreachable"),
            "{message}"
        );
    }

    #[test]
    fn runtime_io_errors_are_not_reported() {
        assert!(
            Report::new(&ErrorKind::Io(std::io::Error::other("x")), None).is_none(),
            "a runtime I/O error is not a startup failure"
        );
    }
}
