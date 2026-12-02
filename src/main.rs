//! dbmcp entry point: the privacy first MCP server for SQL databases.
//!
//! Installs mimalloc as the global allocator, starts the Tokio runtime, and
//! delegates to [`dbmcp_cli::run`].

use mimalloc::MiMalloc;
use std::io::Write as _;
use std::process::ExitCode;

#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

fn main() -> ExitCode {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("failed to build the Tokio runtime");
    let result = runtime.block_on(dbmcp_cli::run(env!("CARGO_BIN_NAME"), env!("CARGO_PKG_VERSION")));
    // Tokio cannot cancel its blocking stdin read, so a signal-ended stdio
    // session would otherwise hang here until stdin closes.
    runtime.shutdown_background();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // Ignore a failed write: a panic here would skip the answer below.
            let _ = writeln!(std::io::stderr(), "{error}");
            // Answer a waiting MCP client's handshake.
            dbmcp_cli::answer(&error);
            error.exit_code()
        }
    }
}
