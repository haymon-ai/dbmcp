//! Case-folding glob matching for dotted name keys.
//!
//! [`fold`] lowercases a key segment or a name one character at a time, so
//! both sides of a comparison fold the same way. [`matches()`] matches one
//! folded segment against a folded name, each `*` standing for any run of
//! characters.

mod fold;
mod matches;

pub use fold::fold;
pub use matches::matches;
