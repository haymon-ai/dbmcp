//! dbmcp entry point: mimalloc, then [`App::run`] with this package's Cargo metadata.

use dbmcp_app::App;
use mimalloc::MiMalloc;
use std::process::ExitCode;

#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

fn main() -> ExitCode {
    App::new(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"))
        .description(env!("CARGO_PKG_DESCRIPTION"))
        .homepage(env!("CARGO_PKG_HOMEPAGE"))
        .run()
}
