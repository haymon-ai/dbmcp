//! PII analyzer and anonymizer for `dbmcp`.
//!
//! [`Redactor`] applies it to the query tools' output. Detection is regex
//! recognition with optional checksum validation, plus, in `full` mode, an NER pass when
//! `privacy::Config` names a model: person, location, organization, NRP, and
//! facility spans, depending on the model's labels. Inference runs locally
//! via ONNX Runtime with no network.
//!
//! # Quickstart
//!
//! ```
//! use dbmcp_privacy::{AnalyzeOptions, Analyzer, Operator, anonymize};
//!
//! let analyzer = Analyzer::with_defaults();
//! let text = "ping me at jane.doe@example.com";
//! let results = analyzer.analyze(text, &AnalyzeOptions::default());
//! let out = anonymize(text, results, &Operator::Replace);
//! assert_eq!(out.text, "ping me at <EMAIL_ADDRESS>");
//! ```

#![deny(missing_docs)]

pub mod analyzer;
pub mod anonymizer;
mod canonical;
pub mod cells;
mod codes;
pub mod context;
pub mod error;
pub mod ner;
pub mod operators;
pub mod overlap;
mod pattern;
mod process;
mod recognizers;
pub mod redact;
pub mod result;
pub mod score;
pub mod validation;
mod validators;
mod words;

pub use crate::analyzer::{AnalyzeOptions, Analyzer};
pub use crate::anonymizer::anonymize;
pub use crate::context::ContextSettings;
pub use crate::error::{NerError, RedactionError, RedactorInitError, ShapeError};
pub use crate::ner::NerEngine;
pub use crate::operators::{ChunkCount, Operator};
pub use crate::process::Process;
pub use crate::recognizers::Recognizer;
pub use crate::redact::{RedactionStats, Redactor};
pub use crate::result::{AnalysisExplanation, Detector, RecognizerResult};
pub use crate::score::{MAX_SCORE, Score};
pub use crate::validation::ValidationOutcome;
pub(crate) use dbmcp_types::privacy::{Category, Entity};
