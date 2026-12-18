//! Spawns `dbmcp` with a `sources:` config and checks each source stays its own.
//!
//! Every source is a SQLite file in a temporary directory, or a PostgreSQL
//! source at a closed loopback port, so no database is needed and this
//! target runs in the default `cargo nextest run`. The files start empty
//! and are seeded through each source's own `write` tool.

#[path = "functional/probe.rs"]
mod probe;

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use rmcp::model::{CallToolRequestParams, CallToolResult};
use rmcp::service::{RoleClient, RunningService, ServiceExt as _};
use rmcp::transport::TokioChildProcess;
use serde_json::{Value, json};
use tokio::process::Command;

/// Two privacy keys of at least 32 bytes.
const KEY_SALES: &str = "sales-key-0123456789abcdef0123456789";
const KEY_HR: &str = "hr-key-0123456789abcdef0123456789abcd";

/// Returns a `dbmcp` command reading only `config`: no `DBMCP_*` from the test's env.
fn command(config: &Path) -> Command {
    let mut command = probe::dbmcp();
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("DBMCP_") {
            command.env_remove(name);
        }
    }
    command.arg("--config-file").arg(config);
    command
}

/// Writes `yaml` as the config file in `dir` and returns its path.
fn config(dir: &Path, yaml: &str) -> PathBuf {
    let path = dir.join("dbmcp.yaml");
    std::fs::write(&path, yaml).expect("write config");
    path
}

/// Creates an empty SQLite file `name` in `dir`; SQLite reads it as an empty database.
///
/// Returns the path as a single-quoted YAML scalar, so Windows backslashes stay literal.
fn database(dir: &Path, name: &str) -> String {
    let path = dir.join(name);
    std::fs::write(&path, "").expect("create database file");
    format!("'{}'", path.display().to_string().replace('\'', "''"))
}

/// Starts `dbmcp` over stdio with `config` and completes the handshake.
async fn connect(config: &Path) -> RunningService<RoleClient, ()> {
    let transport = TokioChildProcess::new(command(config)).expect("spawn dbmcp");
    ().serve(transport).await.expect("mcp handshake")
}

/// Calls `tool` with `query`.
async fn call(client: &RunningService<RoleClient, ()>, tool: &str, query: &str) -> CallToolResult {
    let arguments = json!({ "query": query });
    client
        .call_tool(
            CallToolRequestParams::new(tool.to_owned()).with_arguments(arguments.as_object().cloned().expect("object")),
        )
        .await
        .unwrap_or_else(|error| panic!("{tool}: {error}"))
}

/// Returns the result's text content.
fn text(result: &CallToolResult) -> &str {
    &result.content[0].as_text().expect("text content").text
}

/// Calls `tool` with `query` and returns its rows; the call must succeed.
async fn rows(client: &RunningService<RoleClient, ()>, tool: &str, query: &str) -> Vec<Value> {
    let result = call(client, tool, query).await;
    assert_ne!(result.is_error, Some(true), "{tool}: {}", text(&result));
    let content = result.structured_content.expect("structured content");
    content["rows"].as_array().expect("rows").clone()
}

/// Seeds each `(id, file, statements)` source through its `write` tool, with privacy off.
async fn seed(dir: &Path, sources: &[(&str, &str, &[&str])]) {
    let mut entries = String::new();
    for (id, file, _) in sources {
        write!(entries, "  {id}:\n    source:\n      database: {file}\n").expect("write to a String");
    }
    let seeding = dir.join("seed");
    std::fs::create_dir_all(&seeding).expect("seed dir");
    let config = config(
        &seeding,
        &format!("source:\n  backend: sqlite\n  readonly: false\nprivacy:\n  mode: none\nsources:\n{entries}"),
    );
    let client = connect(&config).await;
    for (id, _, statements) in sources {
        for statement in *statements {
            let result = call(&client, &format!("{id}_write"), statement).await;
            assert_ne!(result.is_error, Some(true), "{id}: {}", text(&result));
        }
    }
    client.cancel().await.expect("shutdown");
}

#[tokio::test]
async fn each_tool_reaches_its_own_source() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sales = database(dir.path(), "sales.db");
    let hr = database(dir.path(), "hr.db");
    seed(
        dir.path(),
        &[
            (
                "sales",
                &sales,
                &["CREATE TABLE t (v TEXT)", "INSERT INTO t VALUES ('sales row')"],
            ),
            (
                "hr",
                &hr,
                &["CREATE TABLE t (v TEXT)", "INSERT INTO t VALUES ('hr row')"],
            ),
        ],
    )
    .await;
    let config = config(
        dir.path(),
        &format!(
            "source:\n  backend: sqlite\nsources:\n  sales:\n    source:\n      database: {sales}\n  hr:\n    source:\n      database: {hr}\n"
        ),
    );

    let client = connect(&config).await;
    let tools: Vec<String> = client
        .list_all_tools()
        .await
        .expect("tools/list")
        .into_iter()
        .map(|tool| tool.name.into_owned())
        .collect();
    assert_eq!(
        tools,
        [
            "sales_explain",
            "sales_objects",
            "sales_read",
            "hr_explain",
            "hr_objects",
            "hr_read"
        ]
    );
    assert_eq!(
        rows(&client, "sales_read", "SELECT v FROM t").await,
        [json!({ "v": "sales row" })]
    );
    assert_eq!(
        rows(&client, "hr_read", "SELECT v FROM t").await,
        [json!({ "v": "hr row" })]
    );
    let bare = client
        .call_tool(
            CallToolRequestParams::new("read")
                .with_arguments(json!({ "query": "SELECT 1" }).as_object().cloned().expect("object")),
        )
        .await;
    assert!(bare.is_err(), "a bare tool name reaches no source: {bare:?}");
    client.cancel().await.expect("shutdown");

    probe::assert_ready(command(&config)).await;
}

#[tokio::test]
async fn privacy_stays_with_its_source() {
    let dir = tempfile::tempdir().expect("tempdir");
    let files: Vec<String> = ["sales", "hr", "ops"]
        .iter()
        .map(|id| database(dir.path(), &format!("{id}.db")))
        .collect();
    let users: &[&str] = &[
        "CREATE TABLE users (email TEXT)",
        "INSERT INTO users VALUES ('alice@example.com')",
    ];
    seed(
        dir.path(),
        &[
            ("sales", &files[0], users),
            ("hr", &files[1], users),
            ("ops", &files[2], users),
        ],
    )
    .await;
    let config = config(
        dir.path(),
        &format!(
            "source:\n  backend: sqlite\n  readonly: false\nsources:\n\
             \x20 sales:\n    source:\n      database: {}\n    privacy:\n      key: {KEY_SALES}\n      rules:\n\
             \x20       emails:\n          columns: [\"users.*\"]\n          entity: EMAIL_ADDRESS\n\
             \x20 hr:\n    source:\n      database: {}\n    privacy:\n      key: {KEY_HR}\n\
             \x20 ops:\n    source:\n      database: {}\n    privacy:\n      mode: none\n",
            files[0], files[1], files[2]
        ),
    );

    let client = connect(&config).await;
    let email = |rows: Vec<Value>| rows[0]["email"].as_str().expect("email cell").to_owned();
    let sales = email(rows(&client, "sales_read", "SELECT email FROM users").await);
    let hr = email(rows(&client, "hr_read", "SELECT email FROM users").await);
    let ops = email(rows(&client, "ops_read", "SELECT email FROM users").await);
    assert!(
        sales.starts_with("<EMAIL_ADDRESS_"),
        "sales hashes by its rule: {sales}"
    );
    assert!(hr.starts_with("<EMAIL_ADDRESS_"), "hr detects: {hr}");
    assert_ne!(sales, hr, "each source hashes with its own key");
    assert_eq!(ops, "alice@example.com", "ops masks nothing");

    let refused = call(&client, "sales_write", "INSERT INTO users VALUES ('bob@example.com')").await;
    assert_eq!(refused.is_error, Some(true), "a wildcard rule refuses writes on sales");
    let refusal = text(&refused);
    assert!(
        !refusal.contains("hr_") && !refusal.contains("ops_") && !refusal.contains("`hr`"),
        "the refusal names no sibling: {refusal}"
    );
    let written = call(&client, "hr_write", "INSERT INTO users VALUES ('bob@example.com')").await;
    assert_ne!(written.is_error, Some(true), "hr has no rules: {}", text(&written));
    client.cancel().await.expect("shutdown");
}

#[tokio::test]
async fn one_source_down_fails_readiness_only() {
    let dir = tempfile::tempdir().expect("tempdir");
    let local = database(dir.path(), "local.db");
    let config = config(
        dir.path(),
        &format!(
            "sources:\n  local:\n    source:\n      backend: sqlite\n      database: {local}\n\
             \x20 pg:\n    source:\n      backend: postgres\n      host: 127.0.0.1\n      port: {}\n      connection_timeout: 2\n",
            probe::free_port()
        ),
    );

    probe::assert_unready(command(&config)).await;

    let client = connect(&config).await;
    assert_eq!(
        rows(&client, "local_read", "SELECT 1 AS one").await,
        [json!({ "one": 1 })]
    );
    let down = call(&client, "pg_read", "SELECT 1").await;
    assert_eq!(down.is_error, Some(true), "pg is down");
    assert!(
        !text(&down).contains("local"),
        "the error names no other source: {}",
        text(&down)
    );
    client.cancel().await.expect("shutdown");
}
