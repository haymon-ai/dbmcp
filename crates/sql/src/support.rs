//! Supported database versions and the tier of a running server.
//!
//! [`supported`] lists the lines CI tests per backend, edited by hand with
//! the CI version matrix. Until [`settled`], each new connection reads the
//! server version, parses it into a [`Line`], detects a fork [`Variant`], and
//! hands the result to [`report`]. The first report per process settles the
//! check: it classifies the server into a tier and, outside Supported, logs
//! the one startup warning. A failed read reports nothing, so the next
//! connection tries again. Nothing is refused by tier.

use std::fmt;
use std::sync::OnceLock;

use dbmcp_types::database;
use tracing::{debug, warn};

/// A release line: a `PostgreSQL` major, or a `major.minor` elsewhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Line {
    major: u32,
    minor: Option<u32>,
}

impl Line {
    /// Builds a `major.minor` line.
    #[must_use]
    pub const fn new(major: u32, minor: u32) -> Self {
        Self {
            major,
            minor: Some(minor),
        }
    }

    /// Builds a major-only line, as `PostgreSQL` numbers them.
    #[must_use]
    pub const fn major(major: u32) -> Self {
        Self { major, minor: None }
    }

    /// Reads the leading `major.minor` of a version string.
    ///
    /// Fits `MySQL`/`MariaDB` `VERSION()` and `SQLite` `sqlite_version()`,
    /// such as `11.8.9-MariaDB-ubu2404` → 11.8. `None` without both numbers.
    #[must_use]
    pub fn parse(version: &str) -> Option<Self> {
        let (major, rest) = version.split_once('.')?;
        let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
        let minor = &rest[..end];
        if !major.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        Some(Self::new(major.parse().ok()?, minor.parse().ok()?))
    }

    /// Reads a `PostgreSQL` `server_version_num`, such as `170004` → 17.
    ///
    /// Before 10 a line had two parts, so `90624` → 9.6.
    #[must_use]
    pub const fn from_version_num(num: u32) -> Self {
        if num < 100_000 {
            Self::new(num / 10_000, num / 100 % 100)
        } else {
            Self::major(num / 10_000)
        }
    }
}

impl fmt::Display for Line {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.minor {
            Some(minor) => write!(f, "{}.{minor}", self.major),
            None => write!(f, "{}", self.major),
        }
    }
}

/// Lines `PostgreSQL` CI tests.
const POSTGRES: &[Line] = &[
    Line::major(15),
    Line::major(16),
    Line::major(17),
    Line::major(18),
    Line::major(19),
];

/// Lines `MySQL` CI tests.
const MYSQL: &[Line] = &[Line::new(8, 4), Line::new(9, 7), Line::new(26, 10)];

/// Lines `MariaDB` CI tests.
const MARIADB: &[Line] = &[
    Line::new(10, 11),
    Line::new(11, 4),
    Line::new(11, 8),
    Line::new(12, 3),
    Line::new(13, 0),
];

/// The bundled `SQLite` line.
const SQLITE: &[Line] = &[Line::new(3, 54)];

/// Returns the Supported lines for `backend`, ascending.
#[must_use]
pub const fn supported(backend: database::Backend) -> &'static [Line] {
    match backend {
        database::Backend::Postgres => POSTGRES,
        database::Backend::Mysql => MYSQL,
        database::Backend::Mariadb => MARIADB,
        database::Backend::Sqlite => SQLITE,
    }
}

/// A fork or re-implementation the server identified itself as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Variant {
    /// Amazon Aurora `MySQL`.
    AuroraMysql,
    /// Amazon Aurora `PostgreSQL`.
    AuroraPostgres,
    /// `TiDB`.
    Tidb,
    /// `CockroachDB`.
    Cockroachdb,
    /// `YugabyteDB`.
    Yugabytedb,
    /// Vitess, including `PlanetScale`.
    Vitess,
}

impl fmt::Display for Variant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::AuroraMysql => "Aurora MySQL",
            Self::AuroraPostgres => "Aurora PostgreSQL",
            Self::Tidb => "TiDB",
            Self::Cockroachdb => "CockroachDB",
            Self::Yugabytedb => "YugabyteDB",
            Self::Vitess => "Vitess",
        })
    }
}

/// Why an upstream server is Best effort.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reason {
    /// The line is above every listed one.
    Newer,
    /// The line is unlisted below the newest: end of life or untested.
    Untested,
    /// The server reports a beta, release candidate, or development build.
    PreRelease,
}

/// The support tier of a running server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tier {
    /// A listed line on the upstream server.
    Supported,
    /// An upstream line that is not listed.
    BestEffort {
        /// The configured backend.
        backend: database::Backend,
        /// The server's line.
        line: Line,
        /// Why the line is not Supported.
        reason: Reason,
    },
    /// A fork or re-implementation.
    Unsupported(Variant),
}

impl Tier {
    /// Returns the tier spelling: `supported`, `best_effort`, or `unsupported`.
    const fn as_str(&self) -> &'static str {
        match self {
            Self::Supported => "supported",
            Self::BestEffort { .. } => "best_effort",
            Self::Unsupported(_) => "unsupported",
        }
    }

    /// Returns the startup warning, or `None` when Supported.
    ///
    /// With `rules`, the text adds that column-rule guarantees are not claimed.
    fn warning(&self, rules: bool) -> Option<String> {
        let mut text = match *self {
            Self::Supported => return None,
            Self::Unsupported(variant) => format!("server is {variant}, an Unsupported fork"),
            Self::BestEffort {
                backend,
                line,
                reason: Reason::Newer,
            } => {
                let latest = supported(backend).last().map_or_default(ToString::to_string);
                format!(
                    "{} {line} is newer than the versions tested (Best effort); latest tested is {latest}",
                    name(backend)
                )
            }
            Self::BestEffort {
                backend,
                line,
                reason: Reason::Untested,
            } => {
                let list = supported(backend)
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                format!(
                    "{} {line} is not Supported (Best effort: end of life or untested); Supported: {list}",
                    name(backend)
                )
            }
            Self::BestEffort {
                backend,
                line,
                reason: Reason::PreRelease,
            } => format!("{} {line} is a pre-release (Best effort)", name(backend)),
        };
        if rules {
            text.push_str("; column-rule guarantees not claimed");
        }
        Some(text)
    }
}

/// Classifies a server by its line, detected variant, and pre-release flag.
///
/// A variant is Unsupported whatever line it reports, since forks fake it.
/// A pre-release is Best effort even on a listed line.
fn classify(backend: database::Backend, line: Line, variant: Option<Variant>, pre_release: bool) -> Tier {
    if let Some(variant) = variant {
        return Tier::Unsupported(variant);
    }
    let reason = if pre_release {
        Reason::PreRelease
    } else {
        let lines = supported(backend);
        if lines.contains(&line) {
            return Tier::Supported;
        }
        if lines.last().is_some_and(|latest| line > *latest) {
            Reason::Newer
        } else {
            Reason::Untested
        }
    };
    Tier::BestEffort { backend, line, reason }
}

/// What a connection learned from a version read that succeeded.
#[derive(Debug)]
pub enum Report {
    /// The server's line, its fork variant if detected, and whether it is a pre-release.
    Classified {
        /// The server's line.
        line: Line,
        /// The fork the server identified itself as, if any.
        variant: Option<Variant>,
        /// Whether the server reports a beta, release candidate, or development build.
        pre_release: bool,
    },
    /// The server is not the configured backend; carries the warning to log.
    Mismatch(String),
    /// The version text has no line the backend can read.
    Unparsed,
}

/// How the first [`report`] settled the check.
#[derive(Debug)]
enum Outcome {
    Classified(Observed),
    Mismatch,
    Unparsed,
}

static OUTCOME: OnceLock<Outcome> = OnceLock::new();

/// Returns whether a [`report`] settled the check, so connections skip the version reads.
#[must_use]
pub fn settled() -> bool {
    OUTCOME.get().is_some()
}

/// Settles the check with `report` unless an earlier report did.
///
/// Only the report that settles it logs: the tier warning outside Supported
/// (with `rules`, noting that column-rule guarantees are not claimed), or the
/// mismatch warning.
pub fn report(backend: database::Backend, rules: bool, report: Report) {
    if let Some(warning) = settle(&OUTCOME, backend, rules, report) {
        warn!("{warning}");
    }
}

/// Sets `cell` from `report`; returns the warning to log when this call set it.
fn settle(cell: &OnceLock<Outcome>, backend: database::Backend, rules: bool, report: Report) -> Option<String> {
    let (outcome, warning) = match report {
        Report::Classified {
            line,
            variant,
            pre_release,
        } => {
            let tier = classify(backend, line, variant, pre_release);
            (
                Outcome::Classified(Observed::new(backend, line, &tier)),
                tier.warning(rules),
            )
        }
        Report::Mismatch(warning) => (Outcome::Mismatch, Some(warning)),
        Report::Unparsed => {
            debug!(
                "could not parse the {} version; skipping the version tier check",
                name(backend)
            );
            (Outcome::Unparsed, None)
        }
    };
    cell.set(outcome).ok()?;
    warning
}

/// A classified server: its line when listed, whatever the tier, and its tier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observed {
    /// The server's line when [`supported`] lists it, else `None`.
    pub line: Option<String>,
    /// The tier: `supported`, `best_effort`, or `unsupported`.
    pub tier: &'static str,
}

impl Observed {
    fn new(backend: database::Backend, line: Line, tier: &Tier) -> Self {
        Self {
            line: supported(backend).contains(&line).then(|| line.to_string()),
            tier: tier.as_str(),
        }
    }
}

/// Returns the server the settling [`report`] classified, if any.
///
/// `None` until settled, and after a [`Report::Mismatch`] or [`Report::Unparsed`].
#[must_use]
pub fn observed() -> Option<&'static Observed> {
    match OUTCOME.get() {
        Some(Outcome::Classified(observed)) => Some(observed),
        Some(Outcome::Mismatch | Outcome::Unparsed) | None => None,
    }
}

/// Returns the product name of `backend`.
const fn name(backend: database::Backend) -> &'static str {
    match backend {
        database::Backend::Postgres => "PostgreSQL",
        database::Backend::Mysql => "MySQL",
        database::Backend::Mariadb => "MariaDB",
        database::Backend::Sqlite => "SQLite",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use database::Backend::{Mariadb, Mysql, Postgres, Sqlite};
    use std::assert_matches;

    #[test]
    fn parse_reads_the_leading_major_minor() {
        for (version, expected) in [
            ("8.4.11", Some(Line::new(8, 4))),
            ("26.10.0", Some(Line::new(26, 10))),
            ("11.8.9-MariaDB-ubu2404", Some(Line::new(11, 8))),
            ("10.11.10-MariaDB-log", Some(Line::new(10, 11))),
            ("8.0.11-TiDB-v7.5.0", Some(Line::new(8, 0))),
            ("3.54.1", Some(Line::new(3, 54))),
            ("9.7", Some(Line::new(9, 7))),
            ("9", None),
            ("9.", None),
            (".4", None),
            ("x8.4", None),
            ("", None),
        ] {
            assert_eq!(Line::parse(version), expected, "{version}");
        }
    }

    #[test]
    fn from_version_num_reads_the_postgres_major() {
        assert_eq!(Line::from_version_num(150_012), Line::major(15));
        assert_eq!(Line::from_version_num(190_000), Line::major(19));
        assert_eq!(Line::from_version_num(170_004).to_string(), "17");
        assert_eq!(Line::from_version_num(90_624), Line::new(9, 6));
    }

    #[test]
    fn variant_is_unsupported_even_on_a_listed_line() {
        assert_eq!(
            classify(Mysql, Line::new(8, 4), Some(Variant::AuroraMysql), false),
            Tier::Unsupported(Variant::AuroraMysql)
        );
        assert_eq!(
            classify(Postgres, Line::major(16), Some(Variant::Cockroachdb), false),
            Tier::Unsupported(Variant::Cockroachdb)
        );
    }

    #[test]
    fn listed_lines_are_supported() {
        assert_eq!(classify(Postgres, Line::major(15), None, false), Tier::Supported);
        assert_eq!(classify(Mysql, Line::new(26, 10), None, false), Tier::Supported);
        assert_eq!(classify(Mariadb, Line::new(10, 11), None, false), Tier::Supported);
        assert_eq!(classify(Sqlite, Line::new(3, 54), None, false), Tier::Supported);
    }

    #[test]
    fn line_above_the_list_is_newer() {
        assert_eq!(
            classify(Mysql, Line::new(27, 4), None, false),
            Tier::BestEffort {
                backend: Mysql,
                line: Line::new(27, 4),
                reason: Reason::Newer
            }
        );
        assert_matches!(
            classify(Postgres, Line::major(20), None, false),
            Tier::BestEffort {
                reason: Reason::Newer,
                ..
            }
        );
    }

    #[test]
    fn unlisted_line_below_the_top_is_untested() {
        assert_eq!(
            classify(Mysql, Line::new(9, 5), None, false),
            Tier::BestEffort {
                backend: Mysql,
                line: Line::new(9, 5),
                reason: Reason::Untested
            }
        );
        assert_matches!(
            classify(Mysql, Line::new(8, 0), None, false),
            Tier::BestEffort {
                reason: Reason::Untested,
                ..
            }
        );
        assert_matches!(
            classify(Postgres, Line::major(14), None, false),
            Tier::BestEffort {
                reason: Reason::Untested,
                ..
            }
        );
    }

    #[test]
    fn pre_release_is_best_effort_even_on_a_listed_line() {
        assert_eq!(
            classify(Postgres, Line::major(19), None, true),
            Tier::BestEffort {
                backend: Postgres,
                line: Line::major(19),
                reason: Reason::PreRelease
            }
        );
        assert_eq!(
            classify(Postgres, Line::major(20), Some(Variant::Cockroachdb), true),
            Tier::Unsupported(Variant::Cockroachdb)
        );
        assert_eq!(
            classify(Postgres, Line::major(20), None, true).warning(true),
            Some("PostgreSQL 20 is a pre-release (Best effort); column-rule guarantees not claimed".into())
        );
    }

    #[test]
    fn vitess_is_an_unsupported_fork() {
        assert_eq!(
            classify(Mysql, Line::new(8, 4), Some(Variant::Vitess), false).warning(false),
            Some("server is Vitess, an Unsupported fork".into())
        );
    }

    #[test]
    fn supported_has_no_warning() {
        assert_eq!(Tier::Supported.warning(false), None);
        assert_eq!(Tier::Supported.warning(true), None);
    }

    #[test]
    fn warnings_name_the_tier() {
        assert_eq!(
            classify(Mysql, Line::new(8, 4), Some(Variant::AuroraMysql), false).warning(false),
            Some("server is Aurora MySQL, an Unsupported fork".into())
        );
        assert_eq!(
            classify(Mysql, Line::new(27, 4), None, false).warning(false),
            Some("MySQL 27.4 is newer than the versions tested (Best effort); latest tested is 26.10".into())
        );
        assert_eq!(
            classify(Mysql, Line::new(9, 5), None, false).warning(false),
            Some(
                "MySQL 9.5 is not Supported (Best effort: end of life or untested); Supported: 8.4, 9.7, 26.10".into()
            )
        );
        assert_eq!(
            classify(Postgres, Line::major(14), None, false).warning(false),
            Some(
                "PostgreSQL 14 is not Supported (Best effort: end of life or untested); Supported: 15, 16, 17, 18, 19"
                    .into()
            )
        );
    }

    #[test]
    fn rules_add_the_suffix() {
        assert_eq!(
            classify(Postgres, Line::major(16), Some(Variant::Yugabytedb), false).warning(true),
            Some("server is YugabyteDB, an Unsupported fork; column-rule guarantees not claimed".into())
        );
        assert_eq!(
            classify(Mariadb, Line::new(10, 6), None, false).warning(true),
            Some(
                "MariaDB 10.6 is not Supported (Best effort: end of life or untested); \
                 Supported: 10.11, 11.4, 11.8, 12.3, 13.0; column-rule guarantees not claimed"
                    .into()
            )
        );
    }

    #[test]
    fn observed_keeps_a_listed_line_only() {
        let listed = Line::new(3, 54);
        let tier = classify(Sqlite, listed, None, false);
        assert_eq!(
            Observed::new(Sqlite, listed, &tier),
            Observed {
                line: Some("3.54".to_owned()),
                tier: "supported",
            }
        );

        let old = Line::new(3, 40);
        let tier = classify(Sqlite, old, None, false);
        assert_eq!(
            Observed::new(Sqlite, old, &tier),
            Observed {
                line: None,
                tier: "best_effort",
            }
        );

        let listed = Line::major(16);
        let tier = classify(Postgres, listed, Some(Variant::AuroraPostgres), false);
        assert_eq!(
            Observed::new(Postgres, listed, &tier),
            Observed {
                line: Some("16".to_owned()),
                tier: "unsupported",
            }
        );

        let tier = classify(Postgres, listed, None, true);
        assert_eq!(
            Observed::new(Postgres, listed, &tier),
            Observed {
                line: Some("16".to_owned()),
                tier: "best_effort",
            }
        );
    }

    const fn classified(line: Line, variant: Option<Variant>) -> Report {
        Report::Classified {
            line,
            variant,
            pre_release: false,
        }
    }

    #[test]
    fn first_report_settles_and_later_ones_are_silent() {
        let cell = OnceLock::new();
        let warning = settle(&cell, Postgres, false, classified(Line::major(9), None));
        assert!(warning.is_some_and(|w| w.starts_with("PostgreSQL 9 is not Supported")));
        assert_eq!(settle(&cell, Postgres, false, classified(Line::major(9), None)), None);
        assert_eq!(settle(&cell, Postgres, false, Report::Mismatch("other".into())), None);
        assert_matches!(
            cell.get(),
            Some(Outcome::Classified(observed)) if *observed == Observed { line: None, tier: "best_effort" }
        );
    }

    #[test]
    fn supported_server_settles_without_a_warning() {
        let cell = OnceLock::new();
        assert_eq!(settle(&cell, Postgres, true, classified(Line::major(17), None)), None);
        assert_matches!(
            cell.get(),
            Some(Outcome::Classified(observed)) if *observed == Observed { line: Some("17".to_owned()), tier: "supported" }
        );
        assert_eq!(
            settle(
                &cell,
                Postgres,
                true,
                classified(Line::major(17), Some(Variant::Cockroachdb))
            ),
            None
        );
    }

    #[test]
    fn mismatch_settles_with_its_warning() {
        let cell = OnceLock::new();
        assert_eq!(
            settle(&cell, Mysql, false, Report::Mismatch("wrong backend".into())),
            Some("wrong backend".into())
        );
        assert_matches!(cell.get(), Some(Outcome::Mismatch));
        assert_eq!(settle(&cell, Mysql, false, classified(Line::new(5, 7), None)), None);
    }

    #[test]
    fn unparsed_settles_without_a_warning() {
        let cell = OnceLock::new();
        assert_eq!(settle(&cell, Sqlite, false, Report::Unparsed), None);
        assert_matches!(cell.get(), Some(Outcome::Unparsed));
        assert_eq!(settle(&cell, Sqlite, false, classified(Line::new(3, 40), None)), None);
    }
}
