//! `SQLite` approval tests.
//!
//! Captures MCP tool schemas and server info as golden files using `insta`,
//! and checks tool-call results end to end through a real rmcp client.

mod common;

use dbmcp_mcp::{Mount, Server};
use dbmcp_policy::{Privacy, Process};
use dbmcp_source::{Mode, Timeout};
use dbmcp_sqlite::SqliteSource;
use dbmcp_types::{database, privacy};
use rmcp::RoleClient;
use rmcp::model::{
    CacheScope, CallToolRequestParams, CallToolResponse, CallToolResult, ErrorCode, JsonObject, ProtocolVersion,
};
use rmcp::service::{ClientLifecycleMode, Peer, ServiceError};
use serde_json::json;
use std::assert_matches;
use std::sync::Arc;

fn built_privacy(config: Option<&privacy::Config>) -> Privacy {
    let process = Process::from_configs(config).expect("process state");
    Privacy::from_config(config, &process).expect("privacy builds")
}

/// Builds the source with the mode `serve` derives from `database` and `privacy`.
fn new_source(database: &database::Config, privacy: Privacy) -> SqliteSource {
    let mode = Mode {
        readonly: database.readonly,
        pinned: database.name.is_some(),
        rules: privacy.ruled().is_some(),
        masking: privacy.masks(),
        timeout: Timeout::offered(database.query_timeout, database.max_query_timeout),
    };
    SqliteSource::new(database, privacy, mode, Arc::default())
}

/// Creates a `SQLite`-backed [`Server`] from the `DB_PATH` environment variable.
fn server(readonly: bool) -> Server {
    server_with_privacy(readonly, None)
}

/// Creates a `SQLite`-backed [`Server`] with the given PII configuration.
fn server_with_privacy(readonly: bool, privacy: Option<&privacy::Config>) -> Server {
    let config = database::Config {
        backend: database::Backend::Sqlite,
        name: Some(std::env::var("DB_PATH").expect("DB_PATH must be set")),
        readonly,
        ..database::Config::default()
    };
    common::new_server(new_source(&config, built_privacy(privacy)))
}

/// Serves two sources from `DB_PATH`: `sales` read-only without masking, `hr` read-write masking values.
fn two_sources() -> Server {
    let config = |readonly| database::Config {
        backend: database::Backend::Sqlite,
        name: Some(std::env::var("DB_PATH").expect("DB_PATH must be set")),
        readonly,
        ..database::Config::default()
    };
    let masking = privacy::Config::default();
    common::serve_mounts(vec![
        Mount::new("sales", new_source(&config(true), Privacy::default())),
        Mount::new("hr", new_source(&config(false), built_privacy(Some(&masking)))),
    ])
}

/// Calls tool `name` through the client and returns its completed result.
async fn call_tool(
    peer: &Peer<RoleClient>,
    name: &'static str,
    arguments: Option<JsonObject>,
) -> Result<CallToolResult, ServiceError> {
    let mut params = CallToolRequestParams::new(name);
    if let Some(arguments) = arguments {
        params = params.with_arguments(arguments);
    }
    match peer.call_tool_once(params).await? {
        CallToolResponse::Complete(result) => Ok(result),
        other => panic!("expected a completed tool result, got {other:?}"),
    }
}

/// Unwraps a `json!` object literal into tool arguments.
fn object(value: serde_json::Value) -> JsonObject {
    match value {
        serde_json::Value::Object(map) => map,
        other => panic!("tool arguments must be a JSON object, got {other}"),
    }
}

/// Returns the text of the first content block of `result`.
fn text(result: &CallToolResult) -> &str {
    &result.content[0].as_text().expect("text content").text
}

#[tokio::test]
async fn test_server_info_read_write() {
    common::run_with_client(server(false), |peer| async move {
        let info = peer.peer_info().expect("missing peer_info");
        insta::assert_json_snapshot!("server_info_read_write", info, {
            ".serverInfo.version" => "[version]"
        });
    })
    .await;
}

#[tokio::test]
async fn test_server_info_readonly() {
    common::run_with_client(server(true), |peer| async move {
        let info = peer.peer_info().expect("missing peer_info");
        insta::assert_json_snapshot!("server_info_readonly", info, {
            ".serverInfo.version" => "[version]"
        });
    })
    .await;
}

#[tokio::test]
async fn test_list_tools_read_write() {
    common::run_with_client(server(false), |peer| async move {
        let tools = peer.list_all_tools().await.expect("list_all_tools failed");
        insta::assert_json_snapshot!("list_tools_read_write", tools);
    })
    .await;
}

#[tokio::test]
async fn test_list_tools_readonly() {
    common::run_with_client(server(true), |peer| async move {
        let tools = peer.list_all_tools().await.expect("list_all_tools failed");
        insta::assert_json_snapshot!("list_tools_readonly", tools);
    })
    .await;
}

#[tokio::test]
async fn test_server_info_two_sources() {
    common::run_with_client(two_sources(), |peer| async move {
        let info = peer.peer_info().expect("missing peer_info");
        insta::assert_json_snapshot!("server_info_two_sources", info, {
            ".serverInfo.version" => "[version]"
        });
    })
    .await;
}

#[tokio::test]
async fn test_list_tools_two_sources() {
    common::run_with_client(two_sources(), |peer| async move {
        let tools = peer.list_all_tools().await.expect("list_all_tools failed");
        insta::assert_json_snapshot!("list_tools_two_sources", tools);
    })
    .await;
}

#[tokio::test]
async fn test_list_tools_cache_hints_are_private() {
    let lifecycle = ClientLifecycleMode::Discover {
        preferred_versions: vec![ProtocolVersion::V_2026_07_28],
    };
    common::run_with_client_lifecycle(server(true), lifecycle, |peer| async move {
        let result = peer.list_tools(None).await.expect("list_tools succeeds");
        assert_eq!(result.ttl_ms, Some(0));
        assert_eq!(result.cache_scope, Some(CacheScope::Private));
    })
    .await;
}

#[tokio::test]
async fn test_call_tool_error_is_returned_in_band() {
    common::run_with_client(server(true), |peer| async move {
        let result = call_tool(
            &peer,
            "read",
            Some(object(json!({"query": "SELECT * FROM missing_table"}))),
        )
        .await
        .expect("tool error must not be a protocol error");
        assert_eq!(result.is_error, Some(true));
        assert!(text(&result).contains("no such table"), "got: {}", text(&result));
        assert!(text(&result).contains("<untrusted-data-"), "got: {}", text(&result));
    })
    .await;
}

#[tokio::test]
async fn test_call_tool_error_is_redacted_when_pii_enabled() {
    let privacy = privacy::Config::default();
    common::run_with_client(server_with_privacy(true, Some(&privacy)), |peer| async move {
        let result = call_tool(
            &peer,
            "read",
            Some(object(json!({"query": "SELECT * FROM \"jane@doe.com\""}))),
        )
        .await
        .expect("tool error must not be a protocol error");
        assert_eq!(result.is_error, Some(true));
        assert!(!text(&result).contains("jane@doe.com"), "got: {}", text(&result));
        assert!(text(&result).contains("<EMAIL_ADDRESS_"), "got: {}", text(&result));
    })
    .await;
}

#[tokio::test]
async fn test_read_query_text_is_marked_untrusted() {
    common::run_with_client(server(true), |peer| async move {
        let result = call_tool(&peer, "read", Some(object(json!({"query": "SELECT 1 AS one"}))))
            .await
            .expect("read succeeds");
        assert_ne!(result.is_error, Some(true), "got: {}", text(&result));
        assert_eq!(result.structured_content, Some(json!({"rows": [{"one": 1}]})));

        let text = text(&result);
        let (_, rest) = text.split_once("<untrusted-data-").expect("opening tag");
        let id = rest.split_once('>').expect("tag end").0;
        assert!(
            text.contains(&format!(
                "<untrusted-data-{id}>\n{{\"rows\":[{{\"one\":1}}]}}\n</untrusted-data-{id}>"
            )),
            "got: {text}"
        );
    })
    .await;
}

#[tokio::test]
async fn test_list_tool_text_is_marked_untrusted() {
    common::run_with_client(server(true), |peer| async move {
        let result = call_tool(&peer, "objects", Some(object(json!({"kind": "view"}))))
            .await
            .expect("objects succeeds");
        let json = result
            .structured_content
            .as_ref()
            .expect("structured content")
            .to_string();

        let text = text(&result);
        let (_, rest) = text.split_once("<untrusted-data-").expect("opening tag");
        let id = rest.split_once('>').expect("tag end").0;
        assert!(
            text.contains(&format!("<untrusted-data-{id}>\n{json}\n</untrusted-data-{id}>")),
            "got: {text}"
        );
    })
    .await;
}

#[tokio::test]
async fn test_call_tool_without_arguments() {
    common::run_with_client(server(true), |peer| async move {
        let result = call_tool(&peer, "objects", None).await.expect("objects succeeds");
        assert_ne!(result.is_error, Some(true), "got: {}", text(&result));
    })
    .await;
}

#[tokio::test]
async fn test_call_unknown_tool_is_protocol_error() {
    common::run_with_client(server(true), |peer| async move {
        let result = call_tool(&peer, "noSuchTool", Some(object(json!({})))).await;
        assert!(result.is_err(), "unknown tool must be a protocol error, got {result:?}");
    })
    .await;
}

#[tokio::test]
async fn test_unadvertised_list_methods_are_method_not_found() {
    common::run_with_client(server(true), |peer| async move {
        assert_matches!(
            peer.list_resources(None).await, Err(ServiceError::McpError(e)) if e.code == ErrorCode::METHOD_NOT_FOUND,
            "resources/list must be method-not-found"
        );
        assert_matches!(
            peer.list_resource_templates(None).await, Err(ServiceError::McpError(e)) if e.code == ErrorCode::METHOD_NOT_FOUND,
            "resources/templates/list must be method-not-found"
        );
        assert_matches!(
            peer.list_prompts(None).await, Err(ServiceError::McpError(e)) if e.code == ErrorCode::METHOD_NOT_FOUND,
            "prompts/list must be method-not-found"
        );
    })
    .await;
}
