//! [`Recognizer`]: the generic regex/checksum recognizer used by every built-in entity type.

use std::borrow::Cow;
use std::slice;

use crate::error::RecognizerError;
use crate::pattern::Pattern;
use crate::result::{AnalysisExplanation, Detector, RecognizerResult};
use crate::score::{MAX_SCORE, MIN_SCORE};
use crate::validators::Validator;
use crate::words::{fold, is_word_char};
use crate::{Category, Entity, ValidationOutcome};

/// Debug-asserts every entry of a keyword list is non-empty and folded.
fn debug_assert_keywords(words: &[&str], caller: &str) {
    debug_assert!(
        words.iter().all(|w| !w.is_empty()),
        "{caller}: entries must be non-empty"
    );
    debug_assert!(
        words.iter().all(|w| fold(w) == *w),
        "{caller}: entries must be folded (see `words::fold`)"
    );
}

/// Generic regex/checksum recognizer used by every built-in entity type.
#[derive(Debug)]
pub struct Recognizer {
    entity_type: Entity,
    name: Cow<'static, str>,
    regexes: Vec<Pattern>,
    validator: Validator,
    category: Category,
    context: &'static [&'static str],
    cues: &'static [&'static str],
    weak_context: &'static [&'static str],
    prefix_words: Option<u16>,
    window_stops: &'static [&'static str],
}

impl Recognizer {
    /// Build a recognizer for `entity_type`. Defaults: name `"<Entity>Recognizer"`, no validator.
    ///
    /// # Errors
    ///
    /// Returns [`RecognizerError::EmptyPatternList`] when `regexes` is empty.
    pub fn new(entity_type: Entity, regexes: Vec<Pattern>) -> Result<Self, RecognizerError> {
        if regexes.is_empty() {
            return Err(RecognizerError::EmptyPatternList);
        }
        let name = Cow::Owned(format!("{}Recognizer", entity_type.as_str()));
        Ok(Self {
            entity_type,
            name,
            regexes,
            validator: Validator::Noop,
            category: Category::Personal,
            context: &[],
            cues: &[],
            weak_context: &[],
            prefix_words: None,
            window_stops: &[],
        })
    }

    /// Override the recognizer's display name (used in [`AnalysisExplanation::recognizer_name`]).
    #[must_use]
    pub fn with_name(mut self, name: impl Into<Cow<'static, str>>) -> Self {
        self.name = name.into();
        self
    }

    /// Attach a validator hook that runs against every regex match.
    #[must_use]
    pub fn with_validator(mut self, validator: Validator) -> Self {
        self.validator = validator;
        self
    }

    /// Tag this recognizer with the given category.
    #[must_use]
    pub fn with_category(mut self, category: Category) -> Self {
        self.category = category;
        self
    }

    /// Attach a context keyword list used by the context-aware boost step.
    ///
    /// Each entry MUST be non-empty, lowercase and free of accents on Latin
    /// letters (`numero`, `strasse`). Calling twice overwrites — last call wins.
    ///
    /// # Panics
    ///
    /// Debug-asserts every keyword is non-empty and folded.
    #[must_use]
    pub fn with_context(mut self, words: &'static [&'static str]) -> Self {
        debug_assert_keywords(words, "Recognizer::with_context");
        self.context = words;
        self
    }

    /// Attach country cues: context words that name one country of this entity's family.
    ///
    /// A cue alone supports no match: next to a [context keyword](Self::with_context)
    /// it adds [`ContextSettings::cue_factor`](crate::context::ContextSettings::cue_factor),
    /// so on a tie this member wins over the other members of its family.
    /// Each entry MUST be non-empty, lowercase and free of accents on Latin
    /// letters (`numero`, `strasse`). Calling twice overwrites — last call wins.
    ///
    /// # Panics
    ///
    /// Debug-asserts every cue is non-empty and folded.
    #[must_use]
    pub fn with_cues(mut self, words: &'static [&'static str]) -> Self {
        debug_assert_keywords(words, "Recognizer::with_cues");
        self.cues = words;
        self
    }

    /// Attach weak context words: too common to support a match alone.
    ///
    /// A weak word supports a match only together with a [country cue](Self::with_cues),
    /// and the cue then adds its factor as usual. Same entry rules as [`Self::with_context`].
    ///
    /// # Panics
    ///
    /// Debug-asserts every word is non-empty and folded.
    #[must_use]
    pub fn with_weak_context(mut self, words: &'static [&'static str]) -> Self {
        debug_assert_keywords(words, "Recognizer::with_weak_context");
        self.weak_context = words;
        self
    }

    /// Narrow the keyword window to `prefix` words before the match.
    ///
    /// Overrides [`ContextSettings::prefix_words`](crate::context::ContextSettings::prefix_words)
    /// for this recognizer only, so a keyword reaches only the values right after it.
    #[must_use]
    pub fn with_prefix_words(mut self, prefix: u16) -> Self {
        self.prefix_words = Some(prefix);
        self
    }

    /// Words that cut the keyword window: a keyword before the last of them
    /// in the window does not reach the match.
    #[must_use]
    pub fn with_window_stops(mut self, stops: &'static [&'static str]) -> Self {
        debug_assert_keywords(stops, "Recognizer::with_window_stops");
        debug_assert!(
            stops.iter().all(|s| s.chars().all(is_word_char)),
            "window stops must be single words"
        );
        self.window_stops = stops;
        self
    }

    /// Recognizer's display name; surfaced in [`crate::AnalysisExplanation`].
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Entity types this recognizer is capable of emitting.
    #[must_use]
    pub fn supported_entities(&self) -> &[Entity] {
        slice::from_ref(&self.entity_type)
    }

    /// Top-level PII category this recognizer covers.
    #[must_use]
    pub fn category(&self) -> Category {
        self.category
    }

    /// Patterns in match order.
    #[cfg(test)]
    pub(crate) fn patterns(&self) -> &[Pattern] {
        &self.regexes
    }

    /// Configured context keyword list, or an empty slice when not configured.
    #[must_use]
    pub fn context(&self) -> &'static [&'static str] {
        self.context
    }

    /// Country cues set by [`Self::with_cues`], or an empty slice.
    pub(crate) fn cues(&self) -> &'static [&'static str] {
        self.cues
    }

    /// Weak context words set by [`Self::with_weak_context`], or an empty slice.
    pub(crate) fn weak_context(&self) -> &'static [&'static str] {
        self.weak_context
    }

    /// Keyword window override set by [`Self::with_prefix_words`].
    pub(crate) fn prefix_words(&self) -> Option<u16> {
        self.prefix_words
    }

    /// Window stop words set by [`Self::with_window_stops`].
    pub(crate) fn window_stops(&self) -> &'static [&'static str] {
        self.window_stops
    }

    /// Analyze `text` and return the recognizer's own results, pre-overlap.
    #[must_use]
    pub fn analyze(&self, text: &str) -> Vec<RecognizerResult> {
        self.regexes
            .iter()
            .flat_map(|regex| {
                regex.compiled.find_iter(text).filter_map(move |m| match m {
                    Ok(m) => self.build_result(regex, m.start(), m.end(), text),
                    Err(e) => {
                        tracing::warn!(
                            pattern = %regex.name(),
                            text_len = text.len(),
                            error = %e,
                            "fancy-regex match-time error; skipping pattern",
                        );
                        None
                    }
                })
            })
            .collect()
    }

    fn build_result(&self, regex: &Pattern, start: usize, end: usize, text: &str) -> Option<RecognizerResult> {
        if start >= end || !text.is_char_boundary(start) || !text.is_char_boundary(end) {
            return None;
        }
        let candidate = &text[start..end];
        let validation = self.validator.validate(candidate);
        let original_score = regex.score();
        let final_score = match validation {
            ValidationOutcome::Valid => MAX_SCORE,
            ValidationOutcome::Invalid => return None,
            ValidationOutcome::Unknown => original_score,
        };
        if final_score == MIN_SCORE {
            return None;
        }
        Some(RecognizerResult {
            entity_type: self.entity_type,
            start,
            end,
            score: final_score,
            explanation: AnalysisExplanation {
                recognizer_name: self.name.clone(),
                pattern_name: Some(regex.name_cow()),
                original_score,
                validation,
                final_score,
                supportive_keyword: None,
                requires_context: regex.requires_context(),
            },
            detector: Detector::Pattern,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::Recognizer;
    use crate::Entity;
    use crate::context::ContextSettings;
    use crate::pattern::Pattern;
    use crate::recognizers::all;
    use crate::score::Score;

    fn dummy_recognizer() -> Recognizer {
        let pat = Pattern::new("dummy", r"\b\d+\b", Score::from_static(0.3)).expect("static");
        Recognizer::new(Entity::CreditCard, vec![pat]).expect("non-empty patterns")
    }

    #[test]
    fn default_context_is_empty() {
        let r = dummy_recognizer();
        assert!(r.context().is_empty());
    }

    #[test]
    fn with_context_overrides_default() {
        const CTX: &[&str] = &["foo", "bar"];
        let r = dummy_recognizer().with_context(CTX);
        assert_eq!(r.context(), CTX);
    }

    #[test]
    fn with_context_preserves_order() {
        const CTX: &[&str] = &["alpha", "beta", "gamma"];
        let r = dummy_recognizer().with_context(CTX);
        assert_eq!(r.context(), &["alpha", "beta", "gamma"]);
    }

    #[test]
    fn with_context_last_call_wins() {
        const A: &[&str] = &["foo"];
        const B: &[&str] = &["bar"];
        let r = dummy_recognizer().with_context(A).with_context(B);
        assert_eq!(r.context(), B);
    }

    #[test]
    fn every_pattern_below_the_floor_can_rise_above_it() {
        // A pattern scoring under the floor redacts nothing unless a keyword
        // boosts it or a validator accepts it.
        let floor = ContextSettings::default().min_score_with_context;
        for r in all() {
            let can_validate = r.validator.can_accept();
            for p in r.patterns() {
                assert!(
                    p.score() >= floor || !r.context().is_empty() || can_validate,
                    "{} pattern {:?} scores below the floor with no keywords and no accepting validator",
                    r.name(),
                    p.name()
                );
            }
        }
    }
}
