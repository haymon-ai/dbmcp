//! Optional ML/NER recognizer pass on top of [`dbmcp_ner`].
//!
//! The model-agnostic engine lives in `dbmcp-ner`; this module maps label
//! cores to [`Entity`], refuses a model with no supported label, applies the
//! category filter, drops code-like spans, and merges overlapping window
//! spans via `crate::overlap::resolve`.

use std::borrow::Cow;
use std::path::Path;

use crate::Entity;
use crate::error::NerError;
use crate::result::{AnalysisExplanation, Detector, RecognizerResult};
use crate::score::Score;
use crate::validation::ValidationOutcome;

/// Recognizer name stamped on every NER-produced [`RecognizerResult`].
const RECOGNIZER_NAME: &str = "BertNerRecognizer";

/// Entities the decoder can emit; drives the default allow-set and load gate.
pub(crate) const NER_ENTITIES: &[Entity] = &[
    Entity::Person,
    Entity::Location,
    Entity::Organization,
    Entity::Nrp,
    Entity::Facility,
];

/// Reports whether any BIO label maps to a supported NER entity.
fn has_supported_entity(labels: &[String]) -> bool {
    labels
        .iter()
        .any(|label| dbmcp_ner::split_bio(label).is_some_and(|(core, _)| entity_for_core(core).is_some()))
}

/// Maps a label core (without the `B-`/`I-` prefix) to a built-in entity.
///
/// Mirrors Presidio's `model_to_presidio_entity_mapping`, except `FAC` maps to
/// a distinct [`Entity::Facility`] rather than being folded into location.
fn entity_for_core(core: &str) -> Option<Entity> {
    match core {
        "PER" | "PERSON" => Some(Entity::Person),
        "LOC" | "GPE" => Some(Entity::Location),
        "ORG" | "ORGANIZATION" => Some(Entity::Organization),
        "NORP" | "NRP" => Some(Entity::Nrp),
        "FAC" => Some(Entity::Facility),
        _ => None,
    }
}

/// Reports whether an `entity` span at `text[start..end]` looks like a code.
///
/// Only `ORGANIZATION`, `LOCATION`, and `FACILITY` spans are checked; a
/// `PERSON` or NRP span is always kept. Three shapes count:
///
/// - A single letter or digit (`K` in `K-1042`).
/// - Every word is a listed code from [`crate::codes`] (`AT`, `EUR`, `AS`).
/// - Part of a namespaced identifier: two or more segments joined by `\` or
///   `::`, each starting with a capital or `_` (`App\Model\Order`,
///   `Foo::Bar`). Paths (`C:\Users`) and escapes (`Thanks\nSiemens`) do not.
fn code_like(text: &str, start: usize, end: usize, entity: Entity) -> bool {
    use crate::words::is_word_char;
    if !matches!(entity, Entity::Organization | Entity::Location | Entity::Facility) {
        return false;
    }
    let Some(span) = text.get(start..end) else {
        return false;
    };
    if span.chars().filter(|c| c.is_alphanumeric()).count() <= 1 {
        return true;
    }
    if span
        .split_whitespace()
        .all(|w| crate::codes::is_code(w.trim_matches(|c: char| !c.is_alphanumeric())))
    {
        return true;
    }
    let part = |c: char| is_word_char(c) || matches!(c, '\\' | ':');
    if !span.chars().all(part) {
        return false;
    }
    let from = text[..start].trim_end_matches(part).len();
    let to = text.len() - text[end..].trim_start_matches(part).len();
    let mut segments = text[from..to]
        .split("::")
        .flat_map(|s| s.split('\\'))
        .filter(|s| !s.is_empty());
    let mut count = 0;
    let named = segments.all(|s| {
        count += 1;
        s.starts_with(|c: char| c.is_uppercase() || c == '_') && s.chars().all(is_word_char)
    });
    named && count > 1
}

/// Builds a [`RecognizerResult`] from a decoded span; `None` for an invalid score.
fn span_to_result(span: dbmcp_ner::Span<Entity>) -> Option<RecognizerResult> {
    let score = Score::new(span.score).ok()?;
    Some(RecognizerResult {
        entity_type: span.label,
        start: span.start,
        end: span.end,
        score,
        explanation: AnalysisExplanation {
            recognizer_name: Cow::Borrowed(RECOGNIZER_NAME),
            pattern_name: None,
            original_score: score,
            validation: ValidationOutcome::Unknown,
            final_score: score,
            supportive_keyword: None,
            requires_context: false,
        },
        detector: Detector::Ner,
    })
}

/// Returns the message inside `error`, without its variant prefix.
///
/// [`NerError`] adds the same prefix again, so passing the full text would
/// print it twice.
fn message(error: dbmcp_ner::Error) -> String {
    match error {
        dbmcp_ner::Error::Load(message) | dbmcp_ner::Error::Inference(message) => message,
    }
}

/// A loaded NER model with dbmcp's threshold and category filter.
#[derive(Debug)]
pub struct NerEngine {
    model: dbmcp_ner::Model,
    threshold: Score,
    allowed: Vec<Entity>,
}

impl NerEngine {
    /// Loads a model from `model_dir` (`config.json`, `tokenizer.json`, `model.onnx`).
    ///
    /// `threshold` is the minimum aggregated span confidence to emit.
    ///
    /// # Errors
    ///
    /// Returns [`NerError::Load`] when the model fails to load or exposes no
    /// supported NER label.
    pub fn load(model_dir: &Path, threshold: Score) -> Result<Self, NerError> {
        let model = dbmcp_ner::Model::load(model_dir).map_err(|e| NerError::Load(message(e)))?;
        if !has_supported_entity(model.labels()) {
            return Err(NerError::Load("model exposes no supported NER label".to_owned()));
        }
        Ok(Self {
            model,
            threshold,
            allowed: NER_ENTITIES.to_vec(),
        })
    }

    /// Restricts which entities the engine emits (respects `privacy.categories`).
    pub(crate) fn set_allowed(&mut self, entities: impl IntoIterator<Item = Entity>) {
        self.allowed = entities.into_iter().collect();
    }

    /// Runs NER over one text, returning its spans as [`RecognizerResult`]s.
    ///
    /// # Errors
    ///
    /// Returns [`NerError::Inference`] on a tokenization or forward-pass failure.
    pub fn analyze(&self, text: &str) -> Result<Vec<RecognizerResult>, NerError> {
        Ok(self.analyze_batch(&[text])?.into_iter().next().unwrap_or_default())
    }

    /// Runs NER over many texts; returns one result list per input, index-aligned.
    ///
    /// # Errors
    ///
    /// Returns [`NerError::Inference`] on a tokenization or forward-pass failure.
    pub fn analyze_batch(&self, texts: &[&str]) -> Result<Vec<Vec<RecognizerResult>>, NerError> {
        let map = |core: &str| entity_for_core(core).filter(|entity| self.allowed.contains(entity));
        let batches = self
            .model
            .analyze_batch(texts, map, self.threshold.as_f32())
            .map_err(|e| NerError::Inference(message(e)))?;
        // Drop code-like spans, then merge overflow-window dupes per text. Dropping
        // first keeps a code-like span from claiming bytes another span covers.
        Ok(batches
            .into_iter()
            .zip(texts)
            .map(|(spans, text)| {
                let results: Vec<RecognizerResult> = spans
                    .into_iter()
                    .filter(|span| !code_like(text, span.start, span.end, span.label))
                    .filter_map(span_to_result)
                    .collect();
                if results.is_empty() {
                    results
                } else {
                    crate::overlap::resolve(text, results)
                }
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entity_for_core_maps_every_alias() {
        for (core, entity) in [
            ("PER", Entity::Person),
            ("PERSON", Entity::Person),
            ("LOC", Entity::Location),
            ("GPE", Entity::Location),
            ("ORG", Entity::Organization),
            ("ORGANIZATION", Entity::Organization),
            ("NORP", Entity::Nrp),
            ("NRP", Entity::Nrp),
            ("FAC", Entity::Facility),
        ] {
            assert_eq!(entity_for_core(core), Some(entity), "{core}");
        }
        for core in ["MISC", "DATE", "MONEY"] {
            assert_eq!(entity_for_core(core), None, "{core}");
        }
    }

    #[test]
    fn has_supported_entity_detects_targets() {
        assert!(has_supported_entity(&[
            "O".to_owned(),
            "B-PER".to_owned(),
            "I-LOC".to_owned()
        ]));
    }

    #[test]
    fn has_supported_entity_accepts_org_only_model() {
        // A CoNLL model lacking PER/LOC but exposing ORG must still load.
        assert!(has_supported_entity(&["O".to_owned(), "B-ORG".to_owned()]));
    }

    #[test]
    fn has_supported_entity_false_without_targets() {
        assert!(!has_supported_entity(&[
            "O".to_owned(),
            "B-MISC".to_owned(),
            "B-DATE".to_owned()
        ]));
    }

    #[test]
    fn ner_entities_match_decoder_mapping() {
        // Every advertised NER entity must be reachable through entity_for_core.
        for &entity in NER_ENTITIES {
            let core = match entity {
                Entity::Person => "PER",
                Entity::Location => "LOC",
                Entity::Organization => "ORG",
                Entity::Nrp => "NORP",
                Entity::Facility => "FAC",
                other => panic!("NER_ENTITIES lists an unmapped entity: {other}"),
            };
            assert_eq!(entity_for_core(core), Some(entity));
        }
    }

    /// `code_like` on the first occurrence of an `ORGANIZATION` `span` in `text`.
    fn code_like_at(text: &str, span: &str) -> bool {
        let start = text.find(span).expect("span occurs in text");
        code_like(text, start, start + span.len(), Entity::Organization)
    }

    #[test]
    fn code_like_never_drops_person_or_nrp_spans() {
        for (text, span) in [
            ("AT", "AT"),
            ("MEUSBURGER\\Huber", "Huber"),
            ("Thomas::Mueller", "Mueller"),
        ] {
            let start = text.find(span).expect("span occurs in text");
            for entity in [Entity::Person, Entity::Nrp] {
                assert!(
                    !code_like(text, start, start + span.len(), entity),
                    "{entity:?} {span:?}"
                );
            }
        }
        for entity in [Entity::Location, Entity::Facility] {
            assert!(code_like("DE", 0, 2, entity), "{entity:?}");
        }
    }

    #[test]
    fn code_like_drops_listed_codes_and_namespaced_identifiers() {
        let cases: &[(&str, &str, bool)] = &[
            // Listed codes.
            ("AT", "AT", true),
            ("AT, DE, CH", "DE", true),
            ("select `t`.`id` AS `id`", "AS", true),
            ("CREATE VIEW v AS SELECT 1", "CREATE VIEW", true),
            ("K-ORD-000011", "K", true),
            ("P. Schmidt GmbH", "P.", true),
            // Acronyms and names that are not codes.
            ("IBM", "IBM", false),
            ("Contract signed with BP", "BP", false),
            ("Flight from NYC to LA", "NYC", false),
            ("Mr. LEE called", "LEE", false),
            ("SAP SE", "SAP SE", false),
            ("at", "at", false),
            ("Li", "Li", false),
            ("李明", "李明", false),
            // Namespaced identifiers.
            ("App\\Model\\Order", "App", true),
            ("Siemens\\Billing\\Invoice", "Billing", true),
            ("\\App\\Model\\Order,", "Model", true),
            ("{\"type\":\"App\\\\Models\\\\User\"}", "Models", true),
            ("Foo::Bar::Baz", "Baz", true),
            ("see Foo::Bar now", "Bar", true),
            ("Vienna::Office", "Vienna", true),
            // Paths, accounts, escapes, punctuation.
            ("C:\\Users\\Siemens\\Documents", "Siemens", false),
            ("C:\\Users\\Siemens AG\\Docs", "Siemens AG", false),
            ("CORP\\siemens.billing", "siemens.billing", false),
            ("Thanks\\nSiemens", "Siemens", false),
            ("Call \\\"Siemens\\\" today", "Siemens", false),
            ("Meeting (Siemens AG) today", "Siemens", false),
            ("St. Louis", "St. Louis", false),
            ("Europe/Vienna", "Vienna", false),
            ("Name\u{a0}Siemens", "Siemens", false),
        ];
        for (text, span, expected) in cases {
            assert_eq!(code_like_at(text, span), *expected, "{span:?} in {text:?}");
        }
    }

    #[test]
    fn code_like_rejects_offsets_off_char_boundary() {
        assert!(!code_like("Müller", 0, 2, Entity::Organization));
    }

    #[test]
    fn span_to_result_stamps_recognizer_name_and_no_pattern() {
        let result = span_to_result(dbmcp_ner::Span {
            label: Entity::Person,
            start: 0,
            end: 5,
            score: 0.9,
        })
        .expect("0.9 is a valid score");
        assert_eq!(result.entity_type, Entity::Person);
        assert_eq!(result.explanation.recognizer_name, RECOGNIZER_NAME);
        assert!(result.explanation.pattern_name.is_none());
    }
}
