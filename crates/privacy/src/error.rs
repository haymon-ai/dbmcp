//! Error types for the `dbmcp-privacy` crate.

use thiserror::Error;

/// Errors that surface when constructing a `Pattern` or [`crate::Score`].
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

/// Errors that surface when constructing a [`crate::recognizers::Recognizer`].
#[derive(Debug, Error)]
pub enum RecognizerError {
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
///
/// All variants are returned, never panicked — the release profile uses
/// `panic = "abort"`, so callers rely on `Result` for fail-closed behaviour.
#[derive(Debug, thiserror::Error)]
pub enum NerError {
    /// The model directory, tokenizer, or weights could not be opened.
    #[error("NER model load failed: {0}")]
    Load(String),
    /// A tokenization or model forward-pass step failed.
    #[error("NER inference failed: {0}")]
    Inference(String),
}

/// Errors produced by [`Redactor::apply`](crate::Redactor::apply).
#[derive(Debug, thiserror::Error)]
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
#[derive(Debug, thiserror::Error)]
pub enum RedactorInitError {
    /// The optional NER engine failed to load; the server must not start.
    #[error("NER engine initialisation failed: {0}")]
    Ner(String),
    /// The OS random source failed while drawing the fallback `hash` key.
    #[error("failed to generate a random privacy key: {0}")]
    Rng(getrandom::Error),
}

/// Why result cells do not fit a column plan.
///
/// Messages never name an output column: an unaliased name is expression
/// text and may hold literals.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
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
