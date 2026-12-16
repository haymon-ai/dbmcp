//! dbmcp entry point: the privacy first MCP server for SQL databases.
//!
//! Installs mimalloc as the global allocator and runs the [`App`] under
//! this binary's own Cargo name, version, description and homepage: the app parses the command
//! line, starts the Tokio runtime and reports a failed start.

use dbmcp_app::App;
use mimalloc::MiMalloc;
use std::process::ExitCode;

#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

fn main() -> ExitCode {
    App::builder(env!("CARGO_BIN_NAME"), env!("CARGO_PKG_VERSION"))
        .description(env!("CARGO_PKG_DESCRIPTION"))
        .homepage(env!("CARGO_PKG_HOMEPAGE"))
        .build()
        .run()
}
