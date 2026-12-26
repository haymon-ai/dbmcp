//! Command-line parsing for dbmcp: [`parse`], or [`command`] and [`load_options`] for a build with its own arguments.

mod args;
mod cli;
mod error;
mod report;

pub use cli::{command, load_options, parse};
pub use error::Error;
