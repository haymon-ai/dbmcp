//! Command-line parsing for dbmcp: [`parse`] and its [`Error`].

mod args;
mod cli;
mod error;
mod report;

pub use cli::parse;
pub use error::Error;
