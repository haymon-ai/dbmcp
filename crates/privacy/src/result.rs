//! Typed PII span returned by recognizers and the analyzer engine.

use std::borrow::Cow;

use crate::score::Score;
use crate::{Entity, ValidationOutcome};

/// One detected PII span with audit trail.
#[derive(Debug, Clone, PartialEq)]
pub struct RecognizerResult {
    /// Entity type emitted by the recognizer.
    pub entity_type: Entity,
    /// Inclusive start byte offset into the original input.
    pub start: usize,
    /// Exclusive end byte offset into the original input.
    pub end: usize,
    /// Post-validator confidence score.
    pub score: Score,
    /// Audit trail describing why this span was flagged.
    pub explanation: AnalysisExplanation,
    /// Detector that produced this span.
    pub detector: Detector,
}

/// Which detector produced a span.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Detector {
    /// Regex/checksum pattern recognizer.
    Pattern,
    /// Machine-learning NER model.
    Ner,
}

/// Audit metadata for a single [`RecognizerResult`].
#[derive(Debug, Clone, PartialEq)]
pub struct AnalysisExplanation {
    /// Recognizer that emitted the result.
    pub recognizer_name: Cow<'static, str>,
    /// Regex name that matched (`None` for non-regex recognizers, future use).
    pub pattern_name: Option<Cow<'static, str>>,
    /// Regex's base score, before validator adjustment.
    pub original_score: Score,
    /// Validator outcome applied to the candidate.
    pub validation: ValidationOutcome,
    /// Final score after validator adjustment; equals `RecognizerResult.score`.
    pub final_score: Score,
    /// Context keyword that triggered a confidence boost, when one fired.
    ///
    /// `None` when no boost was applied (feature disabled, no nearby keyword,
    /// already at [`crate::MAX_SCORE`], or recognizer carries no context list).
    pub supportive_keyword: Option<Cow<'static, str>>,
    /// Whether the pattern drops matches no context keyword supports.
    pub requires_context: bool,
}

/// Audit entry emitted by the anonymizer for one applied operator.
#[derive(Debug, Clone, PartialEq)]
pub struct OperatorResult {
    /// Entity type from the source [`RecognizerResult`].
    pub entity_type: Entity,
    /// Operator variant that was applied.
    pub operator: crate::operators::OperatorKind,
    /// Inclusive start byte offset in the *original* text.
    pub original_start: usize,
    /// Exclusive end byte offset in the *original* text.
    pub original_end: usize,
    /// Inclusive start byte offset in the *anonymized* text.
    pub new_start: usize,
    /// Exclusive end byte offset in the *anonymized* text.
    pub new_end: usize,
}
