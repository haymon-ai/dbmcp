//! Case-folding glob matching for dotted name keys.

mod fold;
mod matches;

pub use fold::fold;
pub use matches::matches;
