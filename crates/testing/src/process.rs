//! Child processes: the `dbmcp` binary, and this test binary run again.

use std::process::Output;

/// A `dbmcp` command that sends no telemetry.
///
/// Only the integration tests of the `dbmcp` package can call it.
///
/// # Panics
///
/// When `CARGO_BIN_EXE_dbmcp` is not set.
#[must_use]
pub fn dbmcp() -> tokio::process::Command {
    // Read at run time: a nextest archive runs from another target directory.
    let mut command = tokio::process::Command::new(
        std::env::var("CARGO_BIN_EXE_dbmcp")
            .expect("cargo test (1.94+) and nextest set CARGO_BIN_EXE_dbmcp at run time"),
    );
    command.env("DO_NOT_TRACK", "1");
    command
}

/// A command that runs only the test `test` of this test binary, in a child.
///
/// `test` is the full path, such as `lifecycle::tests::serves`.
///
/// # Panics
///
/// When the path of this test binary is unknown.
#[must_use]
pub fn rerun(test: &str) -> std::process::Command {
    let mut command = std::process::Command::new(std::env::current_exe().expect("test binary path"));
    command.args(["--exact", test]);
    command
}

/// Asserts that a [`rerun`] child ran one test and that it passed.
///
/// # Panics
///
/// When the child failed or ran no test.
pub fn assert_one_passed(output: &Output) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    // A filter that matches no test also exits successfully.
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "child failed: {stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
