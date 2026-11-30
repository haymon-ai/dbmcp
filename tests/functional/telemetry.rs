//! Exports to an HTTPS collector through `telemetry.ssl_ca`.
//!
//! Run via `./tests/run.sh --filter telemetry`, which starts the collector.

use std::collections::HashMap;
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use dbmcp_config::LoadOptions;
use dbmcp_types::Transport;
use serde_json::Value;

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} must be set (run via ./tests/run.sh)"))
}

/// The collector's exports so far: its stdout lines that parse as JSON.
fn exports(container: &str) -> Vec<Value> {
    let output = Command::new("docker")
        .args(["logs", container])
        .output()
        .expect("docker logs runs");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

/// The metric names of every resource in `export` whose `test.run` is `run`.
fn metrics_of_run(export: &Value, run: &str) -> Vec<String> {
    let resources = export["resourceMetrics"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    resources
        .iter()
        .filter(|resource| {
            resource["resource"]["attributes"].as_array().is_some_and(|attributes| {
                attributes
                    .iter()
                    .any(|attribute| attribute["key"] == "test.run" && attribute["value"]["stringValue"] == run)
            })
        })
        .flat_map(|resource| resource["scopeMetrics"].as_array().into_iter().flatten())
        .flat_map(|scope| scope["metrics"].as_array().into_iter().flatten())
        .filter_map(|metric| metric["name"].as_str().map(ToOwned::to_owned))
        .collect()
}

#[tokio::test]
async fn own_destination_reaches_an_https_collector_through_ssl_ca() {
    let endpoint = env("TELEMETRY_ENDPOINT");
    let ca = env("TELEMETRY_CA");
    let container = env("TELEMETRY_COLLECTOR");
    let run = format!(
        "run-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos()
    );
    let environment = HashMap::from(
        [
            ("DBMCP_DB_BACKEND", "sqlite".to_owned()),
            ("DBMCP_DB_NAME", "telemetry.db".to_owned()),
            ("DBMCP_TELEMETRY_ENDPOINT", endpoint),
            ("DBMCP_TELEMETRY_SSL_CA", ca),
            ("DBMCP_TELEMETRY_RESOURCE_ATTRIBUTES", format!("test.run={run}")),
        ]
        .map(|(name, value)| (name.to_owned(), value)),
    );
    let loaded = dbmcp_config::load(&LoadOptions {
        environment,
        working_dir: std::env::current_dir().expect("working dir"),
        ..LoadOptions::default()
    })
    .expect("config loads");

    let telemetry = dbmcp_telemetry::start(
        &loaded.config.telemetry,
        loaded.config.database.backend,
        Transport::Stdio,
        || None,
    );
    assert!(
        telemetry.notice().starts_with("telemetry: sending "),
        "telemetry did not start: {}",
        telemetry.notice()
    );
    // A young process without a tool call skips its export.
    dbmcp_telemetry::tool_call(
        "read".into(),
        dbmcp_telemetry::Outcome::Ok,
        Some("functional"),
        None,
        Duration::from_millis(3),
    );
    telemetry.shutdown().await;

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let exports = exports(&container);
        if exports.iter().any(|export| {
            metrics_of_run(export, &run)
                .iter()
                .any(|name| name == "dbmcp.process.starts")
        }) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "points never reached the collector; {} exports parsed",
            exports.len()
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}
