//! Command-line interface for the dbmcp MCP server.
//!
//! Parses the `--config-file` / `--env-file` flags with clap, loads the
//! configuration, initialises tracing, and serves the selected transport
//! (`stdio` or `http`).

mod answer;
mod args;
mod cli;
mod diagnostic;
mod error;
mod http;
mod probe;
mod server;
mod stdio;

pub use answer::answer;
pub use cli::run;
pub use error::Error;
