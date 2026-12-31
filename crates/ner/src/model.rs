//! Model loading and batched inference over ONNX Runtime.

use std::path::Path;
use std::sync::Mutex;

use ort::environment::Environment;
use ort::session::Session;
use ort::value::Tensor;
use tokenizers::{Tokenizer, TruncationParams};

use crate::Error;
use crate::decode::{Span, decode_row};
use crate::labels::{parse_id2label, split_bio};

/// Maximum tokens per window, including the `[CLS]`/`[SEP]` special tokens.
const MAX_SEQ_LEN: usize = 512;

/// Token overlap between consecutive windows of an over-long input.
const STRIDE: usize = 128;

/// Maximum tokenized windows fed to one batched forward pass.
const BATCH_SIZE: usize = 16;

const CONFIG: &str = "config.json";
const TOKENIZER: &str = "tokenizer.json";
const ONNX: &str = "model.onnx";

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
    /// Checks that each file [`Model::load`] reads is in `model_dir` and readable, without loading it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Load`] naming the first file that is missing, unreadable or not a file.
    pub fn check(model_dir: &Path) -> Result<(), Error> {
        for name in [CONFIG, TOKENIZER, ONNX] {
            let file = std::fs::File::open(model_dir.join(name)).and_then(|file| file.metadata());
            match file {
                Ok(metadata) if metadata.is_file() => {}
                Ok(_) => return Err(Error::Load(format!("{name}: not a file"))),
                Err(error) => return Err(Error::Load(format!("{name}: {error}"))),
            }
        }
        Ok(())
    }

    /// Loads a model from `model_dir` (`config.json`, `tokenizer.json`, `model.onnx`).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Load`] when any artifact is missing or unreadable,
    /// `config.json` lacks a usable `id2label`, the ONNX session fails, or the
    /// first output declares a fixed class count other than the `id2label` length.
    pub fn load(model_dir: &Path) -> Result<Self, Error> {
        let raw = std::fs::read_to_string(model_dir.join(CONFIG)).map_err(|e| Error::Load(format!("{CONFIG}: {e}")))?;
        let labels = parse_id2label(&raw)?;

        let mut tokenizer =
            Tokenizer::from_file(model_dir.join(TOKENIZER)).map_err(|e| Error::Load(format!("{TOKENIZER}: {e}")))?;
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
            .commit_from_file(model_dir.join(ONNX))
            .map_err(|e| Error::Load(format!("{ONNX}: {e}")))?;
        let needs_token_type_ids = session.inputs().iter().any(|i| i.name() == "token_type_ids");
        // A dynamic (-1) class dimension is left to the per-call shape check.
        if let Some(shape) = session
            .outputs()
            .first()
            .and_then(|output| output.dtype().tensor_shape())
            && let Some(&classes) = shape.last()
            && usize::try_from(classes).is_ok_and(|n| n != labels.len())
        {
            return Err(Error::Load(format!(
                "model.onnx: logits shape {:?}, config.json id2label has {} labels",
                &**shape,
                labels.len()
            )));
        }

        Ok(Self {
            session: Mutex::new(session),
            tokenizer,
            labels,
            needs_token_type_ids,
            pad_id,
        })
    }

    /// The label cores of the model's BIO labels, e.g. `PER` for `B-PER`.
    pub fn label_cores(&self) -> impl Iterator<Item = &str> {
        self.labels
            .iter()
            .filter_map(|label| split_bio(label).map(|(core, _)| core))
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
        let mut results = vec![Vec::new(); texts.len()];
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

    fn run_chunk<L: Copy + PartialEq>(
        &self,
        chunk: &[Window],
        tags: &[(Option<L>, bool)],
        threshold: f32,
        results: &mut [Vec<Span<L>>],
    ) -> Result<(), Error> {
        let batch = chunk.len();
        let num_labels = tags.len();
        let max_len = chunk.iter().map(|w| w.enc.get_ids().len()).max().unwrap_or(0);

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
            let tti = w.enc.get_type_ids();
            let base = r * max_len;
            for t in 0..ids.len() {
                input_ids[base + t] = i64::from(ids[t]);
                attention[base + t] = i64::from(mask[t]);
                if self.needs_token_type_ids {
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
            let start = r * row_stride;
            let row_logits = logits
                .get(start..start + w.enc.get_ids().len() * num_labels)
                .ok_or_else(|| Error::Inference("logits row out of range".to_owned()))?;
            results[w.src].extend(decode_row(row_logits, tags, &w.enc, threshold));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn testdata() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata")
    }

    fn analyze(case: &str) -> Result<Vec<Vec<Span<()>>>, Error> {
        let model = Model::load(&testdata().join(case))?;
        model.analyze_batch(&["alice"], |core| (core == "PER").then_some(()), 0.5)
    }

    #[test]
    fn a_check_passes_a_model_directory_and_names_the_first_missing_file() {
        Model::check(&testdata().join("matching")).expect("every file is there");

        let err = Model::check(&testdata()).expect_err("no model files");
        assert!(
            matches!(&err, Error::Load(msg) if msg.starts_with("config.json: ")),
            "{err}"
        );
    }

    #[test]
    fn matching_logits_decode() {
        let spans = analyze("matching").expect("a model with one logit per label runs");
        let found: Vec<Vec<_>> = spans
            .iter()
            .map(|text| text.iter().map(|s| (s.label, s.start, s.end)).collect())
            .collect();
        assert_eq!(found, vec![vec![((), 0, 5)]]);
    }

    #[test]
    fn declared_extra_class_fails_the_load() {
        let err = analyze("extra_class").expect_err("a declared class count unlike id2label must fail the load");
        assert!(
            matches!(&err, Error::Load(msg) if msg.contains("logits shape")),
            "{err}"
        );
    }

    #[test]
    fn dynamic_extra_class_fails_the_call() {
        let err = analyze("dynamic_extra_class").expect_err("logits wider than id2label must fail the call");
        assert!(
            matches!(&err, Error::Inference(msg) if msg.contains("logits shape")),
            "{err}"
        );
    }

    #[test]
    fn runtime_refusal_fails_the_call() {
        let err = analyze("no_outputs").expect_err("a run ONNX Runtime refuses must fail the call");
        assert!(
            matches!(&err, Error::Inference(msg) if msg.starts_with("run:")),
            "{err}"
        );
    }
}
