//! Named entity recognition: BERT token classification over ONNX Runtime.

mod decode;
mod error;
mod labels;
mod model;

pub use decode::Span;
pub use error::Error;
pub use model::Model;
