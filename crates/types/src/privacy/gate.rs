//! The column-rule checks that refuse a statement.
//!
//! Each `privacy.rules` refusal names the check (gate) that raised it.
//! The spellings are published in logs and telemetry, so a change is a
//! schema change.

use std::convert::Infallible;
use std::str::FromStr;

/// Closed set of column-rule checks that can refuse a statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Gate {
    /// The statement could not be analyzed.
    Lineage,
    /// The statement calls an unknown function, or a built-in withheld on purpose.
    Function,
    /// The statement casts to an unknown type.
    Type,
    /// The statement reads a user or system variable.
    Variable,
    /// The statement reads a denied relation.
    Relation,
    /// The statement is a denied `SHOW` form.
    Statement,
    /// The statement is a denied `EXPLAIN` form.
    Explain,
    /// The statement is an `EXPLAIN ANALYZE` of a ruled relation.
    ExplainAnalyze,
    /// The statement creates an index on a ruled relation.
    Index,
    /// The statement uses a ruled column outside the output.
    Reference,
    /// An output column combines conflicting rules.
    Combine,
    /// A write would weaken a ruled value's rule, or leave a created ruled column unnamed.
    Laundering,
    /// A write chooses the value of a `hash`-ruled column.
    Chosen,
    /// A write lets the database fill a `hash`-ruled column.
    Computed,
    /// A write reaches a relation with triggers or rules while `hash` rules exist.
    Trigger,
    /// A write could move rows between differently ruled partitions.
    RowMovement,
    /// A create target resolves to another relation than it creates.
    Target,
    /// A write while a wildcard rule exists.
    Wildcard,
    /// The returned rows did not match the checked plan.
    Result,
    /// A view body or inheritance tree changed while the statement ran.
    Changed,
    /// The server is not the configured backend.
    Backend,
    /// A write reading a view could not be rolled back.
    Rollback,
}

impl Gate {
    /// All variants in declaration order.
    pub const ALL: &'static [Gate] = &[
        Gate::Lineage,
        Gate::Function,
        Gate::Type,
        Gate::Variable,
        Gate::Relation,
        Gate::Statement,
        Gate::Explain,
        Gate::ExplainAnalyze,
        Gate::Index,
        Gate::Reference,
        Gate::Combine,
        Gate::Laundering,
        Gate::Chosen,
        Gate::Computed,
        Gate::Trigger,
        Gate::RowMovement,
        Gate::Target,
        Gate::Wildcard,
        Gate::Result,
        Gate::Changed,
        Gate::Backend,
        Gate::Rollback,
    ];

    /// Stable kebab-case name used in logs and telemetry.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Gate::Lineage => "lineage",
            Gate::Function => "function",
            Gate::Type => "type",
            Gate::Variable => "variable",
            Gate::Relation => "relation",
            Gate::Statement => "statement",
            Gate::Explain => "explain",
            Gate::ExplainAnalyze => "explain-analyze",
            Gate::Index => "index",
            Gate::Reference => "reference",
            Gate::Combine => "combine",
            Gate::Laundering => "laundering",
            Gate::Chosen => "chosen",
            Gate::Computed => "computed",
            Gate::Trigger => "trigger",
            Gate::RowMovement => "row-movement",
            Gate::Target => "target",
            Gate::Wildcard => "wildcard",
            Gate::Result => "result",
            Gate::Changed => "changed",
            Gate::Backend => "backend",
            Gate::Rollback => "rollback",
        }
    }
}

/// Error returned by `<Gate as FromStr>::from_str` on an unknown spelling.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown column-rule gate: {0}")]
pub struct ParseGateError(pub String);

impl FromStr for Gate {
    type Err = ParseGateError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .iter()
            .copied()
            .find(|gate| gate.as_str() == s)
            .ok_or_else(|| ParseGateError(s.to_owned()))
    }
}

impl From<Infallible> for Gate {
    fn from(never: Infallible) -> Self {
        match never {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_spells_the_published_gates() {
        let spelled: Vec<&str> = Gate::ALL.iter().map(|gate| gate.as_str()).collect();
        assert_eq!(
            spelled,
            [
                "lineage",
                "function",
                "type",
                "variable",
                "relation",
                "statement",
                "explain",
                "explain-analyze",
                "index",
                "reference",
                "combine",
                "laundering",
                "chosen",
                "computed",
                "trigger",
                "row-movement",
                "target",
                "wildcard",
                "result",
                "changed",
                "backend",
                "rollback",
            ]
        );
    }

    #[test]
    fn parses_only_the_published_spellings() {
        for &gate in Gate::ALL {
            assert_eq!(gate.as_str().parse(), Ok(gate));
        }
        for unknown in ["spoof", "", "Wildcard"] {
            assert_eq!(unknown.parse::<Gate>(), Err(ParseGateError(unknown.to_owned())));
        }
    }
}
