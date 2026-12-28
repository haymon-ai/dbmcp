//! Spawns `dbmcp` with a `sources:` config and checks each source stays its own.
//!
//! SQLite files and a closed PostgreSQL port: no database needed.

#[path = "functional/probe.rs"]
mod probe;

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use rmcp::model::{CallToolRequestParams, CallToolResult};
use rmcp::service::{RoleClient, RunningService, ServiceExt as _};
use rmcp::transport::TokioChildProcess;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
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

async fn connect(config: &Path) -> RunningService<RoleClient, ()> {
    let transport = TokioChildProcess::new(command(config)).expect("spawn dbmcp");
    ().serve(transport).await.expect("mcp handshake")
}

async fn call(client: &RunningService<RoleClient, ()>, tool: &str, query: &str) -> CallToolResult {
    let arguments = json!({ "query": query });
    client
        .call_tool(
            CallToolRequestParams::new(tool.to_owned()).with_arguments(arguments.as_object().cloned().expect("object")),
        )
        .await
        .unwrap_or_else(|error| panic!("{tool}: {error}"))
}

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
        write!(entries, "  {id}:\n    database:\n      name: {file}\n").expect("write to a String");
    }
    let seeding = dir.join("seed");
    std::fs::create_dir_all(&seeding).expect("seed dir");
    let config = config(
        &seeding,
        &format!("database:\n  backend: sqlite\n  readonly: false\nprivacy:\n  mode: none\nsources:\n{entries}"),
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
            "database:\n  backend: sqlite\nsources:\n  sales:\n    database:\n      name: {sales}\n  hr:\n    database:\n      name: {hr}\n"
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
            "database:\n  backend: sqlite\n  readonly: false\nsources:\n\
             \x20 sales:\n    database:\n      name: {}\n    privacy:\n      key: {KEY_SALES}\n      rules:\n\
             \x20       emails:\n          columns: [\"users.*\"]\n          entity: EMAIL_ADDRESS\n\
             \x20 hr:\n    database:\n      name: {}\n    privacy:\n      key: {KEY_HR}\n\
             \x20 ops:\n    database:\n      name: {}\n    privacy:\n      mode: none\n",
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
async fn a_broken_source_leaves_the_others_serving() {
    let dir = tempfile::tempdir().expect("tempdir");
    let local = database(dir.path(), "local.db");
    let config = config(
        dir.path(),
        &format!(
            "sources:\n  local:\n    database:\n      backend: sqlite\n      name: {local}\n  hr:\n    database:\n      port: abc\n"
        ),
    );

    probe::assert_ready(command(&config)).await;

    let client = connect(&config).await;
    let tools = client.list_all_tools().await.expect("tools/list");
    assert!(tools.iter().all(|tool| tool.name.starts_with("local_")), "{tools:?}");
    assert_eq!(
        rows(&client, "local_read", "SELECT 1 AS one").await,
        [json!({ "one": 1 })]
    );
    client.cancel().await.expect("shutdown");

    let mut check = command(&config);
    let output = check.arg("--check").output().await.expect("run dbmcp");
    assert_eq!(output.status.code(), Some(1), "a check is strict");
}

#[tokio::test]
async fn a_model_only_a_broken_source_may_need_does_not_stop_the_others() {
    let dir = tempfile::tempdir().expect("tempdir");
    let local = database(dir.path(), "local.db");
    let model = database(dir.path(), "no-model");
    let yaml = |mode| {
        format!(
            "privacy:\n  mode: {mode}\n  model: {model}\nsources:\n  local:\n    database:\n      backend: sqlite\n      name: {local}\n  hr:\n    database:\n      port: abc\n"
        )
    };

    probe::assert_ready(command(&config(dir.path(), &yaml("rules")))).await;

    let mut needed = command(&config(dir.path(), &yaml("full")));
    let output = needed
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .expect("run dbmcp");
    assert_eq!(output.status.code(), Some(1), "a served source needs it");
}

#[tokio::test]
async fn one_source_down_keeps_readiness() {
    let dir = tempfile::tempdir().expect("tempdir");
    let local = database(dir.path(), "local.db");
    let config = config(
        dir.path(),
        &format!(
            "sources:\n  local:\n    database:\n      backend: sqlite\n      name: {local}\n  pg:\n    database:\n      backend: postgres\n"
        ),
    );
    // The root template points `pg` at a closed port.
    let down = || probe::unreachable(command(&config));

    probe::assert_ready(down()).await;

    let transport = TokioChildProcess::new(down()).expect("spawn dbmcp");
    let client = ().serve(transport).await.expect("mcp handshake");
    assert_eq!(
        rows(&client, "local_read", "SELECT 1 AS one").await,
        [json!({ "one": 1 })]
    );
    let failed = call(&client, "pg_read", "SELECT 1").await;
    assert_eq!(failed.is_error, Some(true), "pg is down");
    assert!(
        !text(&failed).contains("local"),
        "the error names no other source: {}",
        text(&failed)
    );
    client.cancel().await.expect("shutdown");
}

#[tokio::test]
async fn every_source_down_fails_readiness() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = config(
        dir.path(),
        "sources:\n  pg:\n    database:\n      backend: postgres\n  crm:\n    database:\n      backend: postgres\n",
    );

    // The root template points both sources at a closed port.
    probe::assert_unready(probe::unreachable(command(&config))).await;
}

fn redirected(dir: &Path, host: &str, port: u16) -> Command {
    let config = config(
        dir,
        &format!("database:\n  backend: postgres\n  host: {host}\n  port: {port}\n  connection_timeout: 5\n"),
    );
    let mut command = command(&config);
    command.env("PGHOSTADDR", "127.0.0.9");
    command
}

#[tokio::test]
async fn pghostaddr_does_not_redirect_a_postgres_source() {
    let dir = tempfile::tempdir().expect("tempdir");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("local address").port();
    let transport = TokioChildProcess::new(redirected(dir.path(), "127.0.0.1", port)).expect("spawn dbmcp");
    let client = ().serve(transport).await.expect("mcp handshake");

    tokio::select! {
        accepted = listener.accept() => drop(accepted.expect("a connection")),
        result = call(&client, "read", "SELECT 1") => panic!("connected elsewhere: {}", text(&result)),
    }
    client.cancel().await.expect("shutdown");
}

#[tokio::test]
async fn pghostaddr_does_not_bypass_the_ssh_tunnel() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bastion = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let mut command = redirected(dir.path(), "db.invalid", 5432);
    command
        .env("DBMCP_SSH_HOST", "127.0.0.1")
        .env(
            "DBMCP_SSH_PORT",
            bastion.local_addr().expect("local address").port().to_string(),
        )
        .env("DBMCP_SSH_USER", "ops")
        .env("DBMCP_SSH_PASSWORD", "secret")
        .env("DBMCP_SSH_STRICT_HOST_KEY_CHECKING", "no");
    let transport = TokioChildProcess::new(command).expect("spawn dbmcp");
    let client = ().serve(transport).await.expect("mcp handshake");

    // The tunnel opens its SSH session on the first database connection.
    tokio::select! {
        accepted = bastion.accept() => drop(accepted.expect("a connection")),
        result = call(&client, "read", "SELECT 1") => panic!("bypassed the tunnel: {}", text(&result)),
    }
    client.cancel().await.expect("shutdown");
}

#[tokio::test]
async fn pghostaddr_refuses_a_postgres_host_name() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = redirected(dir.path(), "db.invalid", 5432)
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .expect("run dbmcp");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("configuration validation failed:"), "{stderr}");
    assert!(stderr.contains("PGHOSTADDR"), "{stderr}");
}

#[tokio::test]
async fn pgpassword_is_not_sent_for_an_unset_password() {
    let dir = tempfile::tempdir().expect("tempdir");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("local address").port();
    let mut command = redirected(dir.path(), "127.0.0.1", port);
    command
        .env("PGPASSWORD", "for-another-server")
        .env("PGSSLMODE", "disable");
    let transport = TokioChildProcess::new(command).expect("spawn dbmcp");
    let client = ().serve(transport).await.expect("mcp handshake");

    let password = async {
        let (mut stream, _) = listener.accept().await.expect("a connection");
        let length = stream.read_u32().await.expect("startup length");
        let mut startup = vec![0; length as usize - 4];
        stream.read_exact(&mut startup).await.expect("startup message");
        stream
            .write_all(b"R\0\0\0\x08\0\0\0\x03")
            .await
            .expect("ask for a cleartext password");
        assert_eq!(stream.read_u8().await.expect("message type"), b'p');
        let length = stream.read_u32().await.expect("password length");
        let mut password = vec![0; length as usize - 4];
        stream.read_exact(&mut password).await.expect("password");
        password
    };
    tokio::select! {
        password = password => assert_eq!(password, b"\0", "{}", String::from_utf8_lossy(&password)),
        result = call(&client, "read", "SELECT 1") => panic!("no login: {}", text(&result)),
    }
    client.cancel().await.expect("shutdown");
}
