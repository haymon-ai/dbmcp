//! Signal behaviour, checked in a child process that signals itself.
#![cfg(unix)]

use std::io::Read as _;
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// Env var naming the scenario the child runs.
const SCENARIO: &str = "DBMCP_SHUTDOWN_TEST_SCENARIO";

/// How long a child may run before the test kills it and fails.
const CHILD_TIMEOUT: Duration = Duration::from_secs(30);

/// Sends `signal` to this process.
#[allow(unsafe_code, reason = "`kill` has no safe wrapper in libc")]
fn kill_self(signal: libc::c_int) {
    // SAFETY: `kill` and `getpid` take and return plain integers; this only signals this process.
    let sent = unsafe { libc::kill(libc::getpid(), signal) };
    assert_eq!(sent, 0, "kill({signal}) failed");
}

/// Makes the child start with default `SIGINT` and `SIGTERM`, and `SIGHUP` set to `hangup`.
#[allow(unsafe_code, reason = "`pre_exec` and `signal` are unsafe")]
fn signals_start_as(command: &mut Command, hangup: libc::sighandler_t) {
    // SAFETY: the hook only calls `signal`, which is async-signal-safe.
    unsafe {
        command.pre_exec(move || {
            libc::signal(libc::SIGINT, libc::SIG_DFL);
            libc::signal(libc::SIGTERM, libc::SIG_DFL);
            libc::signal(libc::SIGHUP, hangup);
            Ok(())
        });
    }
}

/// Runs one scenario in a child process; the scenario prints its outcome.
#[test]
#[ignore = "run in a child process by the tests below"]
fn child() {
    let Ok(scenario) = std::env::var(SCENARIO) else {
        return;
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime builds");
    runtime.block_on(async {
        let signal = dbmcp_shutdown::signal();
        match scenario.as_str() {
            "repeat" => {
                kill_self(libc::SIGTERM);
                signal.await;
                kill_self(libc::SIGTERM);
                tokio::time::sleep(Duration::from_secs(5)).await;
                println!("still running");
            }
            "other" => {
                kill_self(libc::SIGINT);
                signal.await;
                kill_self(libc::SIGTERM);
                tokio::time::sleep(Duration::from_millis(300)).await;
                println!("still running");
            }
            "ignored" => {
                kill_self(libc::SIGHUP);
                let resolved = tokio::time::timeout(Duration::from_millis(300), signal).await.is_ok();
                println!("resolved: {resolved}");
            }
            "dropped" => {
                drop(signal);
                kill_self(libc::SIGTERM);
                tokio::time::sleep(Duration::from_millis(300)).await;
                println!("still running");
            }
            other => panic!("unknown scenario {other}"),
        }
    });
}

/// Runs [`child`] with `scenario` and `SIGHUP` starting as `hangup`; returns its status and stdout.
///
/// # Panics
///
/// Panics if the child still runs after [`CHILD_TIMEOUT`].
fn run(scenario: &str, hangup: libc::sighandler_t) -> (ExitStatus, String) {
    let mut command = Command::new(std::env::current_exe().expect("test binary path"));
    command
        .args(["--exact", "child", "--ignored", "--nocapture"])
        .env(SCENARIO, scenario)
        .stdout(Stdio::piped());
    signals_start_as(&mut command, hangup);
    let mut child = command.spawn().expect("child runs");
    let deadline = Instant::now() + CHILD_TIMEOUT;
    let status = loop {
        if let Some(status) = child.try_wait().expect("child status reads") {
            break status;
        }
        if Instant::now() >= deadline {
            child.kill().expect("child is killed");
            child.wait().expect("killed child is reaped");
            panic!("scenario {scenario} still running after {CHILD_TIMEOUT:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let mut stdout = String::new();
    child
        .stdout
        .take()
        .expect("stdout is piped")
        .read_to_string(&mut stdout)
        .expect("stdout reads");
    (status, stdout)
}

#[test]
fn same_signal_again_exits_at_once_with_128_plus_signal() {
    let (status, stdout) = run("repeat", libc::SIG_DFL);
    assert_eq!(status.code(), Some(128 + libc::SIGTERM), "stdout:\n{stdout}");
    assert!(!stdout.contains("still running"), "stdout:\n{stdout}");
}

#[test]
fn other_signal_during_shutdown_is_ignored() {
    let (status, stdout) = run("other", libc::SIG_DFL);
    assert!(status.success(), "stdout:\n{stdout}");
    assert!(stdout.contains("still running"), "stdout:\n{stdout}");
}

#[test]
fn signal_ignored_at_startup_gets_no_handler() {
    let (status, stdout) = run("ignored", libc::SIG_IGN);
    assert!(status.success(), "stdout:\n{stdout}");
    assert!(stdout.contains("resolved: false"), "stdout:\n{stdout}");
}

#[test]
fn dropping_the_future_restores_the_default_action() {
    let (status, stdout) = run("dropped", libc::SIG_DFL);
    assert_eq!(status.signal(), Some(libc::SIGTERM), "stdout:\n{stdout}");
    assert!(!stdout.contains("still running"), "stdout:\n{stdout}");
}
