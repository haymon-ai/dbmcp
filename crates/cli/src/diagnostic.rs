//! The startup error as an MCP client shows it.
//!
//! [`Report`] holds a failure's class, its problems, and the load
//! warnings; [`Report::render`] turns them into the JSON-RPC error message
//! the stdio responder sends. The first line stands alone, since Claude
//! Code shows a model only its first 200 characters. Values are filtered
//! for the client only: the home directory becomes `~`, a `${VAR:?msg}`
//! message is cut to the variable's name, and third-party texts become a
//! fixed reason. stderr keeps the full text.

use std::path::Path;

use dbmcp_sqlite::RedactorInitError;
use dbmcp_ssh::SshError;
use dbmcp_types::Config;

use crate::args::EnvironmentError;
use crate::error::ErrorKind;

/// The longest first line, in characters, kept within Claude Code's 200.
const FIRST_LINE: usize = 190;

/// The fix hint closing every message.
const HINT: &str = "Fix the problem above, then restart the dbmcp server in your MCP client.";

/// Where a required variable's message starts in a rendered problem.
const REQUIRED: &str = "is missing a value";

/// Points to the full text a fixed reason replaces.
const SEE_LOG: &str = "details in the server log";

/// A startup failure, split for the client's message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Report {
    /// The failure's class, e.g. `invalid settings`.
    pub(crate) class: String,
    /// One line per problem, unfiltered.
    pub(crate) problems: Vec<String>,
    /// Load warnings collected before the failure, unfiltered.
    pub(crate) warnings: Vec<String>,
}

impl Report {
    /// Builds the report for an error that happens before the config loads.
    ///
    /// Returns `None` for errors raised later, e.g. once a transport runs.
    pub(crate) fn early(kind: &ErrorKind) -> Option<Self> {
        let (class, problems, warnings) = match kind {
            ErrorKind::Arguments(error) => ("invalid arguments".into(), vec![arguments(error)], Vec::new()),
            ErrorKind::Environment(error) => (environment_class(error).into(), vec![error.to_string()], Vec::new()),
            ErrorKind::Config(error) => (error.class(), error.problems(), error.warnings.clone()),
            _ => return None,
        };
        Some(Self {
            class,
            problems,
            warnings,
        })
    }

    /// Builds the report for a server init failure under `config`.
    ///
    /// Returns `None` for errors that are not init failures.
    pub(crate) fn init(kind: &ErrorKind, config: &Config) -> Option<Self> {
        let (class, problem) = match kind {
            ErrorKind::Ssh(error) => ("SSH tunnel", ssh(error)),
            ErrorKind::Privacy(error) => ("privacy", privacy(error, config)),
            _ => return None,
        };
        Some(Self {
            class: class.into(),
            problems: vec![problem],
            warnings: Vec::new(),
        })
    }

    /// Renders the client's message, folding `home` and its canonical path to `~`.
    pub(crate) fn render(&self, home: Option<&Path>) -> String {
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

/// Builds the standalone first line, at most [`FIRST_LINE`] characters.
fn first_line(class: &str, problems: &[String]) -> String {
    let first = problems.first().map_or("", String::as_str);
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

/// Renders a clap error as one line, never echoing an argument's value.
///
/// The line is built from clap's error kind and the flag's name alone;
/// clap's own text quotes values and positional tokens, so it stays on stderr.
fn arguments(error: &clap::Error) -> String {
    use clap::error::{ContextKind, ContextValue, ErrorKind as Clap};

    let context = |kind| match error.get(kind) {
        Some(ContextValue::String(text)) => Some(text.as_str()),
        _ => None,
    };
    let flag = context(ContextKind::InvalidArg).and_then(flag_name);
    let quoted = flag.map_or_else(String::new, |flag| format!(" '{flag}'"));
    let mut line = match error.kind() {
        Clap::UnknownArgument if flag.is_none() => {
            "unexpected argument found; dbmcp takes no positional arguments".to_owned()
        }
        Clap::UnknownArgument => format!("unexpected argument{quoted} found"),
        Clap::InvalidValue if context(ContextKind::InvalidValue).is_some_and(str::is_empty) => {
            format!("a value is required for{quoted} but none was supplied")
        }
        Clap::InvalidValue | Clap::ValueValidation => format!("invalid value for{quoted}"),
        Clap::TooManyValues | Clap::NoEquals => format!("unexpected value for{quoted}"),
        Clap::ArgumentConflict => format!("argument{quoted} cannot be used with another argument"),
        Clap::InvalidUtf8 => "an argument is not valid UTF-8".to_owned(),
        _ => "invalid command line".to_owned(),
    };
    // clap suggests only dbmcp's own flags, so the tip echoes no input.
    if let Some(suggested) = context(ContextKind::SuggestedArg).and_then(flag_name) {
        line.push_str("; tip: a similar argument exists: '");
        line.push_str(suggested);
        line.push('\'');
    }
    line
}

/// Returns the flag name in clap's rendering of an argument, if it is one.
///
/// Drops `=value` and clap's ` <PATH>` placeholder; anything but a plain
/// `--name` or `-n` is `None`, so a value never passes as a name.
fn flag_name(arg: &str) -> Option<&str> {
    let name = arg.split([' ', '=']).next()?;
    let body = name.strip_prefix("--").or_else(|| name.strip_prefix('-'))?;
    let plain = !body.is_empty()
        && body.len() <= 40
        && body.starts_with(|c: char| c.is_ascii_alphanumeric())
        && body.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    plain.then_some(name)
}

/// Names the step behind a `load_options` error.
const fn environment_class(error: &EnvironmentError) -> &'static str {
    match error {
        EnvironmentError::NotUtf8(_) => "invalid environment",
        EnvironmentError::WorkingDir(_) => "cannot read the working directory",
    }
}

/// Renders an SSH start failure, replacing russh's text with a fixed reason.
fn ssh(error: &SshError) -> String {
    match error {
        SshError::KeyParse { path, .. } => format!("failed to parse SSH key {}; {SEE_LOG}", path.display()),
        other => other.to_string(),
    }
}

/// Replaces a handler init failure's third-party text with a fixed reason.
fn privacy(error: &RedactorInitError, config: &Config) -> String {
    match error {
        RedactorInitError::Ner(_) => match config.privacy.as_ref().and_then(|privacy| privacy.model.as_ref()) {
            Some(model) => format!("NER model load failed ({}); {SEE_LOG}", model.display()),
            None => format!("NER model load failed; {SEE_LOG}"),
        },
        RedactorInitError::Rng(_) => format!("failed to generate a random privacy key; {SEE_LOG}"),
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
        use dbmcp_types::{Transport, database, privacy, telemetry};

        let config = |model: Option<&str>| Config {
            transport: Transport::Stdio,
            database: database::Config::default(),
            http: None,
            privacy: Some(privacy::Config {
                model: model.map(Into::into),
                ..privacy::Config::default()
            }),
            ssh: None,
            telemetry: Err(telemetry::Off::Mode),
        };
        let problem = |config: &Config| {
            let error = RedactorInitError::Ner("MARKER-ort".into());
            let report = Report::init(&ErrorKind::Privacy(error), config).expect("an init failure");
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
    fn positional_argument_is_never_echoed() {
        let error = crate::cli::command("dbmcp", "0.0.0")
            .try_get_matches_from(["dbmcp", "MARKER-positional"])
            .expect_err("positional is rejected");
        let line = arguments(&error);
        assert_eq!(line, "unexpected argument found; dbmcp takes no positional arguments");
    }

    fn clap_line(args: &[&str]) -> String {
        let error = crate::cli::command("dbmcp", "0.0.0")
            .try_get_matches_from(args)
            .expect_err("arguments are rejected");
        arguments(&error)
    }

    #[test]
    fn argument_values_are_never_echoed() {
        for args in [
            &["dbmcp", "--help=MARKER-value"][..],
            &["dbmcp", "--version=MARKER-value"],
            &["dbmcp", "-- MARKER-value"],
            &["dbmcp", "--config-file=a", "MARKER-value"],
            &["dbmcp", "-xMARKER-value"],
            &["dbmcp", "--password=MARKER-value"],
        ] {
            let line = clap_line(args);
            assert!(!line.contains("MARKER"), "{args:?}: {line}");
            assert!(!line.contains("For more information"), "{args:?}: {line}");
        }
    }

    #[test]
    fn missing_value_names_the_flag() {
        assert_eq!(
            clap_line(&["dbmcp", "--config-file"]),
            "a value is required for '--config-file' but none was supplied"
        );
    }

    #[test]
    fn flag_names_are_plain() {
        assert_eq!(flag_name("--config-file <PATH>"), Some("--config-file"));
        assert_eq!(flag_name("--help=secret"), Some("--help"));
        assert_eq!(flag_name("-x"), Some("-x"));
        for arg in ["--", "-- X", "stdio", "--a/b", "---x", "-"] {
            assert_eq!(flag_name(arg), None, "{arg}");
        }
    }

    #[test]
    fn only_environment_errors_are_early_io_errors() {
        let io = || std::io::Error::other("x");
        assert!(
            Report::early(&ErrorKind::Io(io())).is_none(),
            "a runtime I/O error is not a startup failure"
        );
        let class = |error| Report::early(&ErrorKind::Environment(error)).map(|report| report.class);
        assert_eq!(
            class(EnvironmentError::WorkingDir(io())).as_deref(),
            Some("cannot read the working directory")
        );
        assert_eq!(
            class(EnvironmentError::NotUtf8("DBMCP_DB_NAME".into())).as_deref(),
            Some("invalid environment")
        );
    }

    #[test]
    fn unknown_flag_keeps_name_and_tip() {
        let error = crate::cli::command("dbmcp", "0.0.0")
            .try_get_matches_from(["dbmcp", "--config-filex", "a"])
            .expect_err("unknown flag is rejected");
        let line = arguments(&error);
        assert!(line.starts_with("unexpected argument '--config-filex' found"), "{line}");
        assert!(line.contains("tip:"), "{line}");
        assert!(!line.contains("Usage"), "{line}");
    }
}
