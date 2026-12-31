//! Env handling: env files, `${}` substitution, and the process env stacked above them.

mod file;
mod layers;
mod template;

pub use file::{EnvFile, LineError, LineReason, Parsed, Unset, parse};
pub use layers::Layers;
pub use template::{Lookup, MAX_DEPTH, TemplateError, is_reference, literal, substitute, variables};
