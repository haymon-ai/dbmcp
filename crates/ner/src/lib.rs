//! Named entity recognition: BERT token classification over ONNX Runtime.
//!
//! [`Model::load`] reads a model directory (`config.json`, `tokenizer.json`,
//! `model.onnx`). [`Model::analyze_batch`] tokenizes each text, splits long
//! texts into overlapping windows, runs the windows in batches, and decodes
//! BIO tags into [`Span`]s. The caller maps each label core (`PER` in
//! `B-PER`) to its own label type `L`; `None` reads as outside.

mod decode;
mod error;
mod labels;
mod model;

pub use decode::Span;
pub use error::Error;
pub use labels::split_bio;
pub use model::Model;
