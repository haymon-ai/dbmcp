//! One load problem or warning as fields, so that no caller reads its wording.

use std::fmt;

use crate::registry::Setting;
use crate::source::Source;

/// One problem or warning of a load or of an entry check.
///
/// `Display` writes the location, then the reason with the value in it.
/// [`value_free`](Self::value_free) writes the same without the value.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// Key path of the setting, such as `http.port` or `auth.scopes[0]`.
    ///
    /// Inside `sources:` it starts with `sources.<id>.`, but an entry check leaves
    /// that out. `None` when the problem is about no one setting.
    pub path: Option<String>,
    /// Where the value is; `None` when no input holds it or the reason names it.
    pub location: Option<Source>,
    pub kind: ProblemKind,
    /// The whole message after the location, value-free.
    ///
    /// It names `path` itself, or the setting's env name in an env file.
    /// `'...'` stands where `Display` quotes the value; the text of a
    /// `${VAR:?text}` is left out.
    pub reason: String,
    /// The free-form value `Display` shows: a setting's value, or the text of a `${VAR:?text}`.
    ///
    /// A setting's value can come from a `${}` variable.
    pub value: Option<String>,
    /// `reason` with `value` in it.
    quoted: Option<String>,
}

/// What kind of problem a [`Problem`] is.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProblemKind {
    /// A `${}` reference reads a variable that is not set, or one that `:?` finds empty.
    UnsetVariable,
    /// A `${` is no valid reference.
    Malformed,
    /// A file that a setting or a file list names does not exist.
    MissingFile,
    /// A config file or an env file cannot be read.
    Unreadable,
    /// A config file or an env file cannot be parsed.
    Syntax,
    /// A key or a value breaks a rule.
    Invalid,
    /// A setting is set, but has no effect.
    Ignored,
}

impl Problem {
    /// A problem about no one setting.
    pub(crate) fn new(kind: ProblemKind, reason: impl Into<String>) -> Self {
        Self {
            path: None,
            location: None,
            kind,
            reason: reason.into(),
            value: None,
            quoted: None,
        }
    }

    /// A problem that reads `path: text`.
    pub(crate) fn setting(kind: ProblemKind, path: &str, text: impl fmt::Display) -> Self {
        Self::new(kind, format!("{path}: {text}")).about(path)
    }

    /// An unset variable that became a blank string; reads `lead: text`.
    pub(crate) fn blank(lead: &str, name: &str) -> Self {
        let reason = format!("{lead}: the \"{name}\" variable is not set; defaulting to a blank string");
        Self::new(ProblemKind::UnsetVariable, reason)
    }

    pub(crate) fn about(mut self, path: impl Into<String>) -> Self {
        self.path = Some(path.into());
        self
    }

    /// Names the setting that the env file key `key` sets; any other key is no setting.
    pub(crate) fn about_env(self, key: &str) -> Self {
        match Setting::of_env(key) {
            Some(setting) => self.about(setting.path),
            None => self,
        }
    }

    pub(crate) fn located(mut self, location: Option<Source>) -> Self {
        self.location = location;
        self
    }

    pub(crate) fn quoting(mut self, value: &str, quoted: String) -> Self {
        self.value = Some(value.to_owned());
        self.quoted = Some(quoted);
        self
    }

    /// A view whose `Display` leaves out the value.
    #[must_use]
    pub fn value_free(&self) -> ValueFree<'_> {
        ValueFree(self)
    }

    fn write(&self, f: &mut fmt::Formatter<'_>, reason: &str) -> fmt::Result {
        if let Some(location) = &self.location {
            write!(f, "{location}: ")?;
        }
        f.write_str(reason)
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write(f, self.quoted.as_deref().unwrap_or(&self.reason))
    }
}

/// A [`Problem`] without its value; see [`Problem::value_free`].
#[derive(Debug, Clone, Copy)]
pub struct ValueFree<'a>(&'a Problem);

impl fmt::Display for ValueFree<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.write(f, &self.0.reason)
    }
}

/// The paths of the settings in `problems` whose variable is not set, each once, in order.
pub(crate) fn unset<'a>(problems: impl IntoIterator<Item = &'a Problem>) -> Vec<String> {
    let mut paths: Vec<String> = Vec::new();
    for problem in problems {
        if problem.kind == ProblemKind::UnsetVariable
            && let Some(path) = &problem.path
            && !paths.contains(path)
        {
            paths.push(path.clone());
        }
    }
    paths
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file() -> Source {
        Source::File {
            path: "/etc/dbmcp.yaml".into(),
            line: 3,
            column: 9,
        }
    }

    #[test]
    fn display_is_the_location_then_the_reason() {
        let problem = Problem::setting(ProblemKind::Invalid, "http.port", "must be at least 1");
        assert_eq!(problem.to_string(), "http.port: must be at least 1");
        assert_eq!(problem.path.as_deref(), Some("http.port"));

        let located = problem.located(Some(file()));
        assert_eq!(
            located.to_string(),
            "/etc/dbmcp.yaml:3:9: http.port: must be at least 1"
        );
        assert_eq!(located.value_free().to_string(), located.to_string());
    }

    #[test]
    fn only_display_shows_the_value() {
        let problem = Problem::new(ProblemKind::Invalid, "http.allowed_hosts: duplicate entry '...'")
            .about("http.allowed_hosts")
            .quoting(
                "it's a: secret",
                "http.allowed_hosts: duplicate entry 'it's a: secret'".into(),
            );

        assert_eq!(
            problem.to_string(),
            "http.allowed_hosts: duplicate entry 'it's a: secret'"
        );
        assert_eq!(
            problem.value_free().to_string(),
            "http.allowed_hosts: duplicate entry '...'"
        );
        assert_eq!(problem.value.as_deref(), Some("it's a: secret"));
        assert!(!problem.reason.contains("secret"));
    }

    #[test]
    fn unset_lists_each_setting_of_an_unset_variable_once() {
        let problems = [
            Problem::setting(ProblemKind::UnsetVariable, "auth.audience", "unset"),
            Problem::setting(ProblemKind::Malformed, "auth.issuer", "malformed"),
            Problem::new(ProblemKind::UnsetVariable, "/etc/a.env:1: KEY: unset"),
            Problem::setting(ProblemKind::UnsetVariable, "auth.scopes[0]", "unset"),
            Problem::setting(ProblemKind::UnsetVariable, "auth.audience", "unset"),
        ];
        assert_eq!(unset(&problems), ["auth.audience", "auth.scopes[0]"]);
    }
}
