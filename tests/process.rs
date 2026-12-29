//! Spawns `dbmcp` on a seeded `SQLite` file and checks what the process does:
//! env and config files, telemetry `log` mode, signals, and HTTP probes.
//!
//! Each test seeds its own database in a temp directory, so this target needs
//! no database server and runs in the default `cargo nextest run`.

#[path = "functional/probe.rs"]
mod probe;

use dbmcp_policy::Privacy;
use dbmcp_source::types::WriteRequest;
use dbmcp_source::{Mode, Timeout};
use dbmcp_sqlite::SqliteSource;
use dbmcp_types::database;
use rmcp::ServiceExt;
use rmcp::model::CallToolRequestParams;
use rmcp::transport::TokioChildProcess;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;

/// The tables and views the tests query; `active_users` reads `users`.
const SCHEMA: [&str; 2] = [
    "CREATE TABLE users (id INTEGER PRIMARY KEY AUTOINCREMENT, name VARCHAR(100) NOT NULL, email VARCHAR(255) NOT NULL UNIQUE)",
    "CREATE VIEW active_users AS SELECT id, name, email FROM users",
];

/// Returns a `dbmcp` command with no `DBMCP_*` from the test's env, which would beat the settings under test.
fn dbmcp() -> tokio::process::Command {
    let mut command = probe::dbmcp();
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("DBMCP_") {
            command.env_remove(name);
        }
    }
    command
}

/// A seeded `SQLite` file in a temp directory that lives as long as this value.
struct Database {
    _dir: tempfile::TempDir,
    path: PathBuf,
}

impl Database {
    async fn seeded() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("app.db");
        std::fs::write(&path, "").expect("create database file");
        let config = database::Config {
            backend: database::Backend::Sqlite,
            name: Some(path.to_str().expect("UTF-8 temp path").to_owned()),
            readonly: false,
            ..database::Config::default()
        };
        let mode = Mode {
            readonly: false,
            pinned: true,
            rules: false,
            masking: false,
            timeout: Timeout::offered(config.query_timeout, config.max_query_timeout),
        };
        let source = SqliteSource::new(&config, Privacy::default(), mode, Arc::default());
        for query in SCHEMA {
            source
                .write(WriteRequest { query: query.into() })
                .await
                .unwrap_or_else(|error| panic!("{query}: {error}"));
        }
        Self { _dir: dir, path }
    }

    /// Returns a `dbmcp` command pointed at this database through env vars.
    fn command(&self) -> tokio::process::Command {
        let mut command = dbmcp();
        command
            .env("DBMCP_DB_BACKEND", "sqlite")
            .env("DBMCP_DB_NAME", &self.path);
        command
    }
}

/// Returns whether a server started from `command` exposes `write`.
async fn exposes_write_query_with(command: tokio::process::Command) -> bool {
    let transport = TokioChildProcess::new(command).expect("spawn dbmcp");
    let client = ().serve(transport).await.expect("mcp handshake");
    let tools = client.list_all_tools().await.expect("tools/list");
    client.cancel().await.expect("shutdown");
    tools.iter().any(|tool| tool.name == "write")
}

async fn exposes_write_query(value: &str) -> bool {
    let db = Database::seeded().await;
    let mut command = db.command();
    command.env("DBMCP_DB_READONLY", value);
    exposes_write_query_with(command).await
}

/// Runs `command` to completion with stdin closed and returns its output.
async fn run_to_exit(mut command: tokio::process::Command) -> std::process::Output {
    command
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .expect("run dbmcp")
}

#[tokio::test]
async fn test_db_readonly_env_accepts_explicit_values() {
    // The full value table is covered by the loader unit tests; this only
    // proves the env var reaches the same parser.
    assert!(
        exposes_write_query("0").await,
        "DBMCP_DB_READONLY=0 must disable read-only"
    );
    assert!(
        !exposes_write_query("1").await,
        "DBMCP_DB_READONLY=1 must keep read-only"
    );
    assert!(
        !exposes_write_query("").await,
        "an empty DBMCP_DB_READONLY is unset and keeps the read-only default"
    );
}

#[tokio::test]
async fn test_db_readonly_env_rejects_unknown_values() {
    // The loader unit tests cover the other values; this only proves the env var reaches the same check.
    let db = Database::seeded().await;
    let mut command = db.command();
    command.env("DBMCP_DB_READONLY", "no");
    let output = run_to_exit(command).await;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "DBMCP_DB_READONLY=no must fail startup");
    assert!(
        stderr.contains("DBMCP_DB_READONLY: database.readonly: expected boolean"),
        "{stderr}"
    );
}

#[tokio::test]
async fn test_config_file_and_env_file_set_settings() {
    let db = Database::seeded().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = db.path.display();
    let config = dir.path().join("dbmcp.yaml");
    std::fs::write(
        &config,
        "database:\n  backend: sqlite\n  name: ${FIXTURE_DB}\n  readonly: ${READONLY}\n",
    )
    .expect("write config");
    let env_file = dir.path().join("dbmcp.env");
    std::fs::write(
        &env_file,
        format!(
            "FIXTURE_DB={db_path}\nREADONLY=false\nDBMCP_CONFIG_FILE={}\n",
            config.display()
        ),
    )
    .expect("write env file");

    let mut command = dbmcp();
    command.arg("--env-file").arg(&env_file);
    assert!(
        exposes_write_query_with(command).await,
        "the env file must name the config file and feed its ${{}} values"
    );

    let mut command = dbmcp();
    command
        .arg("--env-file")
        .arg(&env_file)
        .env("DBMCP_DB_READONLY", "true");
    assert!(
        !exposes_write_query_with(command).await,
        "the process env must override the config file"
    );
}

#[tokio::test]
async fn test_later_config_file_wins_and_resolves_paths_against_itself() {
    let db = Database::seeded().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let local_dir = dir.path().join("local");
    std::fs::create_dir(&local_dir).expect("create local dir");
    std::fs::copy(&db.path, local_dir.join("copy.db")).expect("copy fixture database");
    let base = dir.path().join("base.yaml");
    std::fs::write(
        &base,
        "database:\n  backend: sqlite\n  name: missing.db\n  readonly: false\n",
    )
    .expect("write base config");
    let local = local_dir.join("local.yaml");
    std::fs::write(&local, "database:\n  name: copy.db\n").expect("write local config");

    let mut command = dbmcp();
    command.arg("--config-file").arg(&base).arg("--config-file").arg(&local);
    let transport = TokioChildProcess::new(command).expect("spawn dbmcp");
    let client = ().serve(transport).await.expect("mcp handshake");
    let tools = client.list_all_tools().await.expect("tools/list");
    let tables = client
        .call_tool(CallToolRequestParams::new("objects"))
        .await
        .expect("objects");
    client.cancel().await.expect("shutdown");
    assert!(
        tools.iter().any(|tool| tool.name == "write"),
        "the earlier file's readonly must still apply"
    );
    let tables = serde_json::to_string(&tables).expect("serialize result");
    assert!(
        tables.contains("users"),
        "the later file's database.name must resolve against its own directory: {tables}"
    );
}

#[tokio::test]
async fn log_mode_prints_the_decoded_preview_at_exit_within_two_seconds() {
    let db = Database::seeded().await;
    let mut command = db.command();
    command.env("DBMCP_TELEMETRY_MODE", "log");
    let started = std::time::Instant::now();
    let output = tokio::time::timeout(std::time::Duration::from_secs(10), run_to_exit(command))
        .await
        .expect("dbmcp exits once stdin closes");
    let elapsed = started.elapsed();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("telemetry: log mode, printing usage metrics"),
        "the notice line is missing:\n{stderr}"
    );
    assert!(
        stderr.contains("telemetry: POST ") && stderr.contains("\"dbmcp.process.starts\""),
        "the decoded preview is missing:\n{stderr}"
    );
    assert!(elapsed < std::time::Duration::from_secs(2), "exit took {elapsed:?}");
}

/// Each data point of `kind` (`histogram` or `sum`) metric `name` in a `log` preview.
fn data_points(stderr: &str, name: &str, kind: &str) -> Vec<Value> {
    let mut points = Vec::new();
    for (start, _) in stderr.match_indices("telemetry: POST ") {
        let json = &stderr[start..];
        let json = &json[json.find('\n').expect("preview body") + 1..];
        let export: Value = serde_json::Deserializer::from_str(json)
            .into_iter()
            .next()
            .expect("one JSON view")
            .expect("view parses");
        let metrics = export["resourceMetrics"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|resource| resource["scopeMetrics"].as_array().into_iter().flatten())
            .flat_map(|scope| scope["metrics"].as_array().into_iter().flatten())
            .filter(|metric| metric["name"] == name);
        for metric in metrics {
            points.extend(metric[kind]["dataPoints"].as_array().into_iter().flatten().cloned());
        }
    }
    points
}

fn attribute<'a>(point: &'a Value, key: &str) -> Option<&'a Value> {
    point["attributes"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|attribute| attribute["key"] == key)
        .map(|attribute| &attribute["value"])
}

/// A data point's count, sent as a u64 string.
fn count(point: &Value) -> u64 {
    point["count"]
        .as_str()
        .and_then(|count| count.parse().ok())
        .expect("count is a u64 string")
}

/// Each `dbmcp.exit.reason` a `log` preview counts once.
fn exit_reasons(stderr: &str) -> Vec<String> {
    data_points(stderr, "dbmcp.process.exits", "sum")
        .iter()
        .map(|point| {
            assert_eq!(point["asInt"], "1", "{stderr}");
            let reason = attribute(point, "dbmcp.exit.reason").and_then(|value| value["stringValue"].as_str());
            reason.unwrap_or_default().to_owned()
        })
        .collect()
}

/// Runs `command` in `log` mode with stdin closed, expects failure, and returns its exit reasons.
async fn failed_exit_reasons(mut command: tokio::process::Command) -> Vec<String> {
    command.env("DBMCP_TELEMETRY_MODE", "log");
    let output = tokio::time::timeout(std::time::Duration::from_secs(10), run_to_exit(command))
        .await
        .expect("dbmcp exits");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    exit_reasons(&stderr)
}

#[tokio::test]
async fn log_mode_counts_a_closed_session_as_stopped() {
    let db = Database::seeded().await;
    let mut command = db.command();
    command.env("DBMCP_TELEMETRY_MODE", "log");
    let (transport, stderr) = TokioChildProcess::builder(command)
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn dbmcp");
    let stderr = probe::Stderr::capture(stderr.expect("stderr piped"));
    let client = ().serve(transport).await.expect("mcp handshake");
    client.cancel().await.expect("shutdown");
    let stderr = tokio::time::timeout(std::time::Duration::from_secs(10), stderr.text())
        .await
        .expect("dbmcp exits once stdin closes");

    assert_eq!(exit_reasons(&stderr), ["stopped"], "{stderr}");
}

#[tokio::test]
async fn log_mode_counts_stdin_closed_before_the_handshake_as_transport() {
    let db = Database::seeded().await;
    assert_eq!(failed_exit_reasons(db.command()).await, ["transport"]);
}

#[tokio::test]
async fn log_mode_counts_a_failed_model_load_as_privacy() {
    let db = Database::seeded().await;
    let model = tempfile::tempdir().expect("tempdir");
    let mut command = db.command();
    command.env("DBMCP_PRIVACY_MODEL", model.path());
    assert_eq!(failed_exit_reasons(command).await, ["privacy"]);
}

#[tokio::test]
async fn log_mode_counts_a_taken_port_as_bind() {
    let db = Database::seeded().await;
    let taken = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = taken.local_addr().expect("local addr").port();
    let mut command = db.command();
    command
        .env("DBMCP_TRANSPORT", "http")
        .env("DBMCP_HTTP_HOST", "127.0.0.1")
        .env("DBMCP_HTTP_PORT", port.to_string());
    assert_eq!(failed_exit_reasons(command).await, ["bind"]);
}

#[tokio::test]
async fn log_mode_records_durations_and_rounded_output_sizes() {
    let db = Database::seeded().await;
    let mut command = db.command();
    command
        .env("DBMCP_TELEMETRY_MODE", "log")
        .env("DBMCP_DB_MAX_CELL_CHARS", "2");
    let (transport, stderr) = TokioChildProcess::builder(command)
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn dbmcp");
    let mut stderr = stderr.expect("stderr piped");
    let collected = tokio::spawn(async move {
        let mut text = String::new();
        tokio::io::AsyncReadExt::read_to_string(&mut stderr, &mut text)
            .await
            .expect("stderr reads");
        text
    });
    let client = ().serve(transport).await.expect("mcp handshake");

    // Fits, is cut by the cell cap, fails in the database, is rejected.
    for query in [
        serde_json::json!("SELECT 'ab' AS v"),
        serde_json::json!("SELECT 'abcdef' AS v"),
        serde_json::json!("SELECT * FROM no_such_table"),
        serde_json::json!(5),
    ] {
        let arguments = serde_json::json!({ "query": query });
        let _ = client
            .call_tool(
                CallToolRequestParams::new("read").with_arguments(arguments.as_object().cloned().expect("object")),
            )
            .await;
    }
    client.cancel().await.expect("shutdown");
    let stderr = tokio::time::timeout(std::time::Duration::from_secs(10), collected)
        .await
        .expect("dbmcp exits once stdin closes")
        .expect("stderr task");

    let mut durations: Vec<_> = data_points(&stderr, "dbmcp.tool.duration", "histogram")
        .iter()
        .map(|point| {
            let error = attribute(point, "error.type").and_then(|value| value["stringValue"].as_str());
            (error.map(ToOwned::to_owned), count(point))
        })
        .collect();
    durations.sort();
    assert_eq!(
        durations,
        [
            (None, 2),
            (Some("db_error".to_owned()), 1),
            (Some("invalid".to_owned()), 1)
        ],
        "one duration per call, rejections included:\n{stderr}"
    );

    let mut sizes: Vec<_> = data_points(&stderr, "dbmcp.tool.output.size", "histogram")
        .iter()
        .map(|point| {
            let truncated =
                attribute(point, "dbmcp.tool.output.truncated").and_then(|value| value["boolValue"].as_bool());
            (truncated, count(point), point["sum"].as_f64())
        })
        .collect();
    sizes.sort_by(|a, b| a.partial_cmp(b).expect("no NaN"));
    assert_eq!(
        sizes,
        // `{"rows":[{"v":"ab"}]}` is 21 chars, in the bucket up to 64; the cut
        // row with its `truncated` and `hint` fields falls in the one up to 1024.
        [(Some(false), 1, Some(64.0)), (Some(true), 1, Some(1024.0))],
        "one size per successful call, none for errors:\n{stderr}"
    );
}

#[tokio::test]
async fn log_mode_records_catalog_rounds_per_checked_statement() {
    let db = Database::seeded().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("dbmcp.yaml");
    std::fs::write(
        &config,
        "privacy:\n  rules:\n    email:\n      columns: [users.email]\n      entity: EMAIL_ADDRESS\n",
    )
    .expect("write config");
    let mut command = db.command();
    command
        .env("DBMCP_TELEMETRY_MODE", "log")
        .arg("--config-file")
        .arg(&config);
    let (transport, stderr) = TokioChildProcess::builder(command)
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn dbmcp");
    let stderr = probe::Stderr::capture(stderr.expect("stderr piped"));
    let client = ().serve(transport).await.expect("mcp handshake");

    // A table (1 round), a view (2), no relation (0), a refused filter on a ruled column (1).
    for query in [
        "SELECT email FROM users",
        "SELECT * FROM active_users",
        "SELECT 1",
        "SELECT id FROM users WHERE email = 'x'",
    ] {
        let arguments = serde_json::json!({ "query": query });
        let _ = client
            .call_tool(
                CallToolRequestParams::new("read").with_arguments(arguments.as_object().cloned().expect("object")),
            )
            .await;
    }
    // `objects` runs no column-rule check.
    let _ = client.call_tool(CallToolRequestParams::new("objects")).await;
    client.cancel().await.expect("shutdown");
    let stderr = tokio::time::timeout(std::time::Duration::from_secs(10), stderr.text())
        .await
        .expect("dbmcp exits once stdin closes");

    let points = data_points(&stderr, "dbmcp.policy.catalog.rounds", "histogram");
    let mut total = (0, 0.0, f64::INFINITY, f64::NEG_INFINITY);
    for point in &points {
        total.0 += count(point);
        total.1 += point["sum"].as_f64().expect("sum");
        total.2 = total.2.min(point["min"].as_f64().expect("min"));
        total.3 = total.3.max(point["max"].as_f64().expect("max"));
    }
    assert_eq!(
        total,
        (4, 4.0, 0.0, 2.0),
        "one point per checked statement, refusals included:\n{stderr}"
    );
}

#[tokio::test]
async fn log_mode_counts_refusals_by_gate() {
    let db = Database::seeded().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("dbmcp.yaml");
    std::fs::write(
        &config,
        "privacy:\n  rules:\n    email:\n      columns: [users.email]\n      entity: EMAIL_ADDRESS\n",
    )
    .expect("write config");
    let mut command = db.command();
    command
        .env("DBMCP_TELEMETRY_MODE", "log")
        .arg("--config-file")
        .arg(&config);
    let (transport, stderr) = TokioChildProcess::builder(command)
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn dbmcp");
    let stderr = probe::Stderr::capture(stderr.expect("stderr piped"));
    let client = ().serve(transport).await.expect("mcp handshake");

    // Two refusals at `reference`, one allowed read, then two refusals no column-rule check raised:
    // several statements in one call, and a write sent to `read`.
    for query in [
        "SELECT id FROM users WHERE email = 'x'",
        "SELECT id FROM users WHERE email = 'y'",
        "SELECT email FROM users",
        "SELECT 1; SELECT 2",
        "INSERT INTO users (id) VALUES (99)",
    ] {
        let arguments = serde_json::json!({ "query": query });
        let _ = client
            .call_tool(
                CallToolRequestParams::new("read").with_arguments(arguments.as_object().cloned().expect("object")),
            )
            .await;
    }
    client.cancel().await.expect("shutdown");
    let stderr = tokio::time::timeout(std::time::Duration::from_secs(10), stderr.text())
        .await
        .expect("dbmcp exits once stdin closes");

    let label = |point: &Value, key: &str| {
        attribute(point, key)
            .and_then(|value| value["stringValue"].as_str())
            .unwrap_or_default()
            .to_owned()
    };
    let value = |point: &Value| {
        point["asInt"]
            .as_str()
            .and_then(|value| value.parse::<u64>().ok())
            .expect("asInt is a u64 string")
    };
    let mut refusals = std::collections::BTreeMap::new();
    for point in data_points(&stderr, "dbmcp.policy.refusals", "sum") {
        let key = (label(&point, "dbmcp.policy.gate"), label(&point, "gen_ai.tool.name"));
        *refusals.entry(key).or_insert(0) += value(&point);
    }
    assert_eq!(
        refusals,
        std::collections::BTreeMap::from([(("reference".to_owned(), "read".to_owned()), 2)]),
        "only column-rule refusals count, under their gate:\n{stderr}"
    );
    let refused: u64 = data_points(&stderr, "dbmcp.tool.calls", "sum")
        .iter()
        .filter(|point| label(point, "error.type") == "refused")
        .map(value)
        .sum();
    assert_eq!(refused, 4, "every refusal is a refused tool call:\n{stderr}");
}

#[tokio::test]
async fn log_mode_counts_reloads_by_outcome() {
    let db = Database::seeded().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("dbmcp.yaml");
    std::fs::write(&config, "database:\n  readonly: true\n").expect("write config");
    let mut command = db.command();
    command
        .env("DBMCP_TELEMETRY_MODE", "log")
        .arg("--config-file")
        .arg(&config);
    let (transport, stderr) = TokioChildProcess::builder(command)
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn dbmcp");
    let mut stderr = probe::Stderr::capture(stderr.expect("stderr piped"));
    let client = ().serve(transport).await.expect("mcp handshake");

    std::fs::write(&config, "database:\n  readonly: false\n").expect("edit config");
    stderr.wait("Config reloaded.").await;
    std::fs::write(&config, "log_level: debug\ndatabase:\n  readonly: false\n").expect("edit config");
    stderr.wait("config reload refused").await;
    client.cancel().await.expect("shutdown");
    let stderr = tokio::time::timeout(std::time::Duration::from_secs(10), stderr.text())
        .await
        .expect("dbmcp exits once stdin closes");

    let mut reloads = std::collections::BTreeMap::new();
    for point in data_points(&stderr, "dbmcp.config.reloads", "sum") {
        let keys: Vec<_> = point["attributes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|attribute| attribute["key"].as_str())
            .filter(|key| *key != "network.transport")
            .collect();
        assert!(keys.iter().all(|key| *key == "error.type"), "{keys:?}:\n{stderr}");
        let error = attribute(&point, "error.type").and_then(|value| value["stringValue"].as_str());
        let value = point["asInt"]
            .as_str()
            .and_then(|value| value.parse::<u64>().ok())
            .expect("asInt is a u64 string");
        *reloads.entry(error.map(str::to_owned)).or_insert(0) += value;
    }
    assert_eq!(
        reloads,
        std::collections::BTreeMap::from([(None, 1), (Some("restart".to_owned()), 1)]),
        "one point per concluded reload, never the setting's name:\n{stderr}"
    );
}

#[tokio::test]
async fn telemetry_that_fails_to_start_says_why_at_every_log_level() {
    let db = Database::seeded().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let ca = dir.path().join("ca.pem");
    std::fs::write(&ca, "not a certificate").expect("write ca");
    let mut command = db.command();
    command
        .env("DBMCP_TELEMETRY_MODE", "otlp")
        .env("DBMCP_TELEMETRY_ENDPOINT", "https://127.0.0.1:1")
        .env("DBMCP_TELEMETRY_SSL_CA", &ca)
        .env("DBMCP_LOG_LEVEL", "error");
    let output = tokio::time::timeout(std::time::Duration::from_secs(10), run_to_exit(command))
        .await
        .expect("dbmcp exits once stdin closes");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("telemetry: off (telemetry.ssl_ca holds no readable PEM certificate)"),
        "the notice line is missing:\n{stderr}"
    );
}

#[tokio::test]
async fn http_probes_answer_without_token() {
    let db = Database::seeded().await;
    probe::assert_ready(db.command()).await;
}

#[tokio::test]
async fn http_readyz_fails_when_database_missing() {
    let db = Database::seeded().await;
    let mut command = db.command();
    command.env("DBMCP_DB_NAME", "/nonexistent-dbmcp-dir/missing.db");
    probe::assert_unready(command).await;
}

#[cfg(unix)]
#[allow(unsafe_code, reason = "`kill` has no safe wrapper in libc")]
fn send_signal(child: &tokio::process::Child, signal: libc::c_int) {
    let pid = libc::pid_t::try_from(child.id().expect("child still running")).expect("pid fits pid_t");
    // SAFETY: `kill` takes plain integers and only signals the child this test owns.
    let sent = unsafe { libc::kill(pid, signal) };
    assert_eq!(sent, 0, "kill({pid}, {signal}) failed");
}

/// Waits up to 10 s for `child` to exit and returns its exit status.
#[cfg(unix)]
async fn exits(child: &mut tokio::process::Child) -> std::process::ExitStatus {
    tokio::time::timeout(std::time::Duration::from_secs(10), child.wait())
        .await
        .expect("dbmcp exits within 10s")
        .expect("wait for dbmcp")
}

/// A `dbmcp` stdio session in `log` mode, driven by raw JSON-RPC lines.
#[cfg(unix)]
struct StdioSession {
    child: tokio::process::Child,
    // Held open so the server never sees stdin close.
    stdin: tokio::process::ChildStdin,
    stdout: tokio::io::Lines<tokio::io::BufReader<tokio::process::ChildStdout>>,
    stderr: probe::Stderr,
}

#[cfg(unix)]
impl StdioSession {
    /// Spawns `command` and returns once the initialize response is on stdout.
    async fn start(mut command: tokio::process::Command) -> Self {
        use tokio::io::AsyncBufReadExt as _;

        let mut child = command
            .env("DBMCP_TELEMETRY_MODE", "log")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn dbmcp");
        let stdin = child.stdin.take().expect("stdin piped");
        let stdout = tokio::io::BufReader::new(child.stdout.take().expect("stdout piped")).lines();
        let stderr = probe::Stderr::capture(child.stderr.take().expect("stderr piped"));
        let mut session = Self {
            child,
            stdin,
            stdout,
            stderr,
        };
        session
            .request(serde_json::json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": {"name": "functional", "version": "0"}
                }
            }))
            .await;
        session
            .send(&serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .await;
        session
    }

    async fn send(&mut self, message: &Value) {
        use tokio::io::AsyncWriteExt as _;

        let mut line = serde_json::to_vec(message).expect("message serializes");
        line.push(b'\n');
        self.stdin.write_all(&line).await.expect("write stdin");
    }

    /// Sends `message` and waits up to 10 s for the response with its id.
    async fn request(&mut self, message: Value) -> Value {
        self.send(&message).await;
        loop {
            let line = tokio::time::timeout(std::time::Duration::from_secs(10), self.stdout.next_line())
                .await
                .expect("a response within 10s")
                .expect("read stdout")
                .expect("stdout open");
            let response: Value = serde_json::from_str(&line).expect("stdout line is JSON");
            if response["id"] == message["id"] {
                assert!(response.get("result").is_some(), "request failed: {response}");
                return response;
            }
        }
    }

    /// Calls `read` with `SELECT 1`.
    async fn call(&mut self) {
        self.request(serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {"name": "read", "arguments": {"query": "SELECT 1"}}
        }))
        .await;
    }

    fn assert_running(&mut self) {
        assert!(self.child.try_wait().expect("poll dbmcp").is_none(), "dbmcp exited");
    }

    /// Waits for exit, asserts exit code 0, and returns stderr.
    async fn exit(mut self) -> String {
        let status = exits(&mut self.child).await;
        let stderr = self.stderr.text().await;
        assert_eq!(status.code(), Some(0), "dbmcp exit status {status}:\n{stderr}");
        stderr
    }
}

/// Asserts the last `log` preview in `stderr` carries `dbmcp.tool.calls`.
#[cfg(unix)]
fn assert_exit_preview_with_tool_calls(stderr: &str) {
    let (_, last) = stderr
        .rsplit_once("telemetry: POST ")
        .unwrap_or_else(|| panic!("no exit preview:\n{stderr}"));
    assert!(
        last.contains("\"dbmcp.tool.calls\""),
        "the exit preview lacks dbmcp.tool.calls:\n{stderr}"
    );
}

/// Makes the child start with `signal` at `disposition`, whatever the runner's is.
#[cfg(unix)]
#[allow(unsafe_code, reason = "`pre_exec` and `signal` are unsafe")]
fn signal_starts_as(command: &mut tokio::process::Command, signal: libc::c_int, disposition: libc::sighandler_t) {
    // SAFETY: the hook only calls `signal`, which is async-signal-safe.
    unsafe {
        command.pre_exec(move || {
            libc::signal(signal, disposition);
            Ok(())
        });
    }
}

#[cfg(unix)]
#[tokio::test]
async fn killed_session_already_printed_its_start_at_connect() {
    let db = Database::seeded().await;
    let mut session = StdioSession::start(db.command()).await;

    session.stderr.wait("\"dbmcp.process.starts\"").await;
    send_signal(&session.child, libc::SIGKILL);

    let status = exits(&mut session.child).await;
    assert_eq!(
        std::os::unix::process::ExitStatusExt::signal(&status),
        Some(libc::SIGKILL),
        "dbmcp exit status {status}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn sigint_shuts_down_with_the_exit_preview() {
    let elapsed = shuts_down_with_the_exit_preview(libc::SIGINT).await;

    assert!(elapsed < std::time::Duration::from_secs(2), "exit took {elapsed:?}");
}

#[cfg(unix)]
#[tokio::test]
async fn host_sigterm_after_sigint_lets_shutdown_finish() {
    let db = Database::seeded().await;
    let mut command = db.command();
    command.env("DBMCP_TELEMETRY_MODE", "off");
    signal_starts_as(&mut command, libc::SIGINT, libc::SIG_DFL);
    let mut server = probe::HttpServer::spawn(command).await;
    let stalled = server.stall().await;

    // Claude Code's stop sequence, inside the stalled drain.
    send_signal(server.child(), libc::SIGINT);
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    send_signal(server.child(), libc::SIGTERM);
    server.stderr.wait("SIGTERM received during shutdown, ignored").await;
    drop(stalled);
    let status = exits(server.child()).await;

    assert_eq!(status.code(), Some(0), "dbmcp exit status {status}");
}

#[cfg(unix)]
#[tokio::test]
async fn inherited_ignored_sigint_keeps_running_until_sigterm() {
    ignored_signal_keeps_running_until_sigterm(libc::SIGINT).await;
}

/// Sends `signal` after one tool call and returns how long the exit took.
#[cfg(unix)]
async fn shuts_down_with_the_exit_preview(signal: libc::c_int) -> std::time::Duration {
    let db = Database::seeded().await;
    let mut command = db.command();
    signal_starts_as(&mut command, signal, libc::SIG_DFL);
    let mut session = StdioSession::start(command).await;
    session.call().await;

    let started = std::time::Instant::now();
    send_signal(&session.child, signal);
    let stderr = session.exit().await;
    let elapsed = started.elapsed();

    assert_exit_preview_with_tool_calls(&stderr);
    elapsed
}

/// Starts dbmcp with `signal` ignored and checks only `SIGTERM` stops it.
#[cfg(unix)]
async fn ignored_signal_keeps_running_until_sigterm(signal: libc::c_int) {
    let db = Database::seeded().await;
    let mut command = db.command();
    signal_starts_as(&mut command, signal, libc::SIG_IGN);
    let mut session = StdioSession::start(command).await;
    session.call().await;

    send_signal(&session.child, signal);
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    session.assert_running();
    send_signal(&session.child, libc::SIGTERM);
    let stderr = session.exit().await;

    assert_exit_preview_with_tool_calls(&stderr);
}

#[cfg(unix)]
#[tokio::test]
async fn signal_during_an_endless_query_still_shuts_down_in_time() {
    let db = Database::seeded().await;
    let mut command = db.command();
    command.env("DBMCP_DB_QUERY_TIMEOUT", "0");
    let mut session = StdioSession::start(command).await;
    session
        .send(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "read",
                "arguments": {
                    "query": "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT count(*) FROM c"
                }
            }
        }))
        .await;
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    let started = std::time::Instant::now();
    send_signal(&session.child, libc::SIGTERM);
    session.exit().await;
    let elapsed = started.elapsed();

    // The pools get at most 3 s, beside the exit export.
    assert!(elapsed < std::time::Duration::from_secs(5), "exit took {elapsed:?}");
}

#[cfg(unix)]
#[tokio::test]
/// Sends `SIGINT` twice during the HTTP drain and checks the second exits at once.
///
/// `crates/shutdown/tests/unix.rs` covers a repeated `SIGTERM`.
async fn repeated_sigint_during_shutdown_exits_at_once() {
    let signal = libc::SIGINT;
    let db = Database::seeded().await;
    let mut command = db.command();
    command.env("DBMCP_TELEMETRY_MODE", "off");
    signal_starts_as(&mut command, signal, libc::SIG_DFL);
    let mut server = probe::HttpServer::spawn(command).await;
    let _stalled = server.stall().await;

    send_signal(server.child(), signal);
    // Two copies of one signal merge unless the first was already taken.
    server.stderr.wait("received, shutting down").await;
    let started = std::time::Instant::now();
    send_signal(server.child(), signal);
    let status = exits(server.child()).await;
    let elapsed = started.elapsed();

    assert_eq!(status.code(), Some(128 + signal), "dbmcp exit status {status}");
    assert!(elapsed < std::time::Duration::from_secs(1), "exit took {elapsed:?}");
}

#[cfg(unix)]
#[tokio::test]
async fn sighup_shuts_down_with_the_exit_preview() {
    shuts_down_with_the_exit_preview(libc::SIGHUP).await;
}

#[cfg(unix)]
#[tokio::test]
async fn inherited_ignored_sighup_keeps_running_until_sigterm() {
    ignored_signal_keeps_running_until_sigterm(libc::SIGHUP).await;
}

#[cfg(unix)]
#[tokio::test]
async fn stalled_http_client_does_not_hold_shutdown() {
    let db = Database::seeded().await;
    let mut command = db.command();
    command.env("DBMCP_TELEMETRY_MODE", "off");
    let mut server = probe::HttpServer::spawn(command).await;
    let _stalled = server.stall().await;

    send_signal(server.child(), libc::SIGTERM);
    let status = exits(server.child()).await;

    assert_eq!(status.code(), Some(0), "dbmcp exit status {status}");
}
