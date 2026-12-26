//! Why the planner refused a statement, or a result did not fit its plan.

use dbmcp_privacy::ShapeError;
use dbmcp_sql_lineage::{LineageError, Withheld};
use dbmcp_types::privacy::Gate;
use thiserror::Error;

/// Most analysis passes that miss names before rejecting with [`Rejection::CatalogPasses`].
///
/// Each pass counts, including one whose missing names all name no relation
/// and need no fetch; a view nests one more pass.
pub const CATALOG_PASSES: usize = 16;

/// A statement the column policy refuses to run, one variant per reason.
///
/// Messages start with `column policy:` and name only the gate, catalog
/// identifiers (columns, roles, functions, relations, views), and SQL
/// variables as written ([`Rejection::Variable`]), never a rule.
/// Identifiers render as Rust string literals (`{:?}`): quoted, with control,
/// invisible, and bidirectional characters, quotes, and backslashes escaped.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum Rejection {
    /// Lineage analysis failed, so the statement's columns cannot be checked.
    #[error("column policy: statement could not be analyzed ({})", .0.as_str())]
    Lineage(LineageClass),

    /// A function missing from the dialect's built-in table.
    #[error("column policy: function {name:?} is not a known built-in")]
    UnknownFunction {
        /// The function name, case-folded per dialect.
        name: String,
    },

    /// A built-in left out of the dialect's tables on purpose, for `reason`.
    #[error("column policy: function {name:?} is refused while column rules exist ({})", .reason.as_str())]
    WithheldFunction {
        /// The function name, case-folded per dialect.
        name: String,
        /// Why the built-in is left out.
        reason: Withheld,
    },

    /// A user variable, or a session-only system variable.
    #[error(
        "column policy: {} {name:?} is refused while column rules exist ({})",
        .kind.as_str(),
        .kind.reason()
    )]
    Variable {
        /// User or system variable.
        kind: Variable,
        /// The variable as written, scope included.
        name: String,
    },

    /// A cast target type missing from the dialect's built-in table.
    #[error("column policy: type {name:?} is not a known built-in")]
    UnknownType {
        /// The type name, case-folded per dialect.
        name: String,
    },

    /// A relation that exposes values outside column policy.
    #[error("column policy: relation {relation:?} is denied")]
    DeniedRelation {
        /// The relation as written, or as `schema.name` when resolved.
        relation: String,
    },

    /// A column that exposes values outside column policy.
    #[error("column policy: column {column:?} is denied")]
    DeniedColumn {
        /// The column, as `schema.table.column`.
        column: String,
    },

    /// A statement that exposes values outside column policy.
    #[error("column policy: this SHOW form is denied")]
    DeniedStatement,

    /// `SHOW [SESSION] VARIABLES`, whose values change with earlier statements.
    #[error("column policy: SHOW [SESSION] VARIABLES is denied; use SHOW GLOBAL VARIABLES")]
    SessionVariables,

    /// `EXPLAIN` touching a ruled relation, other than a plain JSON or query-plan form.
    #[error("column policy: EXPLAIN touches ruled relation {relation:?}; use this source's explain tool")]
    Explain {
        /// The ruled relation, as `schema.name`.
        relation: String,
    },

    /// `EXPLAIN ANALYZE` of a statement touching a ruled relation.
    #[error(
        "column policy: EXPLAIN ANALYZE on ruled relation {relation:?} is denied; actual row counts can reveal values, explain without ANALYZE"
    )]
    ExplainAnalyze {
        /// The ruled relation, as `schema.name`.
        relation: String,
    },

    /// `CREATE INDEX` on a relation with a ruled column.
    #[error("column policy: CREATE INDEX on ruled relation {relation:?} is denied")]
    RuledIndex {
        /// The ruled relation, as `schema.name`.
        relation: String,
    },

    /// A ruled column used outside the output.
    #[error(
        "column policy: column {column:?} (ruled) used in {role}{}",
        view.as_ref().map_or_default(|view| format!(" in view {view:?}"))
    )]
    Reference {
        /// The column, as `schema.table.column`.
        column: String,
        /// The clause, as written in SQL.
        role: &'static str,
        /// The view, as `schema.name`, when the use sits in a view body.
        view: Option<String>,
    },

    /// An output column whose sources carry different rules.
    ///
    /// Names only the position: an unaliased output name is expression text
    /// and may hold literals.
    #[error("column policy: output column {position} combines conflicting column rules")]
    Conflict {
        /// 0-based position in the result set.
        position: usize,
    },

    /// Resolving the statement's relations took more than [`CATALOG_PASSES`] analysis passes.
    #[error("column policy: catalog resolution exceeded {CATALOG_PASSES} passes")]
    CatalogPasses,

    /// A write copying ruled values into a column not ruled the same way.
    #[error("column policy: writing column {column:?} would weaken the rules of its source columns")]
    Laundering {
        /// The target column, as `schema.table.column`.
        column: String,
    },

    /// A write choosing the value of a `hash`-ruled column.
    ///
    /// Its token would sign a value the statement picked.
    #[error("column policy: column {column:?} is hashed and only takes copies of columns hashed the same way, or NULL")]
    Chosen {
        /// The target column, as `schema.table.column`.
        column: String,
    },

    /// A write letting the server fill a `hash`-ruled column.
    ///
    /// A default, generated, or on-update value may be one the statement
    /// steered, and its token would sign it.
    #[error("column policy: column {column:?} is hashed and filled by the database, so this write is refused")]
    Computed {
        /// The target column, as `schema.table.column`.
        column: String,
    },

    /// A write to a relation with triggers or rules while `hash` rules exist.
    ///
    /// The target's own, or those of a table a fired cascade changes: their
    /// bodies may fill a `hash`-ruled column with a value the statement steered.
    #[error(
        "column policy: relation {relation:?} has triggers or rules, which may fill hashed columns, so writes to it are refused"
    )]
    Trigger {
        /// The relation with the trigger or rule, as `schema.name`.
        relation: String,
    },

    /// A created column carrying ruled values unchanged, under a name no rule can match.
    ///
    /// Names only the position: the column's name is expression text.
    #[error(
        "column policy: created column {position} of {relation:?} carries ruled values; alias the column so a rule can name it"
    )]
    Unnamed {
        /// The created relation, as `schema.name`.
        relation: String,
        /// 0-based position among the created columns.
        position: usize,
    },

    /// An unnamed created column whose ruled values would lose their rules.
    ///
    /// [`Rejection::Laundering`] by position: the column's name is
    /// expression text, and an alias would not help a computed value.
    #[error(
        "column policy: writing created column {position} of {relation:?} would weaken the rules of its source columns"
    )]
    UnnamedLaundering {
        /// The created relation, as `schema.name`.
        relation: String,
        /// 0-based position among the created columns.
        position: usize,
    },

    /// An `UPDATE` or `MERGE` through a partitioned table whose partitions are ruled differently.
    ///
    /// A row moved between partitions would be read back under other rules.
    #[error(
        "column policy: UPDATE or MERGE through partitioned table {relation:?} could move rows between differently ruled partitions; target the partition"
    )]
    RowMovement {
        /// The partitioned target, as `schema.name`.
        relation: String,
    },

    /// A bare create target that names another relation than the one created.
    ///
    /// The rules were checked against the relation the name resolved to.
    #[error("column policy: create target {relation:?} resolves to another relation than it creates")]
    ShadowedTarget {
        /// The relation the name resolved to, as `schema.name`.
        relation: String,
    },

    /// A write while a wildcard column rule exists.
    ///
    /// Wildcard rules cannot name the columns a write may fill, so the
    /// write gates cannot verify where ruled values land.
    #[error(
        "column policy: writes are refused while privacy.rules contains a wildcard key; remove wildcard rules to write"
    )]
    WildcardWrite,
}

impl Rejection {
    /// The column-rule check that raised this rejection.
    #[must_use]
    pub const fn gate(&self) -> Gate {
        match self {
            Self::Lineage(_) | Self::CatalogPasses => Gate::Lineage,
            Self::UnknownFunction { .. } | Self::WithheldFunction { .. } => Gate::Function,
            Self::UnknownType { .. } => Gate::Type,
            Self::Variable { .. } => Gate::Variable,
            Self::DeniedRelation { .. } | Self::DeniedColumn { .. } => Gate::Relation,
            Self::DeniedStatement | Self::SessionVariables => Gate::Statement,
            Self::Explain { .. } => Gate::Explain,
            Self::ExplainAnalyze { .. } => Gate::ExplainAnalyze,
            Self::RuledIndex { .. } => Gate::Index,
            Self::Reference { .. } => Gate::Reference,
            Self::Conflict { .. } => Gate::Combine,
            Self::Laundering { .. } | Self::Unnamed { .. } | Self::UnnamedLaundering { .. } => Gate::Laundering,
            Self::Chosen { .. } => Gate::Chosen,
            Self::Computed { .. } => Gate::Computed,
            Self::Trigger { .. } => Gate::Trigger,
            Self::RowMovement { .. } => Gate::RowMovement,
            Self::ShadowedTarget { .. } => Gate::Target,
            Self::WildcardWrite => Gate::Wildcard,
        }
    }

    /// Logs this rejection and returns it.
    ///
    /// Messages naming identifiers from the SQL log only at DEBUG.
    #[must_use]
    pub(crate) fn logged(self) -> Self {
        let gate = self.gate().as_str();
        let names = match self {
            Self::Lineage(_)
            | Self::CatalogPasses
            | Self::DeniedStatement
            | Self::SessionVariables
            | Self::Conflict { .. }
            | Self::WildcardWrite => false,
            Self::UnknownFunction { .. }
            | Self::WithheldFunction { .. }
            | Self::Variable { .. }
            | Self::UnknownType { .. }
            | Self::DeniedRelation { .. }
            | Self::DeniedColumn { .. }
            | Self::Explain { .. }
            | Self::ExplainAnalyze { .. }
            | Self::RuledIndex { .. }
            | Self::Reference { .. }
            | Self::Laundering { .. }
            | Self::Unnamed { .. }
            | Self::UnnamedLaundering { .. }
            | Self::Chosen { .. }
            | Self::Computed { .. }
            | Self::Trigger { .. }
            | Self::RowMovement { .. }
            | Self::ShadowedTarget { .. } => true,
        };
        if !names {
            tracing::info!(target: "dbmcp::policy", gate, "{self}");
        } else if tracing::enabled!(target: "dbmcp::policy", tracing::Level::DEBUG) {
            tracing::debug!(target: "dbmcp::policy", gate, "{self}");
        } else {
            tracing::info!(target: "dbmcp::policy", gate, "column policy: statement refused");
        }
        self
    }
}

/// The kind of variable a statement reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Variable {
    /// A user variable (`@x`).
    User,
    /// A session-only system variable (`@@x`).
    System,
}

impl Variable {
    /// The kind as the refusal names it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user variable",
            Self::System => "system variable",
        }
    }

    /// Why the variable is refused, as the refusal states it.
    #[must_use]
    pub const fn reason(self) -> &'static str {
        match self {
            Self::User => "it carries values between statements",
            Self::System => Withheld::State.as_str(),
        }
    }
}

/// The kind of lineage failure, without the names or SQL it carried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineageClass {
    /// A relation could not be resolved.
    UnresolvedRelation,
    /// The SQL did not parse.
    Parse,
    /// More than one statement.
    MultiStatement,
    /// A column was missing, ambiguous, or miscounted.
    Column,
    /// A table function missing from the dialect's table.
    UnknownTableFunction,
    /// A construct lineage does not model.
    Unsupported,
    /// The server lexes SQL differently from the parser.
    LexicalMismatch,
    /// Nesting too deep, or a relation referencing itself.
    Recursion,
}

impl LineageClass {
    /// Describes the failure class in a few words.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UnresolvedRelation => "unresolved relation",
            Self::Parse => "parse error",
            Self::MultiStatement => "multiple statements",
            Self::Column => "unresolved column",
            Self::UnknownTableFunction => "unknown table function",
            Self::Unsupported => "unsupported SQL",
            Self::LexicalMismatch => "server SQL lexing differs from the parser",
            Self::Recursion => "nesting or circular reference",
        }
    }
}

/// Maps a lineage error to its rejection and logs it.
///
/// With column rules active every [`LineageError`] rejects the statement;
/// the rejection keeps only the error's class.
#[must_use]
pub(crate) fn reject_lineage(error: &LineageError) -> Rejection {
    let class = match error {
        LineageError::Missing(_) | LineageError::UnknownRelation { .. } => LineageClass::UnresolvedRelation,
        LineageError::Parse(_) => LineageClass::Parse,
        LineageError::MultiStatement => LineageClass::MultiStatement,
        LineageError::ColumnNotFound { .. }
        | LineageError::AmbiguousColumn { .. }
        | LineageError::ColumnCountMismatch { .. } => LineageClass::Column,
        LineageError::UnknownTableFunction { .. } => LineageClass::UnknownTableFunction,
        LineageError::Unsupported(_) => LineageClass::Unsupported,
        LineageError::LexicalMismatch(_) => LineageClass::LexicalMismatch,
        LineageError::DepthLimit | LineageError::CircularReference { .. } => LineageClass::Recursion,
    };
    Rejection::Lineage(class).logged()
}

/// Why a result does not fit its plan; names only a position.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum Unfit {
    /// A ruled column came back where the plan does not rewrite it.
    #[error("column policy: result column {0} carries a ruled column the plan does not rewrite")]
    Unplanned(usize),
    /// The result columns differ from the plan in count or name.
    #[error(transparent)]
    Shape(#[from] ShapeError),
}
