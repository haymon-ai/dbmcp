//! Named entity recognition: BERT token classification over ONNX Runtime.
//!
//! [`Model::load`] reads a model directory (`config.json`, `tokenizer.json`,
//! `model.onnx`). [`Model::analyze_batch`] tokenizes each text, splits long
//! texts into overlapping windows, runs the windows in batches, and decodes
//! BIO tags into [`Span`]s. The caller maps each label core (`PER` in
//! `B-PER`) to its own label type `L`; `None` reads as outside.

use std::path::Path;
use std::sync::Mutex;

use ort::environment::Environment;
use ort::session::Session;
use ort::value::Tensor;
use tokenizers::{Tokenizer, TruncationParams};

/// Maximum tokens per window, including the `[CLS]`/`[SEP]` special tokens.
const MAX_SEQ_LEN: usize = 512;

/// Token overlap between consecutive windows of an over-long input.
const STRIDE: usize = 128;

/// Maximum tokenized windows fed to one batched forward pass.
const BATCH_SIZE: usize = 16;

/// Why loading or running a model failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The model directory, tokenizer, or weights could not be opened.
    #[error("NER model load failed: {0}")]
    Load(String),
    /// A tokenization or model forward-pass step failed.
    #[error("NER inference failed: {0}")]
    Inference(String),
}

/// One decoded entity span; `start..end` are byte offsets into its text.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Span<L> {
    /// The caller's label for the span.
    pub label: L,
    /// Byte offset of the first byte.
    pub start: usize,
    /// Byte offset one past the last byte.
    pub end: usize,
    /// Highest token probability inside the span.
    pub score: f32,
}

/// Returns the process-wide ONNX Runtime environment, creating it on first use.
fn environment() -> Result<Environment, Error> {
    // ONNX Runtime allows one live environment per process.
    static ENVIRONMENT: Mutex<Option<Environment>> = Mutex::new(None);
    let mut slot = ENVIRONMENT
        .lock()
        .map_err(|_| Error::Load("environment lock poisoned".to_owned()))?;
    if let Some(environment) = slot.as_ref() {
        return Ok(environment.clone());
    }
    let environment = ort::init()
        .build()
        .map_err(|e| Error::Load(format!("environment: {e}")))?;
    *slot = Some(environment.clone());
    Ok(environment)
}

/// Parses a Hugging Face `config.json` `id2label` object into an indexed list.
fn parse_id2label(raw: &str) -> Result<Vec<String>, Error> {
    #[derive(serde::Deserialize)]
    struct Config {
        id2label: std::collections::BTreeMap<usize, String>,
    }

    let cfg: Config = serde_json::from_str(raw).map_err(|e| Error::Load(format!("config.json parse: {e}")))?;
    let mut labels = Vec::with_capacity(cfg.id2label.len());
    for (expected, (idx, label)) in cfg.id2label.into_iter().enumerate() {
        if idx != expected {
            return Err(Error::Load(format!("id2label index {idx} out of range")));
        }
        labels.push(label);
    }
    Ok(labels)
}

/// Splits a BIO label into its core and a begin flag; `"O"` yields `None`.
#[must_use]
pub fn split_bio(label: &str) -> Option<(&str, bool)> {
    if let Some(core) = label.strip_prefix("B-") {
        Some((core, true))
    } else {
        label.strip_prefix("I-").map(|core| (core, false))
    }
}

/// Argmax index plus the softmax probability of that index.
fn softmax_argmax(logits: &[f32]) -> (usize, f32) {
    if logits.is_empty() {
        return (0, 0.0);
    }
    let mut best = 0;
    let mut best_val = f32::NEG_INFINITY;
    for (i, &v) in logits.iter().enumerate() {
        if v > best_val {
            best_val = v;
            best = i;
        }
    }
    let sum: f32 = logits.iter().map(|&v| (v - best_val).exp()).sum();
    let prob = if sum > 0.0 { 1.0 / sum } else { 0.0 };
    (best, prob)
}

/// One token's decoded BIO tag with its byte span and confidence.
#[derive(Debug, Clone, Copy)]
struct TokenTag<L> {
    label: Option<L>,
    is_begin: bool,
    score: f32,
    start: usize,
    end: usize,
}

impl<L> TokenTag<L> {
    /// A non-entity ("O") tag that closes any open span.
    const fn outside() -> Self {
        Self {
            label: None,
            is_begin: false,
            score: 0.0,
            start: 0,
            end: 0,
        }
    }
}

/// Collapses subword tags into one tag per word (HF "first" strategy).
fn aggregate_words<L: Copy>(tags: &[TokenTag<L>], word_ids: &[Option<u32>]) -> Vec<TokenTag<L>> {
    let mut out: Vec<TokenTag<L>> = Vec::with_capacity(tags.len());
    let mut current: Option<u32> = None;
    for (tag, &wid) in tags.iter().zip(word_ids) {
        match wid {
            Some(id) if current == Some(id) => {
                if let Some(last) = out.last_mut() {
                    last.end = tag.end;
                    last.score = last.score.max(tag.score);
                }
            }
            Some(id) => {
                current = Some(id);
                out.push(*tag);
            }
            None => {
                current = None;
                out.push(TokenTag::outside());
            }
        }
    }
    out
}

/// Merges contiguous BIO tags into spans, keeping those at or above `threshold`.
///
/// A span's score is the highest token probability it contains.
fn decode_spans<L: Copy + PartialEq>(tags: &[TokenTag<L>], threshold: f32) -> Vec<Span<L>> {
    let mut spans = Vec::new();
    let mut open: Option<Span<L>> = None;
    for tag in tags {
        match tag.label {
            Some(label) => {
                let continues = !tag.is_begin && open.as_ref().is_some_and(|o| o.label == label);
                if continues {
                    if let Some(o) = open.as_mut() {
                        o.end = tag.end;
                        o.score = o.score.max(tag.score);
                    }
                } else {
                    flush(&mut spans, open.take(), threshold);
                    open = Some(Span {
                        label,
                        start: tag.start,
                        end: tag.end,
                        score: tag.score,
                    });
                }
            }
            None => flush(&mut spans, open.take(), threshold),
        }
    }
    flush(&mut spans, open, threshold);
    spans
}

/// Pushes an open span onto `spans` when it is non-empty and meets `threshold`.
fn flush<L>(spans: &mut Vec<Span<L>>, open: Option<Span<L>>, threshold: f32) {
    if let Some(span) = open
        && span.end > span.start
        && span.score >= threshold
    {
        spans.push(span);
    }
}

/// One tokenized window paired with the index of the text it came from.
struct Window {
    src: usize,
    enc: tokenizers::Encoding,
}

/// Loaded token-classification session plus its tokenizer and label list.
///
/// `ort` runs inference through `&mut Session`, so the session sits behind a
/// `Mutex` and concurrent calls serialize on it.
pub struct Model {
    session: Mutex<Session>,
    tokenizer: Tokenizer,
    labels: Vec<String>,
    /// Whether the graph declares a `token_type_ids` input (`DistilBERT` omits it).
    needs_token_type_ids: bool,
    /// Token id used to right-pad batched rows; masked out, so its value is inert.
    pad_id: i64,
}

impl std::fmt::Debug for Model {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Model")
            .field("labels", &self.labels.len())
            .finish_non_exhaustive()
    }
}

impl Model {
    /// Loads a model from `model_dir` (`config.json`, `tokenizer.json`, `model.onnx`).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Load`] when any artifact is missing or unreadable,
    /// `config.json` lacks a usable `id2label`, or the ONNX session fails.
    pub fn load(model_dir: &Path) -> Result<Self, Error> {
        let raw = std::fs::read_to_string(model_dir.join("config.json"))
            .map_err(|e| Error::Load(format!("config.json: {e}")))?;
        let labels = parse_id2label(&raw)?;

        let mut tokenizer = Tokenizer::from_file(model_dir.join("tokenizer.json"))
            .map_err(|e| Error::Load(format!("tokenizer.json: {e}")))?;
        tokenizer
            .with_truncation(Some(TruncationParams {
                max_length: MAX_SEQ_LEN,
                stride: STRIDE,
                ..Default::default()
            }))
            .map_err(|e| Error::Load(format!("truncation config: {e}")))?;
        let pad_id = i64::from(
            tokenizer
                .get_padding()
                .map(|p| p.pad_id)
                .or_else(|| tokenizer.token_to_id("[PAD]"))
                .unwrap_or(0),
        );

        let session = Session::builder(&environment()?)
            .map_err(|e| Error::Load(format!("session builder: {e}")))?
            .commit_from_file(model_dir.join("model.onnx"))
            .map_err(|e| Error::Load(format!("model.onnx: {e}")))?;
        let needs_token_type_ids = session.inputs().iter().any(|i| i.name() == "token_type_ids");

        Ok(Self {
            session: Mutex::new(session),
            tokenizer,
            labels,
            needs_token_type_ids,
            pad_id,
        })
    }

    /// The model's labels in `id2label` order, e.g. `["O", "B-PER", "I-PER"]`.
    #[must_use]
    pub fn labels(&self) -> &[String] {
        &self.labels
    }

    /// Runs NER over many texts in batched forward passes.
    ///
    /// Returns one span list per input, index-aligned. `map` turns a label
    /// core into `L`, or `None` to treat it as outside; it runs once per
    /// label per call. Spans of an over-long text can overlap where its
    /// windows overlap; merging them is the caller's job.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Inference`] on a tokenization or forward-pass failure.
    pub fn analyze_batch<L: Copy + PartialEq>(
        &self,
        texts: &[&str],
        map: impl Fn(&str) -> Option<L>,
        threshold: f32,
    ) -> Result<Vec<Vec<Span<L>>>, Error> {
        let mut results: Vec<Vec<Span<L>>> = (0..texts.len()).map(|_| Vec::new()).collect();
        let tags: Vec<(Option<L>, bool)> = self
            .labels
            .iter()
            .map(|label| split_bio(label).map_or((None, false), |(core, begin)| (map(core), begin)))
            .collect();
        if tags.iter().all(|(label, _)| label.is_none()) {
            return Ok(results);
        }

        let mut windows: Vec<Window> = Vec::with_capacity(texts.len());
        for (i, text) in texts.iter().enumerate() {
            if text.is_empty() {
                continue;
            }
            let mut encoding = self
                .tokenizer
                .encode(*text, true)
                .map_err(|e| Error::Inference(format!("tokenize: {e}")))?;
            for overflow in encoding.take_overflowing() {
                if !overflow.get_ids().is_empty() {
                    windows.push(Window { src: i, enc: overflow });
                }
            }
            if !encoding.get_ids().is_empty() {
                windows.push(Window { src: i, enc: encoding });
            }
        }

        for chunk in windows.chunks(BATCH_SIZE) {
            self.run_chunk(chunk, &tags, threshold, &mut results)?;
        }
        Ok(results)
    }

    /// Runs one chunk of windows through the model and routes spans by source.
    fn run_chunk<L: Copy + PartialEq>(
        &self,
        chunk: &[Window],
        tags: &[(Option<L>, bool)],
        threshold: f32,
        results: &mut [Vec<Span<L>>],
    ) -> Result<(), Error> {
        let batch = chunk.len();
        let num_labels = self.labels.len();
        let max_len = chunk
            .iter()
            .map(|w| w.enc.get_ids().len())
            .max()
            .unwrap_or(0)
            .min(MAX_SEQ_LEN);
        if batch == 0 || max_len == 0 {
            return Ok(());
        }

        let mut input_ids = vec![self.pad_id; batch * max_len];
        let mut attention = vec![0_i64; batch * max_len];
        let mut type_ids = if self.needs_token_type_ids {
            vec![0_i64; batch * max_len]
        } else {
            Vec::new()
        };
        for (r, w) in chunk.iter().enumerate() {
            let ids = w.enc.get_ids();
            let mask = w.enc.get_attention_mask();
            let base = r * max_len;
            let real = ids.len().min(max_len);
            for t in 0..real {
                input_ids[base + t] = i64::from(ids[t]);
                attention[base + t] = i64::from(mask[t]);
            }
            if self.needs_token_type_ids {
                let tti = w.enc.get_type_ids();
                for t in 0..real {
                    type_ids[base + t] = i64::from(tti[t]);
                }
            }
        }

        let bdim = i64::try_from(batch).map_err(|_| Error::Inference("batch too large".to_owned()))?;
        let sdim = i64::try_from(max_len).map_err(|_| Error::Inference("sequence too long".to_owned()))?;
        let shape = [bdim, sdim];
        let make = |name: &str, data: Vec<i64>| -> Result<Tensor<i64>, Error> {
            Tensor::from_array((shape, data)).map_err(|e| Error::Inference(format!("{name}: {e}")))
        };
        let mut inputs = ort::inputs![
            "input_ids" => make("input_ids", input_ids)?,
            "attention_mask" => make("attention_mask", attention)?,
        ];
        if self.needs_token_type_ids {
            inputs.push(("token_type_ids".into(), make("token_type_ids", type_ids)?.into()));
        }

        // Copy the logits out so the decode below runs without the lock.
        let logits: Vec<f32> = {
            let mut session = self
                .session
                .lock()
                .map_err(|_| Error::Inference("session lock poisoned".to_owned()))?;
            let outputs = session.run(inputs).map_err(|e| Error::Inference(format!("run: {e}")))?;
            // Fail closed: a model that yields no usable logits must fail the
            // call, not return no spans.
            let Some(output) = outputs.values().next() else {
                return Err(Error::Inference("model has no outputs".to_owned()));
            };
            let (shape, logits) = output
                .try_extract_tensor::<f32>()
                .map_err(|e| Error::Inference(format!("extract logits: {e}")))?;
            let labels = i64::try_from(num_labels).map_err(|_| Error::Inference("too many labels".to_owned()))?;
            if **shape != [bdim, sdim, labels] {
                return Err(Error::Inference(format!(
                    "logits shape {shape:?}, expected [{bdim}, {sdim}, {labels}]"
                )));
            }
            logits.to_vec()
        };

        let row_stride = max_len * num_labels;
        for (r, w) in chunk.iter().enumerate() {
            let real = w.enc.get_ids().len().min(max_len);
            let start = r * row_stride;
            let Some(row_logits) = logits.get(start..start + real * num_labels) else {
                continue;
            };
            results[w.src].extend(decode_row(row_logits, num_labels, tags, &w.enc, threshold));
        }
        Ok(())
    }
}

/// Decodes one row of logits (`real_len × num_labels`, row-major) into spans.
fn decode_row<L: Copy + PartialEq>(
    logit_rows: &[f32],
    num_labels: usize,
    labels: &[(Option<L>, bool)],
    enc: &tokenizers::Encoding,
    threshold: f32,
) -> Vec<Span<L>> {
    let offsets = enc.get_offsets();
    let word_ids = enc.get_word_ids();
    let mut tags = Vec::with_capacity(word_ids.len());
    for t in 0..enc.get_ids().len() {
        // Special tokens ([CLS]/[SEP]) carry no word id; emit a closing "O".
        if word_ids.get(t).copied().flatten().is_none() {
            tags.push(TokenTag::outside());
            continue;
        }
        let logit_row = logit_rows.get(t * num_labels..(t + 1) * num_labels).unwrap_or(&[]);
        let (best, score) = softmax_argmax(logit_row);
        let (label, is_begin) = labels.get(best).copied().unwrap_or((None, false));
        let (start, end) = offsets.get(t).copied().unwrap_or((0, 0));
        tags.push(TokenTag {
            label,
            is_begin,
            score,
            start,
            end,
        });
    }
    decode_spans(&aggregate_words(&tags, word_ids), threshold)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tag(
        label: Option<&'static str>,
        is_begin: bool,
        score: f32,
        start: usize,
        end: usize,
    ) -> TokenTag<&'static str> {
        TokenTag {
            label,
            is_begin,
            score,
            start,
            end,
        }
    }

    #[test]
    fn split_bio_reads_prefix_and_core() {
        assert_eq!(split_bio("B-PER"), Some(("PER", true)));
        assert_eq!(split_bio("I-GPE"), Some(("GPE", false)));
        assert_eq!(split_bio("O"), None);
    }

    #[test]
    fn softmax_argmax_picks_max_and_normalises() {
        let (idx, prob) = softmax_argmax(&[0.0, 5.0, 1.0]);
        assert_eq!(idx, 1);
        assert!(prob > 0.9, "dominant logit should give high prob, got {prob}");
    }

    #[test]
    fn softmax_argmax_empty_is_zero() {
        assert_eq!(softmax_argmax(&[]), (0, 0.0));
    }

    #[test]
    fn decode_merges_consecutive_same_label_with_max_score() {
        let tags = [tag(Some("PER"), true, 0.9, 0, 5), tag(Some("PER"), false, 0.3, 6, 11)];
        let spans = decode_spans(&tags, 0.5);
        assert_eq!(spans.len(), 1);
        assert_eq!((spans[0].label, spans[0].start, spans[0].end), ("PER", 0, 11));
        assert!((spans[0].score - 0.9).abs() < 1e-6, "expected max 0.9");
    }

    #[test]
    fn decode_max_keeps_name_a_mean_would_drop() {
        let tags = [tag(Some("PER"), true, 0.9, 0, 5), tag(Some("PER"), false, 0.3, 6, 11)];
        assert_eq!(decode_spans(&tags, 0.7).len(), 1);
    }

    #[test]
    fn decode_splits_on_new_begin() {
        let tags = [tag(Some("PER"), true, 0.9, 0, 3), tag(Some("PER"), true, 0.9, 4, 7)];
        assert_eq!(decode_spans(&tags, 0.5).len(), 2);
    }

    #[test]
    fn decode_outside_token_closes_span() {
        let tags = [
            tag(Some("LOC"), true, 0.9, 0, 6),
            TokenTag::outside(),
            tag(Some("LOC"), true, 0.9, 10, 16),
        ];
        assert_eq!(decode_spans(&tags, 0.5).len(), 2);
    }

    #[test]
    fn decode_drops_below_threshold() {
        assert!(decode_spans(&[tag(Some("PER"), true, 0.3, 0, 5)], 0.5).is_empty());
    }

    #[test]
    fn decode_skips_zero_length_span() {
        assert!(decode_spans(&[tag(Some("PER"), true, 0.9, 4, 4)], 0.5).is_empty());
    }

    #[test]
    fn parse_id2label_builds_indexed_list() {
        let raw = r#"{"id2label": {"0": "O", "1": "B-PER", "2": "I-PER"}}"#;
        assert_eq!(
            parse_id2label(raw).expect("valid id2label"),
            vec!["O", "B-PER", "I-PER"]
        );
    }

    #[test]
    fn parse_id2label_rejects_missing_field() {
        assert!(parse_id2label("{}").is_err());
    }

    #[test]
    fn parse_id2label_rejects_out_of_range_index() {
        assert!(parse_id2label(r#"{"id2label": {"0": "O", "5": "B-PER"}}"#).is_err());
    }

    #[test]
    fn aggregate_folds_subwords_keeping_first_label_and_full_span() {
        let tags = [tag(Some("ORG"), true, 0.6, 0, 2), tag(None, false, 0.9, 2, 3)];
        let words = aggregate_words(&tags, &[Some(0), Some(0)]);
        assert_eq!(words.len(), 1);
        assert_eq!(words[0].label, Some("ORG"));
        assert_eq!((words[0].start, words[0].end), (0, 3));
        assert!((words[0].score - 0.9).abs() < 1e-6);
    }

    #[test]
    fn aggregate_first_label_suppresses_later_entity_subword() {
        let tags = [tag(None, false, 0.3, 0, 2), tag(Some("ORG"), true, 0.95, 2, 4)];
        let words = aggregate_words(&tags, &[Some(0), Some(0)]);
        assert_eq!(words.len(), 1);
        assert_eq!(words[0].label, None);
    }

    #[test]
    fn aggregate_passes_special_tokens_through_as_outside() {
        let tags = [
            TokenTag::outside(),
            tag(Some("PER"), true, 0.9, 0, 4),
            TokenTag::outside(),
        ];
        let words = aggregate_words(&tags, &[None, Some(0), None]);
        assert_eq!(words.len(), 3);
        assert_eq!(words[1].label, Some("PER"));
    }

    #[test]
    fn aggregate_keeps_distinct_words_separate_for_bio_merge() {
        let tags = [tag(Some("LOC"), true, 0.9, 0, 3), tag(Some("LOC"), false, 0.8, 4, 13)];
        let words = aggregate_words(&tags, &[Some(0), Some(1)]);
        assert_eq!(words.len(), 2);
        let spans = decode_spans(&words, 0.5);
        assert_eq!(spans.len(), 1);
        assert_eq!((spans[0].start, spans[0].end), (0, 13));
    }
}
