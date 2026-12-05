//! Case-folding glob matching for dotted name keys.

mod fold;
mod matches;

pub use fold::{eq_folded, fold};
pub use matches::matches;
