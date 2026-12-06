//! The error type for loading and running a model.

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
