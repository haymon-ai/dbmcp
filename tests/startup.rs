//! Spawns `dbmcp` before any connection and checks what it prints.
//!
//! Most cases start with a broken config and check the handshake answer; the
//! rest cover `--check`, `--help` and `--version`. No database is needed: no case
//! connects, so this target runs in the default `cargo nextest run`.

use std::assert_matches;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::{Duration, Instant};

use rmcp::ServiceExt as _;
use rmcp::model::ProtocolVersion;
use rmcp::service::{ClientInitializeError, ClientLifecycleMode, ClientServiceExt as _};
use rmcp::transport::TokioChildProcess;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::process::{Child, ChildStdin, Command};

/// A Claude Code style handshake: the discover probe, then `initialize`.
const HANDSHAKE: &str = concat!(
    r#"{"jsonrpc":"2.0","id":"server-discover-probe-1","method":"server/discover","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}"#,
    "\n",
    r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"0"}}}"#,
    "\n",
);

/// Returns a `dbmcp` command with a clean environment and no telemetry.
fn dbmcp(home: &Path) -> Command {
    // Read at run time: a nextest archive runs from another target directory.
    let mut command = Command::new(
        std::env::var("CARGO_BIN_EXE_dbmcp")
            .expect("cargo test (1.94+) and nextest set CARGO_BIN_EXE_dbmcp at run time"),
    );
    command
        .env_clear()
        .env("DO_NOT_TRACK", "1")
        .env("HOME", home)
        .env("USERPROFILE", home)
        .kill_on_drop(true);
    // Windows needs `SystemRoot` to start a process at all.
    for name in ["PATH", "SystemRoot"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
}

/// Spawns `command` with piped stdio and writes `input` to its stdin.
async fn spawn(mut command: Command, input: &str) -> (Child, ChildStdin) {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().expect("spawn dbmcp");
    let mut stdin = child.stdin.take().expect("stdin");
    stdin.write_all(input.as_bytes()).await.expect("write stdin");
    (child, stdin)
}

/// Writes `input` to the child's stdin, closes it, and waits for exit.
async fn run(command: Command, input: &str) -> Output {
    let (child, stdin) = spawn(command, input).await;
    drop(stdin);
    wait(child).await
}

/// Waits up to 20 s for `child` to exit and collects its output.
async fn wait(child: Child) -> Output {
    tokio::time::timeout(Duration::from_secs(20), child.wait_with_output())
        .await
        .expect("dbmcp exits")
        .expect("wait for dbmcp")
}

/// Writes `input` to the child's stdin and keeps it open until exit.
///
/// Returns the run time too.
async fn run_open(command: Command, input: &str) -> (Output, Duration) {
    let start = Instant::now();
    let (child, stdin) = spawn(command, input).await;
    let output = wait(child).await;
    drop(stdin);
    (output, start.elapsed())
}

/// Returns a start that fails on an invalid `DBMCP_DB_PORT`.
fn broken_port(home: &Path) -> Command {
    let mut command = dbmcp(home);
    command.env("DBMCP_DB_BACKEND", "postgres").env("DBMCP_DB_PORT", "abc");
    command
}

/// Spawns `command` as an rmcp client transport, discarding its stderr.
fn client_transport(command: Command) -> TokioChildProcess {
    TokioChildProcess::builder(command)
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn dbmcp")
        .0
}

/// Asserts that `command` exits 1 at once and answers nothing, with stdin open.
async fn assert_skips_the_answer(command: Command) {
    let (output, took) = run_open(command, HANDSHAKE).await;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty(), "{}", String::from_utf8_lossy(&output.stdout));
    assert!(took < Duration::from_secs(5), "exits at once: {took:?}");
}

/// Returns the last reply's error message.
fn last_message(output: &Output) -> String {
    replies(output)
        .last()
        .and_then(|reply| reply["error"]["message"].as_str())
        .expect("initialize reply")
        .to_owned()
}

/// Parses each stdout line as a JSON-RPC message.
fn replies(output: &Output) -> Vec<Value> {
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).expect("each stdout line is JSON"))
        .collect()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn temp_home() -> tempfile::TempDir {
    tempfile::tempdir().expect("temp home")
}

fn write(dir: &Path, name: &str, text: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, text).expect("write fixture");
    path
}

#[tokio::test]
async fn broken_setting_answers_discover_and_initialize_then_exits_1() {
    let home = temp_home();
    let output = run(broken_port(home.path()), HANDSHAKE).await;

    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let replies = replies(&output);
    assert_eq!(replies.len(), 2, "{replies:?}");
    assert_eq!(replies[0]["id"], "server-discover-probe-1");
    assert_eq!(replies[0]["error"]["code"], -32601);
    assert_eq!(replies[1]["id"], 0);
    assert_eq!(replies[1]["error"]["code"], -32603);
    let message = replies[1]["error"]["message"].as_str().expect("message");
    let first = message.lines().next().expect("first line");
    assert!(
        first.starts_with("dbmcp could not start: invalid settings: DBMCP_DB_PORT: database.port:"),
        "{first}"
    );
    assert!(first.chars().count() <= 190);
    assert!(message.ends_with("restart the dbmcp server in your MCP client."));
    assert!(
        stderr(&output).contains("invalid settings:"),
        "stderr keeps the full text"
    );
}

#[tokio::test]
async fn rmcp_client_receives_the_error() {
    let home = temp_home();
    let transport = client_transport(broken_port(home.path()));
    let error = ().serve(transport).await.expect_err("the handshake fails");
    match error {
        ClientInitializeError::JsonRpcError(data) => {
            assert_eq!(data.code.0, -32603);
            assert!(
                data.message.starts_with("dbmcp could not start: invalid settings:"),
                "{}",
                data.message
            );
        }
        other => panic!("expected a JSON-RPC error, got {other}"),
    }
}

/// Pins the condition under which Codex falls back to the legacy handshake.
///
/// Codex probes in auto mode and restarts in legacy mode only when discover
/// failed with `-32601`.
#[tokio::test]
async fn auto_lifecycle_falls_back_after_method_not_found() {
    let home = temp_home();
    let transport = client_transport(broken_port(home.path()));
    let lifecycle = ClientLifecycleMode::Auto {
        preferred_versions: vec![ProtocolVersion::V_2026_07_28],
        legacy_version: None,
    };
    let error = ().serve_with_lifecycle(transport, lifecycle).await.expect_err("the handshake fails");
    let ClientInitializeError::LegacyFallbackFailed { discover, fallback } = error else {
        panic!("expected a legacy fallback, got {error}");
    };
    assert_matches!(
        *discover, ClientInitializeError::JsonRpcError(ref data) if data.code.0 == -32601,
        "{discover}"
    );
    assert_matches!(
        *fallback, ClientInitializeError::JsonRpcError(ref data) if data.code.0 == -32603,
        "{fallback}"
    );
}

#[tokio::test]
async fn closed_stdin_writes_nothing_and_exits_1() {
    let home = temp_home();
    let output = run(broken_port(home.path()), "").await;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
}

#[tokio::test]
async fn notification_before_initialize_is_ignored() {
    let home = temp_home();
    let command = broken_port(home.path());
    let input = concat!(
        r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":7,"method":"initialize","params":{}}"#,
        "\n",
    );
    let output = run(command, input).await;
    let replies = replies(&output);
    assert_eq!(replies.len(), 1, "{replies:?}");
    assert_eq!(replies[0]["id"], 7);
    assert_eq!(replies[0]["error"]["code"], -32603);
}

#[tokio::test]
async fn unknown_flag_on_a_pipe_answers_and_keeps_exit_2() {
    let home = temp_home();
    let mut command = dbmcp(home.path());
    command.arg("--bogus");
    let output = run(command, HANDSHAKE).await;
    assert_eq!(output.status.code(), Some(2));
    let message = last_message(&output);
    assert!(
        message.starts_with("dbmcp could not start: invalid arguments: unexpected argument '--bogus' found"),
        "{message}"
    );
    assert!(!message.contains("Usage:"));
}

#[tokio::test]
async fn positional_argument_is_never_echoed_to_the_client() {
    const MARKER: &str = "MARKER-positional-token";
    let home = temp_home();
    let mut command = dbmcp(home.path());
    command.arg(MARKER);
    let output = run(command, HANDSHAKE).await;
    assert_eq!(output.status.code(), Some(2));
    assert!(!String::from_utf8_lossy(&output.stdout).contains(MARKER));
    assert!(!replies(&output).is_empty());
    assert!(stderr(&output).contains(MARKER), "stderr keeps the full text");
}

#[tokio::test]
async fn http_transport_in_the_process_env_skips_the_answer() {
    let home = temp_home();
    let mut command = broken_port(home.path());
    command.env("DBMCP_TRANSPORT", "http");
    assert_skips_the_answer(command).await;
}

#[tokio::test]
async fn required_variable_message_and_home_stay_off_the_client() {
    const MARKER: &str = "MARKER-required-message";
    let home = temp_home();
    let config = write(
        home.path(),
        "dbmcp.yaml",
        &format!("database:\n  backend: postgres\n  password: ${{DB_PASS:?{MARKER}}}\n"),
    );
    let mut command = dbmcp(home.path());
    command.arg("--config-file").arg(&config);
    let output = run(command, HANDSHAKE).await;
    assert_eq!(output.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.contains(MARKER), "{stdout}");
    assert!(
        stdout.contains("required variable DB_PASS is missing a value"),
        "{stdout}"
    );
    let home_text = home.path().to_string_lossy().replace('\\', "\\\\");
    assert!(!stdout.contains(home_text.as_str()), "{stdout}");
    assert!(stdout.contains("~/dbmcp.yaml"), "{stdout}");
    assert!(stderr(&output).contains(MARKER), "stderr keeps the full text");
}

#[tokio::test]
async fn ssh_key_parse_failure_answers_with_a_fixed_reason() {
    let home = temp_home();
    let output = run(broken_ssh_key(home.path()), HANDSHAKE).await;
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let message = last_message(&output);
    assert!(
        message.starts_with(
            "dbmcp could not start: SSH tunnel: failed to parse SSH key ~/id_test; details in the server log"
        ),
        "{message}"
    );
    let stderr = stderr(&output);
    assert_eq!(
        stderr.matches("failed to parse SSH key").count(),
        1,
        "written once: {stderr}"
    );
}

#[tokio::test]
async fn ner_model_failure_stops_startup_before_the_ssh_tunnel() {
    let home = temp_home();
    let model = home.path().join("ner");
    std::fs::create_dir(&model).expect("model dir");
    let mut command = broken_ssh_key(home.path());
    command.env("DBMCP_PRIVACY_MODEL", &model);
    let output = run(command, HANDSHAKE).await;
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let message = last_message(&output);
    assert!(
        message.starts_with("dbmcp could not start: privacy: NER model load failed (~/ner)"),
        "{message}"
    );
    assert!(
        !stderr(&output).contains("failed to parse SSH key"),
        "the tunnel never starts"
    );
}

/// Returns an SSH start that fails on a key that does not parse.
fn broken_ssh_key(home: &Path) -> Command {
    let key = write(home, "id_test", "not a key\n");
    let mut command = dbmcp(home);
    command
        .env("DBMCP_DB_BACKEND", "postgres")
        .env("DBMCP_SSH_HOST", "127.0.0.1")
        .env("DBMCP_SSH_USER", "tester")
        .env("DBMCP_SSH_KEY", &key)
        .env("DBMCP_SSH_STRICT_HOST_KEY_CHECKING", "no");
    command
}

#[tokio::test]
async fn init_failure_reaches_stderr_before_the_answer() {
    let home = temp_home();
    let (mut child, stdin) = spawn(broken_ssh_key(home.path()), HANDSHAKE).await;
    let mut lines = BufReader::new(child.stdout.take().expect("stdout")).lines();
    for _ in 0..2 {
        tokio::time::timeout(Duration::from_secs(20), lines.next_line())
            .await
            .expect("a reply in time")
            .expect("read stdout")
            .expect("a reply line");
    }
    // A client may kill the process as soon as it has the answer.
    child.start_kill().expect("kill dbmcp");
    child.wait().await.expect("wait for dbmcp");
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .expect("stderr")
        .read_to_string(&mut stderr)
        .await
        .expect("read stderr");
    assert!(stderr.contains("failed to parse SSH key"), "{stderr}");
    drop(stdin);
}

#[tokio::test]
async fn help_lists_only_file_flags_and_hides_secrets() {
    const SECRET: &str = "hunter2-help-secret";
    let home = temp_home();
    let mut command = dbmcp(home.path());
    command.arg("--help");
    for name in [
        "DBMCP_DB_PASSWORD",
        "DBMCP_SSH_PASSWORD",
        "DBMCP_SSH_KEY_PASSPHRASE",
        "DBMCP_HTTP_AUTH_TOKEN",
    ] {
        command.env(name, SECRET);
    }
    let output = run(command, "").await;
    assert!(output.status.success(), "--help must succeed");
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(
        help.contains("--config-file <PATH>") && help.contains("--env-file <PATH>") && help.contains("--check"),
        "{help}"
    );
    assert!(!help.contains("--db-"), "settings flags are gone:\n{help}");
    assert!(!help.contains(SECRET), "--help leaked a secret:\n{help}");
}

#[tokio::test]
async fn version_reports_binary_name_and_version() {
    let home = temp_home();
    let mut command = dbmcp(home.path());
    let name = Path::new(command.as_std().get_program())
        .file_stem()
        .and_then(|stem| stem.to_str())
        .expect("binary name")
        .to_owned();
    let expected = format!("{name} {}\n", env!("CARGO_PKG_VERSION"));
    command.arg("--version");
    let output = run(command, "").await;
    assert!(output.status.success(), "--version must succeed");
    assert_eq!(String::from_utf8_lossy(&output.stdout), expected);
}

#[tokio::test]
async fn http_transport_in_a_config_file_skips_the_answer() {
    let home = temp_home();
    let config = write(
        home.path(),
        "dbmcp.yaml",
        "transport: http\ndatabase:\n  backend: postgres\n  port: abc\n",
    );
    let mut command = dbmcp(home.path());
    command.arg("--config-file").arg(&config);
    assert_skips_the_answer(command).await;
}

#[tokio::test]
async fn http_transport_in_an_env_file_skips_the_answer() {
    let home = temp_home();
    let env_file = write(home.path(), ".env", "DBMCP_TRANSPORT=http\nDBMCP_DB_BACKEND=sqlite\n");
    let mut command = dbmcp(home.path());
    command.arg("--env-file").arg(&env_file);
    assert_skips_the_answer(command).await;
}

#[tokio::test]
async fn http_transport_in_an_env_file_survives_a_broken_config_file() {
    let home = temp_home();
    let env_file = write(home.path(), ".env", "DBMCP_TRANSPORT=http\n");
    let config = write(home.path(), "dbmcp.yaml", "database: [\n");
    let mut command = dbmcp(home.path());
    command
        .arg("--env-file")
        .arg(&env_file)
        .arg("--config-file")
        .arg(&config);
    assert_skips_the_answer(command).await;
}

#[tokio::test]
async fn open_stdin_waits_the_grace_after_initialize_then_exits() {
    let home = temp_home();
    let (output, took) = run_open(broken_port(home.path()), HANDSHAKE).await;
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(replies(&output).len(), 2);
    assert!(
        took >= Duration::from_millis(1400) && took < Duration::from_secs(8),
        "{took:?}"
    );
}

#[tokio::test]
async fn argument_values_are_never_echoed_to_the_client() {
    const MARKER: &str = "MARKER-argument-value";
    for args in [
        vec![format!("--help={MARKER}")],
        vec![format!("-- {MARKER}")],
        vec!["--config-file".to_owned()],
    ] {
        let home = temp_home();
        let mut command = dbmcp(home.path());
        command.args(&args);
        let output = run(command, HANDSHAKE).await;
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(!stdout.contains(MARKER), "{args:?}: {stdout}");
        assert!(!stdout.contains("For more information"), "{args:?}: {stdout}");
        assert!(!replies(&output).is_empty(), "{args:?}");
    }
}

#[tokio::test]
async fn ner_model_failure_answers_with_a_fixed_reason() {
    let home = temp_home();
    let model = home.path().join("ner");
    std::fs::create_dir(&model).expect("model dir");
    let mut command = dbmcp(home.path());
    command
        .env("DBMCP_DB_BACKEND", "postgres")
        .env("DBMCP_PRIVACY_MODEL", &model);
    let output = run(command, HANDSHAKE).await;
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let message = last_message(&output);
    assert!(
        message.starts_with("dbmcp could not start: privacy: NER model load failed (~/ner); details in the server log"),
        "{message}"
    );
    assert!(
        !message.contains("config.json"),
        "the loader's own text stays in stderr"
    );
    let err = stderr(&output);
    assert!(err.contains("config.json"));
    assert_eq!(
        err.matches("server initialisation failed").count(),
        1,
        "written once: {err}"
    );
    assert_eq!(
        replies(&output).len(),
        2,
        "the probe and initialize, each answered once"
    );
}

#[tokio::test]
async fn second_source_tunnel_failure_names_the_source() {
    let home = temp_home();
    let key = write(home.path(), "id_test", "not a key\n");
    let config = write(
        home.path(),
        "dbmcp.yaml",
        &format!(
            "database:\n  backend: postgres\nsources:\n  sales: {{}}\n  hr:\n    ssh:\n      host: 127.0.0.1\n      user: tester\n      key: {}\n      strict_host_key_checking: \"no\"\n",
            key.display()
        ),
    );
    let mut command = dbmcp(home.path());
    command.arg("--config-file").arg(&config);
    let output = run(command, HANDSHAKE).await;
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let message = last_message(&output);
    assert!(
        message.starts_with(
            "dbmcp could not start: SSH tunnel: source `hr`: failed to parse SSH key ~/id_test; details in the server log"
        ),
        "{message}"
    );
}

#[tokio::test]
async fn bad_entry_setting_names_the_entry_without_its_value() {
    let home = temp_home();
    let config = write(
        home.path(),
        "dbmcp.yaml",
        "sources:\n  sales: {}\n  hr:\n    database:\n      port: s3cret\n",
    );
    let mut command = dbmcp(home.path());
    command.arg("--config-file").arg(&config);
    let output = run(command, HANDSHAKE).await;
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let message = last_message(&output);
    assert!(
        message.starts_with("dbmcp could not start: invalid settings: ~/dbmcp.yaml:5:13: sources.hr.database.port:"),
        "{message}"
    );
    assert!(!message.contains("s3cret") && !stderr(&output).contains("s3cret"));
}

#[tokio::test]
async fn empty_sources_stop_startup() {
    let home = temp_home();
    let config = write(home.path(), "dbmcp.yaml", "sources: {}\n");
    let mut command = dbmcp(home.path());
    command.arg("--config-file").arg(&config);
    let output = run(command, HANDSHAKE).await;
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let message = last_message(&output);
    assert!(
        message.starts_with(
            "dbmcp could not start: invalid settings: ~/dbmcp.yaml:1:10: sources: must list at least one source"
        ),
        "{message}"
    );
}

/// A valid config that would log a load warning.
const VALID: &str = "database:\n  backend: sqlite\n  name: missing.db\n  user: ${DBMCP_TEST_UNSET}\n";

#[tokio::test]
async fn check_passes_a_valid_config_and_shows_its_warnings() {
    let home = temp_home();
    let config = write(home.path(), "dbmcp.yaml", VALID);
    let mut command = dbmcp(home.path());
    // Warnings show at any log level.
    command
        .env("DBMCP_LOG_LEVEL", "error")
        .arg("--check")
        .arg("--config-file")
        .arg(config);

    let (output, took) = run_open(command, HANDSHAKE).await;

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(String::from_utf8_lossy(&output.stdout), "the config is valid\n");
    let stderr = stderr(&output);
    assert!(
        stderr.starts_with("warning: ") && stderr.contains("DBMCP_TEST_UNSET"),
        "{stderr}"
    );
    assert!(!home.path().join("missing.db").exists(), "no database is opened");
    assert!(took < Duration::from_secs(5), "exits at once: {took:?}");
}

#[tokio::test]
async fn a_failed_check_exits_1_without_answering_a_client() {
    let home = temp_home();
    let mut command = broken_port(home.path());
    command.arg("--check");

    let (output, took) = run_open(command, HANDSHAKE).await;

    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty(), "{}", String::from_utf8_lossy(&output.stdout));
    let stderr = stderr(&output);
    assert!(
        stderr.starts_with("invalid settings:") && stderr.contains("database.port"),
        "{stderr}"
    );
    assert!(took < Duration::from_secs(5), "exits at once: {took:?}");
}

#[tokio::test]
async fn a_check_with_a_bad_flag_exits_2_without_answering_a_client() {
    let home = temp_home();
    let mut command = dbmcp(home.path());
    command.args(["--check", "--bogus"]);

    let (output, took) = run_open(command, HANDSHAKE).await;

    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty(), "{}", String::from_utf8_lossy(&output.stdout));
    assert!(took < Duration::from_secs(5), "exits at once: {took:?}");
}
