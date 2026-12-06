//! Signal behaviour, checked in a child process that signals itself.
#![cfg(unix)]

use std::process::{Command, ExitStatus};
use std::time::Duration;

/// Env var naming the scenario the child runs.
const SCENARIO: &str = "DBMCP_SHUTDOWN_TEST_SCENARIO";

/// Sends `signal` to this process with the `kill` command.
fn kill_self(signal: &str) {
    let status = Command::new("kill")
        .args([format!("-{signal}"), std::process::id().to_string()])
        .status()
        .expect("kill runs");
    assert!(status.success(), "kill -{signal} failed");
}

/// Runs one scenario in a child process; the scenario prints its outcome.
#[test]
#[ignore = "run in a child process by the tests below"]
fn child() {
    let Ok(scenario) = std::env::var(SCENARIO) else {
        return;
    };
    let runtime = tokio::runtime::Runtime::new().expect("runtime builds");
    runtime.block_on(async {
        let signal = dbmcp_shutdown::signal();
        match scenario.as_str() {
            "repeat" => {
                kill_self("TERM");
                signal.await;
                kill_self("TERM");
                tokio::time::sleep(Duration::from_secs(5)).await;
                println!("still running");
            }
            "other" => {
                kill_self("INT");
                signal.await;
                kill_self("TERM");
                tokio::time::sleep(Duration::from_millis(300)).await;
                println!("still running");
            }
            "ignored" => {
                kill_self("HUP");
                let resolved = tokio::time::timeout(Duration::from_millis(300), signal).await.is_ok();
                println!("resolved: {resolved}");
            }
            other => panic!("unknown scenario {other}"),
        }
    });
}

/// Runs [`child`] with `scenario`, optionally under `nohup`, and returns its status and stdout.
fn run(scenario: &str, nohup: bool) -> (ExitStatus, String) {
    let exe = std::env::current_exe().expect("test binary path");
    let mut command = if nohup {
        let mut command = Command::new("nohup");
        command.arg(exe);
        command
    } else {
        Command::new(exe)
    };
    command
        .args(["--exact", "child", "--ignored", "--nocapture"])
        .env(SCENARIO, scenario);
    let output = command.output().expect("child runs");
    (output.status, String::from_utf8_lossy(&output.stdout).into_owned())
}

#[test]
fn same_signal_again_exits_at_once_with_128_plus_signal() {
    let (status, stdout) = run("repeat", false);
    assert_eq!(status.code(), Some(128 + libc::SIGTERM), "stdout:\n{stdout}");
    assert!(!stdout.contains("still running"), "stdout:\n{stdout}");
}

#[test]
fn other_signal_during_shutdown_is_ignored() {
    let (status, stdout) = run("other", false);
    assert!(status.success(), "stdout:\n{stdout}");
    assert!(stdout.contains("still running"), "stdout:\n{stdout}");
}

#[test]
fn signal_ignored_at_startup_gets_no_handler() {
    let (status, stdout) = run("ignored", true);
    assert!(status.success(), "stdout:\n{stdout}");
    assert!(stdout.contains("resolved: false"), "stdout:\n{stdout}");
}
