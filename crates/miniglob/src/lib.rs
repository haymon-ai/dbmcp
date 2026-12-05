//! Case-folding glob matching for dotted name keys.

mod fold;
mod parse;
mod segment;
mod shadow;

pub use fold::{eq_folded, fold};
pub use parse::{GlobError, MAX_ALTERNATIVES, parse};
pub use segment::{Glob, Literal, Segment};
pub use shadow::{first_match, shadowed};
