//! Context-aware confidence boost engine.
//!
//! Lifts a [`crate::RecognizerResult`] score when one of its source
//! recognizer's context keywords sits in the prefix / suffix word window
//! around the match, or in an external context list supplied by the
//! integration layer (e.g. the redactor's JSON key path split into
//! folded words), plus [`ContextSettings::cue_factor`] when a country cue
//! ([`Recognizer::with_cues`]) is there too; a cue alone lifts nothing, but a
//! cue and a weak word ([`Recognizer::with_weak_context`]) together count as a
//! keyword. Word boundaries come from `words`'s Unicode
//! `\w+`-style scan; a keyword matches a window word whole or split at `_`
//! and camelCase, as a key is (`nhs_number` supports `nhs`). Words are
//! lowercased and accents on Latin letters dropped, so `Straße` matches
//! `strasse`. No lemmatisation step.

use std::borrow::Cow;

use crate::recognizers::Recognizer;
use crate::result::RecognizerResult;
use crate::score::{MAX_SCORE, Score};
use crate::words::{fold, is_word_char, push_key_words, words};

/// Per-call tuning for the boost pass.
///
/// Constructed via [`Default::default`] — values are not user-tunable today.
/// `similarity_factor=0.35`, `cue_factor=0.02`, `min_score_with_context=0.4`,
/// `prefix_words=5`, `suffix_words=0`. Keyword comparison is whole-word (case-insensitive).
#[derive(Debug, Clone)]
pub struct ContextSettings {
    /// Score increment applied on a successful keyword match.
    pub similarity_factor: Score,
    /// Extra score increment when a country cue is beside the supporting keyword.
    pub cue_factor: Score,
    /// Score floor after a boost is applied.
    pub min_score_with_context: Score,
    /// Number of words before the match included in the window.
    pub prefix_words: u16,
    /// Number of words after the match included in the window.
    pub suffix_words: u16,
}

impl Default for ContextSettings {
    fn default() -> Self {
        Self {
            similarity_factor: Score::from_static(0.35),
            cue_factor: Score::from_static(0.02),
            min_score_with_context: Score::from_static(0.4),
            prefix_words: 5,
            suffix_words: 0,
        }
    }
}

/// Highest score a country cue can lift a result to; a cue never makes a score [`MAX_SCORE`].
const CUE_CAP: f32 = 0.99;

/// Apply the context boost pass to `results`, returning the kept results.
///
/// All `results` MUST originate from `recognizer` — the caller pairs each
/// per-recognizer batch with its producer. `external_context` is a slice
/// of already-folded word tokens supplied by the integration layer
/// (e.g. the redactor's JSON key path). A result whose pattern
/// [requires context](crate::Pattern::requiring_context) is dropped when no
/// keyword supports it, whatever its score.
#[must_use]
pub(crate) fn apply_context_boost(
    text: &str,
    results: Vec<RecognizerResult>,
    recognizer: &Recognizer,
    external_context: &[String],
    settings: &ContextSettings,
) -> Vec<RecognizerResult> {
    let keywords = recognizer.context();
    let cues = recognizer.cues();
    let weak = recognizer.weak_context();
    if keywords.is_empty() && weak.is_empty() {
        return results
            .into_iter()
            .filter(|result| !result.explanation.requires_context)
            .collect();
    }
    results
        .into_iter()
        .filter_map(|mut result| {
            let window = collect_window(
                text,
                result.start,
                result.end,
                recognizer.prefix_words().unwrap_or(settings.prefix_words),
                settings.suffix_words,
                recognizer.window_stops(),
            );
            let lists = [&window.whole[..], &window.split[..], external_context];
            // A cue adds to a keyword, or supports the match beside a weak word; alone it supports nothing.
            let cue = find_supportive_keyword(&lists, cues);
            let keyword =
                find_supportive_keyword(&lists, keywords).or_else(|| cue.and(find_supportive_keyword(&lists, weak)));
            match keyword.map(|keyword| cue.unwrap_or(keyword)) {
                Some(hit) if result.score < MAX_SCORE => {
                    boost(&mut result, hit, cue.map(|_| settings.cue_factor), settings);
                }
                Some(hit) => result.explanation.supportive_keyword = Some(Cow::Borrowed(hit)),
                None if result.explanation.requires_context => return None,
                None => {}
            }
            Some(result)
        })
        .collect()
}

/// Lifts `result` for the keyword `hit`, by `cue` more when `hit` is a country cue.
fn boost(result: &mut RecognizerResult, hit: &'static str, cue: Option<Score>, settings: &ContextSettings) {
    let mut boosted = boost_score(
        result.score,
        settings.similarity_factor,
        settings.min_score_with_context,
    );
    if let Some(factor) = cue {
        boosted = cue_score(boosted, factor);
    }
    result.score = boosted;
    result.explanation.final_score = boosted;
    result.explanation.supportive_keyword = Some(Cow::Borrowed(hit));
}

/// [Folded](fold) words around a match: each word whole, and split at `_` and camelCase.
struct Window {
    whole: Vec<String>,
    split: Vec<String>,
}

fn collect_window(text: &str, start: usize, end: usize, prefix: u16, suffix: u16, stops: &[&str]) -> Window {
    let safe_start = safe_left_boundary(text, start);
    let safe_end = safe_right_boundary(text, end);

    // Prefix: walk backward from `start` taking up to `prefix + 1` words.
    // The extra slot accommodates concatenated forms (FR-019).
    let take = usize::from(prefix).saturating_add(1);
    let mut tokens: Vec<&str> = words(&text[..safe_start]).rev().take(take).collect();
    tokens.reverse();
    let mut folded: Vec<String> = tokens.iter().map(|w| fold(w)).collect();
    if let Some(i) = folded.iter().rposition(|w| stops.contains(&w.as_str())) {
        tokens.drain(..=i);
        folded.drain(..=i);
    }

    // Slack-slot reaches into the leading characters of the match itself
    // (covers concatenated forms like "card4012..."): include the first
    // word of the match's own text, whole only, so its fragments are no keywords.
    let slack = words(&text[safe_start..safe_end]).next();
    let suffix_words: Vec<&str> = words(&text[safe_end..]).take(usize::from(suffix)).collect();

    let mut split = Vec::new();
    for tok in tokens.iter().chain(&suffix_words) {
        push_key_words(&mut split, tok);
    }
    let mut whole = folded;
    whole.extend(slack.iter().chain(&suffix_words).map(|w| fold(w)));
    Window { whole, split }
}

fn safe_left_boundary(text: &str, start: usize) -> usize {
    let mut s = start.min(text.len());
    while s > 0 && !text.is_char_boundary(s) {
        s -= 1;
    }
    s
}

fn safe_right_boundary(text: &str, end: usize) -> usize {
    let mut e = end.min(text.len());
    while e < text.len() && !text.is_char_boundary(e) {
        e += 1;
    }
    e
}

fn find_supportive_keyword(lists: &[&[String]], keywords: &[&'static str]) -> Option<&'static str> {
    // Every list is already folded; recognizer keywords are
    // pre-folded (debug_asserted by `with_context`).
    keywords
        .iter()
        .copied()
        .find(|&kw| lists.iter().any(|list| in_row(list, kw)))
}

/// Whether the words of `keyword`, split like the text, appear in a row in `list`.
fn in_row(list: &[String], keyword: &str) -> bool {
    let parts = || keyword.split(|c: char| !is_word_char(c)).filter(|p| !p.is_empty());
    let n = parts().count();
    n > 0 && list.windows(n).any(|run| run.iter().map(String::as_str).eq(parts()))
}

fn boost_score(current: Score, factor: Score, floor: Score) -> Score {
    // current, factor, floor are all in [0, 1] → sum is non-negative; clamp the top.
    let raw = current.as_f32() + factor.as_f32();
    let clamped = raw.max(floor.as_f32()).min(MAX_SCORE.as_f32());
    Score::new(clamped).expect("clamp guarantees [0, 1]")
}

/// Adds `factor` to `boosted`, capped at [`CUE_CAP`]; never lowers `boosted`.
fn cue_score(boosted: Score, factor: Score) -> Score {
    let cued = (boosted.as_f32() + factor.as_f32()).min(CUE_CAP);
    Score::new(cued.max(boosted.as_f32())).expect("max of two scores is a score")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Entity;
    use crate::pattern::Pattern;
    use crate::result::{AnalysisExplanation, Detector};
    use crate::validation::ValidationOutcome;

    fn default_settings() -> ContextSettings {
        ContextSettings {
            similarity_factor: Score::from_static(0.35),
            cue_factor: Score::from_static(0.02),
            min_score_with_context: Score::from_static(0.4),
            prefix_words: 5,
            suffix_words: 0,
        }
    }

    fn dummy_recognizer(name: &'static str, ctx: &'static [&'static str]) -> Recognizer {
        let pat = Pattern::new("p", r"\d+", Score::from_static(0.3)).expect("static");
        Recognizer::new(Entity::PhoneNumber, vec![pat])
            .expect("non-empty patterns")
            .with_name(name)
            .with_context(ctx)
    }

    fn result(score: f32, name: &'static str, start: usize, end: usize) -> RecognizerResult {
        let s = Score::new(score).expect("valid");
        RecognizerResult {
            entity_type: Entity::PhoneNumber,
            start,
            end,
            score: s,
            explanation: AnalysisExplanation {
                recognizer_name: Cow::Borrowed(name),
                pattern_name: Some(Cow::Borrowed("p")),
                original_score: s,
                validation: ValidationOutcome::Unknown,
                final_score: s,
                supportive_keyword: None,
                requires_context: false,
            },
            detector: Detector::Pattern,
        }
    }

    fn cued_recognizer(ctx: &'static [&'static str], cues: &'static [&'static str]) -> Recognizer {
        dummy_recognizer("R", ctx).with_cues(cues)
    }

    /// Boosts one result over the last 3 bytes of `text` (the value `415`).
    fn boosted(rec: &Recognizer, text: &str, base: f32, external: &[String]) -> RecognizerResult {
        let start = text.len() - 3;
        let out = apply_context_boost(
            text,
            vec![result(base, "R", start, text.len())],
            rec,
            external,
            &default_settings(),
        );
        assert_eq!(out.len(), 1, "{text:?}");
        out.into_iter().next().expect("one result")
    }

    #[test]
    fn cue_adds_its_factor_above_the_generic_boost() {
        let rec = cued_recognizer(&["passport"], &["hmpo"]);
        let generic = boosted(&rec, "passport 415", 0.05, &[]);
        assert_eq!(generic.score, Score::from_static(0.4));
        let cued = boosted(&rec, "hmpo passport 415", 0.05, &[]);
        assert_eq!(cued.score, Score::new(0.4 + 0.02).expect("valid"));
        assert_eq!(cued.explanation.final_score, cued.score);
        assert_eq!(cued.explanation.supportive_keyword.as_deref(), Some("hmpo"));
    }

    #[test]
    fn cue_on_a_higher_base() {
        let rec = cued_recognizer(&["passport"], &["hmpo"]);
        let cued = boosted(&rec, "hmpo passport 415", 0.1, &[]);
        assert_eq!(cued.score, Score::new(0.1 + 0.35 + 0.02).expect("valid"));
    }

    #[test]
    fn cue_has_no_effect_at_the_cap() {
        let rec = cued_recognizer(&["passport"], &["hmpo"]);
        assert_eq!(boosted(&rec, "passport 415", 0.7, &[]).score, MAX_SCORE);
        assert_eq!(boosted(&rec, "hmpo passport 415", 0.7, &[]).score, MAX_SCORE);
    }

    #[test]
    fn several_cues_add_the_factor_once() {
        let rec = cued_recognizer(&["passport"], &["hmpo", "uk passport"]);
        let cued = boosted(&rec, "uk passport hmpo 415", 0.05, &[]);
        assert_eq!(cued.score, Score::new(0.4 + 0.02).expect("valid"));
        assert_eq!(cued.explanation.supportive_keyword.as_deref(), Some("hmpo"));
    }

    #[test]
    fn cue_alone_supports_nothing() {
        for rec in [
            cued_recognizer(&["passport"], &["hmpo"]),
            cued_recognizer(&[], &["hmpo"]),
        ] {
            let kept = boosted(&rec, "hmpo 415", 0.05, &[]);
            assert_eq!(kept.score, Score::from_static(0.05));
            assert!(kept.explanation.supportive_keyword.is_none());
        }
    }

    #[test]
    fn cue_alone_drops_a_match_that_requires_context() {
        let rec = cued_recognizer(&["passport"], &["hmpo"]);
        let out = apply_context_boost("hmpo 415", vec![gated(1.0, 5, 8)], &rec, &[], &default_settings());
        assert!(out.is_empty());
    }

    #[test]
    fn cue_and_weak_word_together_boost() {
        let rec = cued_recognizer(&["bank"], &["routing"]).with_weak_context(&["account"]);
        let cued = boosted(&rec, "routing for the account 415", 0.05, &[]);
        assert_eq!(cued.score, Score::new(0.4 + 0.02).expect("valid"));
        assert_eq!(cued.explanation.supportive_keyword.as_deref(), Some("routing"));
    }

    #[test]
    fn weak_word_alone_supports_nothing() {
        let rec = cued_recognizer(&["bank"], &["routing"]).with_weak_context(&["account"]);
        let kept = boosted(&rec, "account 415", 0.05, &[]);
        assert_eq!(kept.score, Score::from_static(0.05));
        assert!(kept.explanation.supportive_keyword.is_none());
    }

    #[test]
    fn cue_in_the_key_path_boosts() {
        let rec = cued_recognizer(&["passport"], &["hmpo"]);
        let external = ["hmpo".to_string(), "passport".to_string()];
        let cued = boosted(&rec, "415", 0.05, &external);
        assert_eq!(cued.score, Score::new(0.4 + 0.02).expect("valid"));
        assert_eq!(cued.explanation.supportive_keyword.as_deref(), Some("hmpo"));
    }

    #[test]
    fn defaults_match_documented_values() {
        let settings = ContextSettings::default();
        assert_eq!(settings.prefix_words, 5);
        assert_eq!(settings.suffix_words, 0);
        assert_eq!(settings.similarity_factor, Score::from_static(0.35));
        assert_eq!(settings.cue_factor, Score::from_static(0.02));
        assert_eq!(settings.min_score_with_context, Score::from_static(0.4));
    }

    #[test]
    fn max_score_records_keyword_without_boost() {
        let rec = dummy_recognizer("R", &["phone"]);
        let text = "my phone 415";
        let out = apply_context_boost(text, vec![result(1.0, "R", 9, 12)], &rec, &[], &default_settings());
        assert_eq!(out[0].score, MAX_SCORE);
        assert_eq!(out[0].explanation.final_score, MAX_SCORE);
        assert_eq!(out[0].explanation.supportive_keyword.as_deref(), Some("phone"));
    }

    #[test]
    fn boost_skips_when_no_context_and_no_external() {
        let rec = dummy_recognizer("R", &[]);
        let text = "my phone 415";
        let out = apply_context_boost(text, vec![result(0.3, "R", 9, 12)], &rec, &[], &default_settings());
        assert!(out[0].explanation.supportive_keyword.is_none());
    }

    #[test]
    fn boost_lifts_score_above_floor() {
        let rec = dummy_recognizer("R", &["phone"]);
        let text = "my phone 415";
        let out = apply_context_boost(text, vec![result(0.1, "R", 9, 12)], &rec, &[], &default_settings());
        // 0.1 + 0.35 = 0.45, floor 0.4 → 0.45.
        assert!(out[0].score.as_f32() >= 0.4);
        assert_eq!(out[0].explanation.supportive_keyword.as_deref(), Some("phone"));
    }

    #[test]
    fn boost_clamps_to_max() {
        let rec = dummy_recognizer("R", &["phone"]);
        let text = "phone here 415";
        let out = apply_context_boost(text, vec![result(0.8, "R", 11, 14)], &rec, &[], &default_settings());
        assert_eq!(out[0].score, MAX_SCORE);
    }

    #[test]
    fn boost_uses_first_matching_keyword_only() {
        let rec = dummy_recognizer("R", &["phone", "telephone"]);
        let text = "phone telephone 415";
        let out = apply_context_boost(text, vec![result(0.1, "R", 16, 19)], &rec, &[], &default_settings());
        assert_eq!(out[0].explanation.supportive_keyword.as_deref(), Some("phone"));
    }

    #[test]
    fn whole_word_excludes_substring() {
        // "discard" must NOT satisfy the "card" keyword — whole-word only.
        let rec = dummy_recognizer("R", &["card"]);
        let text = "discard 4012";
        let out = apply_context_boost(text, vec![result(0.1, "R", 8, 12)], &rec, &[], &default_settings());
        assert!(out[0].explanation.supportive_keyword.is_none());
    }

    #[test]
    fn window_respects_utf8_boundaries() {
        let rec = dummy_recognizer("R", &["phone"]);
        let text = "naïve café phone 415"; // multibyte chars
        let phone_start = text.find("415").expect("found");
        let out = apply_context_boost(
            text,
            vec![result(0.1, "R", phone_start, phone_start + 3)],
            &rec,
            &[],
            &default_settings(),
        );
        assert_eq!(out[0].explanation.supportive_keyword.as_deref(), Some("phone"));
    }

    #[test]
    fn window_handles_match_at_input_start() {
        let rec = dummy_recognizer("R", &["phone"]);
        let text = "415 555 0142";
        let out = apply_context_boost(text, vec![result(0.1, "R", 0, 3)], &rec, &[], &default_settings());
        // No preceding context → no boost.
        assert!(out[0].explanation.supportive_keyword.is_none());
    }

    #[test]
    fn concatenated_form_resolved_via_slack_slot() {
        let rec = dummy_recognizer("R", &["card"]);
        // "card4012" — match starts at digit boundary; slack slot covers
        // the leading word of the match's own text.
        let text = "card4012";
        let out = apply_context_boost(text, vec![result(0.1, "R", 4, 8)], &rec, &[], &default_settings());
        // Slack slot picks up the leading "card" via prefix word split.
        assert_eq!(out[0].explanation.supportive_keyword.as_deref(), Some("card"));
    }

    #[test]
    fn external_context_alone_can_trigger_boost() {
        let rec = dummy_recognizer("R", &["phone"]);
        let text = "415"; // no surrounding text
        let external = [String::from("phone")];
        let out = apply_context_boost(text, vec![result(0.1, "R", 0, 3)], &rec, &external, &default_settings());
        assert_eq!(out[0].explanation.supportive_keyword.as_deref(), Some("phone"));
    }

    #[test]
    fn suffix_window_extends_after_match() {
        let rec = dummy_recognizer("R", &["phone"]);
        let text = "415 phone";
        let settings = ContextSettings {
            suffix_words: 2,
            prefix_words: 0,
            ..default_settings()
        };
        let out = apply_context_boost(text, vec![result(0.1, "R", 0, 3)], &rec, &[], &settings);
        assert_eq!(out[0].explanation.supportive_keyword.as_deref(), Some("phone"));
    }

    #[test]
    fn score_never_decreases() {
        let rec = dummy_recognizer("R", &["zzz"]); // never matches
        let text = "no keywords here 415";
        let out = apply_context_boost(text, vec![result(0.3, "R", 17, 20)], &rec, &[], &default_settings());
        assert_eq!(out[0].score, Score::from_static(0.3));
        assert!(out[0].explanation.supportive_keyword.is_none());
    }

    /// A result whose pattern requires context.
    fn gated(score: f32, start: usize, end: usize) -> RecognizerResult {
        let mut r = result(score, "R", start, end);
        r.explanation.requires_context = true;
        r
    }

    #[test]
    fn required_context_drops_unsupported_match_even_at_max() {
        let rec = dummy_recognizer("R", &["sin"]);
        let out = apply_context_boost("ref 415", vec![gated(1.0, 4, 7)], &rec, &[], &default_settings());
        assert!(out.is_empty());
    }

    #[test]
    fn required_context_drops_match_of_recognizer_without_keywords() {
        let rec = dummy_recognizer("R", &[]);
        let out = apply_context_boost("sin 415", vec![gated(1.0, 4, 7)], &rec, &[], &default_settings());
        assert!(out.is_empty());
    }

    #[test]
    fn required_context_keeps_match_with_window_keyword() {
        let rec = dummy_recognizer("R", &["sin"]);
        let out = apply_context_boost("SIN: 415", vec![gated(1.0, 5, 8)], &rec, &[], &default_settings());
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].score, MAX_SCORE);
    }

    #[test]
    fn required_context_keeps_match_with_column_keyword() {
        let rec = dummy_recognizer("R", &["sin"]);
        let external = vec!["sin".to_string()];
        let out = apply_context_boost("415", vec![gated(1.0, 0, 3)], &rec, &external, &default_settings());
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn multi_word_keyword_matches_words_in_a_row() {
        let rec = dummy_recognizer("R", &["social insurance"]);
        let text = "social insurance 415";
        let out = apply_context_boost(text, vec![result(0.1, "R", 17, 20)], &rec, &[], &default_settings());
        assert_eq!(
            out[0].explanation.supportive_keyword.as_deref(),
            Some("social insurance")
        );
    }

    #[test]
    fn multi_word_keyword_ignores_words_apart() {
        let rec = dummy_recognizer("R", &["social insurance"]);
        let text = "social security insurance 415";
        let out = apply_context_boost(text, vec![result(0.1, "R", 26, 29)], &rec, &[], &default_settings());
        assert!(out[0].explanation.supportive_keyword.is_none());
    }

    #[test]
    fn multi_word_keyword_matches_column_words() {
        let rec = dummy_recognizer("R", &["social insurance"]);
        let external = vec!["social".to_string(), "insurance".to_string(), "number".to_string()];
        let out = apply_context_boost(
            "415",
            vec![result(0.1, "R", 0, 3)],
            &rec,
            &external,
            &default_settings(),
        );
        assert_eq!(
            out[0].explanation.supportive_keyword.as_deref(),
            Some("social insurance")
        );
    }

    #[test]
    fn hyphenated_keyword_matches_like_the_text() {
        let rec = dummy_recognizer("R", &["steuer-id"]);
        let text = "Steuer-ID: 415";
        let out = apply_context_boost(text, vec![result(0.1, "R", 11, 14)], &rec, &[], &default_settings());
        assert_eq!(out[0].explanation.supportive_keyword.as_deref(), Some("steuer-id"));
    }

    #[test]
    fn snake_and_camel_case_words_support_their_parts() {
        let rec = dummy_recognizer("R", &["nhs", "social insurance"]);
        for text in [
            "Key (nhs_number)=(415",
            "Key (\"nhsNumber\")=(415",
            "social insurance_number 415",
        ] {
            assert!(
                boosted(&rec, text, 0.1, &[]).explanation.supportive_keyword.is_some(),
                "{text}"
            );
        }
    }
}
