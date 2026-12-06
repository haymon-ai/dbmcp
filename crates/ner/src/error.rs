//! The error type for loading and running a model.

/// Why loading or running a model failed.
///
/// Callers rely on this `Result` to fail closed: the release profile aborts on panic.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("NER model load failed: {0}")]
    Load(String),
    #[error("NER inference failed: {0}")]
    Inference(String),
}
