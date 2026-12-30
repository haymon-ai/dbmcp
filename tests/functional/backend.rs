//! Spawns `dbmcp` against the job database of a networked backend.

use tokio::process::Command;

use crate::probe;

/// Returns a `dbmcp` command for `backend` with the test user and the `app` database.
pub fn command(backend: &str, default_user: &str) -> Command {
    let mut command = probe::dbmcp();
    command
        .env("DBMCP_DB_BACKEND", backend)
        .env(
            "DBMCP_DB_USER",
            std::env::var("DBMCP_DB_USER").unwrap_or_else(|_| default_user.into()),
        )
        .env("DBMCP_DB_NAME", "app");
    command
}

/// Asserts the job database, filled from `DBMCP_DB_*`, serves as `app` beside a `SQLite` entry `local`.
pub async fn assert_beside_sqlite(backend: &str, default_user: &str, line: &str) {
    use rmcp::ServiceExt as _;
    use rmcp::model::CallToolRequestParams;

    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("local.db");
    std::fs::write(&file, "").expect("create database file");
    let file = file.display().to_string().replace('\'', "''");
    let config = dir.path().join("dbmcp.yaml");
    std::fs::write(
        &config,
        format!("sources:\n  app: {{}}\n  local:\n    database:\n      backend: sqlite\n      name: '{file}'\n"),
    )
    .expect("write config");
    let mut command = command(backend, default_user);
    command.arg("--config-file").arg(&config);
    let transport = rmcp::transport::TokioChildProcess::new(command).expect("spawn dbmcp");
    let client = ().serve(transport).await.expect("mcp handshake");

    let instructions = client
        .peer_info()
        .and_then(|info| info.instructions.clone())
        .expect("instructions");
    assert!(instructions.contains(line), "{instructions}");
    assert!(instructions.contains("- `local`: SQLite database"), "{instructions}");
    for tool in ["app_read", "local_read"] {
        let arguments = serde_json::json!({ "query": "SELECT 1 AS one" });
        let result = client
            .call_tool(CallToolRequestParams::new(tool).with_arguments(arguments.as_object().cloned().expect("object")))
            .await
            .expect(tool);
        assert_ne!(result.is_error, Some(true), "{tool}: {result:?}");
        let rows = &result.structured_content.expect("structured content")["rows"];
        assert_eq!(rows[0]["one"], 1, "{tool}");
    }
    client.cancel().await.expect("shutdown");
}
