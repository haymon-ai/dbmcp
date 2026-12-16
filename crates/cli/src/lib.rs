//! Command-line interface for the dbmcp MCP server.
//!
//! Parses the `--config-file` / `--env-file` flags with clap into the
//! loader's `LoadOptions`, and words a rejected command line for the
//! waiting MCP client without echoing a value. `dbmcp-app` calls [`parse`]
//! from `App::run`; this crate does not know the app.

mod args;
mod cli;
mod error;
mod report;

pub use cli::parse;
pub use error::Error;
