//! Error types for the `dbmcp-privacy` crate.

use thiserror::Error;

/// Errors that surface when constructing a [`crate::Score`] or a recognizer regex.
#[derive(Debug, Error)]
pub enum PatternError {
    /// `fancy-regex`-engine compile error.
    #[error("invalid regex: {0}")]
    InvalidRegex(Box<fancy_regex::Error>),
    /// Score was non-finite or outside `[0.0, 1.0]`.
    #[error("invalid score: {value} (must be a finite value in [0.0, 1.0])")]
    InvalidScore {
        /// Offending input value.
        value: f32,
    },
}

/// Errors that surface when constructing a [`crate::Recognizer`].
#[derive(Debug, Error)]
pub(crate) enum RecognizerError {
    /// Caller supplied no regexes.
    #[error("recognizer requires at least one regex")]
    EmptyPatternList,
}

/// Errors that surface from [`crate::analyzer::Builder::build`].
#[derive(Debug, Error)]
pub enum AnalyzerBuildError {
    /// A requested category resolved to zero recognizers in the merged registry.
    #[error("category {0:?} requested but no recognizer in registry tags it")]
    EmptyCategory(crate::Category),
}

/// Errors raised while loading or running the NER engine.
pub use dbmcp_ner::Error as NerError;

/// Why redacting values or result cells failed.
#[derive(Debug, Error)]
pub enum RedactionError {
    /// Caught panic from the analyzer or anonymizer pipeline.
    #[error("PII redaction internal failure: {0}")]
    Internal(String),
    /// Result columns do not fit the column plan.
    #[error(transparent)]
    Shape(#[from] ShapeError),
}

/// Error returned by [`Redactor::from_config`](crate::Redactor::from_config) when initialisation fails.
///
/// Surfacing this aborts server startup — the redactor is fail-closed: it
/// never starts in a degraded state.
#[derive(Debug, Error)]
pub enum RedactorInitError {
    /// The optional NER engine failed to load.
    #[error("NER engine initialisation failed: {0}")]
    Ner(String),
    /// The OS random source failed while drawing the fallback `hash` key.
    #[error("failed to generate a random privacy key: {0}")]
    Rng(getrandom::Error),
    /// The [`crate::Process`] lacks this config's random key or NER model.
    ///
    /// It was built without this config.
    #[error("the process privacy state was built without this privacy configuration")]
    Unshared,
}

/// Why result cells do not fit a column plan.
///
/// Messages never name an output column: an unaliased name is expression
/// text and may hold literals.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ShapeError {
    /// The result has a different number of columns than the plan.
    #[error("column policy: result has {actual} columns but the statement plans {expected}")]
    ColumnCount {
        /// Positions in the plan.
        expected: usize,
        /// Columns in the result.
        actual: usize,
    },
    /// A result column came back under another name than the plan expects.
    #[error("column policy: result column {position} does not match the planned column")]
    NameMismatch {
        /// 0-based position in the result set.
        position: usize,
    },
}
