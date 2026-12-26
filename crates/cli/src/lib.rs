//! Command-line parsing for dbmcp; a build with its own arguments extends [`command`].

mod args;
mod cli;
mod error;
mod report;

pub use cli::{Invocation, command, load_options, parse};
pub use error::Error;
