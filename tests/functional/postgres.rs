//! Functional tests for `PostgreSQL`.
//!
//! Tests exercise the handler methods directly, which is the same code
//! path the per-tool ZSTs delegate to.
//!
//! ```bash
//! ./tests/run.sh --filter postgres
//! ```

mod probe;
mod rows;

use dbmcp_miniglob::{Segment, parse};
use dbmcp_postgres::types::{Detail, ObjectKind, ObjectsRequest};
use dbmcp_postgres::{PostgresHandler, ToolError};
use dbmcp_types::{database, privacy};
use indexmap::IndexMap;
use serde_json::Value;

/// Reads the server's `server_version_num`, for example `180001`.
async fn server_version_num() -> i64 {
    let response = handler(true, true, database::Config::DEFAULT_PAGE_SIZE)
        .read(
            "SELECT current_setting('server_version_num')::int AS v".into(),
            None,
            None,
            None,
        )
        .await
        .expect("read server_version_num");
    response.rows[0]["v"].as_i64().expect("server_version_num is a number")
}

fn base_db_config(read_only: bool) -> database::Config {
    database::Config {
        backend: database::Backend::Postgres,
        host: std::env::var("DBMCP_DB_HOST").unwrap_or_else(|_| "127.0.0.1".into()),
        port: std::env::var("DBMCP_DB_PORT")
            .ok()
            .and_then(|p| p.parse().ok())
            .unwrap_or(5432),
        user: std::env::var("DBMCP_DB_USER").unwrap_or_else(|_| "postgres".into()),
        password: std::env::var("DBMCP_DB_PASSWORD").ok().map(Into::into),
        name: Some("app".into()),
        read_only,
        ..database::Config::default()
    }
}

/// Builds a handler; a pinned one serves `app` and refuses any other database.
fn handler(read_only: bool, pinned: bool, page_size: u16) -> PostgresHandler {
    handler_with(&database::Config {
        page_size,
        name: pinned.then(|| "app".into()),
        ..base_db_config(read_only)
    })
}

fn handler_with(database: &database::Config) -> PostgresHandler {
    PostgresHandler::new(database, None).expect("handler builds")
}

/// Returns a read that runs far longer than any test timeout, tagged by `marker`.
fn slow_sql(marker: &str) -> String {
    format!("SELECT '{marker}' AS m, pg_sleep(30)::text AS slept")
}

/// Polls a second connection until no statement tagged `marker` runs.
async fn assert_statement_gone(marker: &str) {
    let observer = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let sql = format!(
        "SELECT count(*) AS n FROM pg_stat_activity \
         WHERE query LIKE '%{marker}%' AND state = 'active' AND pid <> pg_backend_pid()"
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let response = observer
            .read(sql.clone(), None, None, None)
            .await
            .expect("pg_stat_activity query");
        if response.rows[0]["n"].as_i64() == Some(0) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "statement {marker} still running after 10s"
        );
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
}

/// Reads the session `statement_timeout` in milliseconds.
async fn session_timeout(handler: &PostgresHandler) -> u64 {
    let response = handler
        .read(
            "SELECT setting FROM pg_settings WHERE name = 'statement_timeout'".into(),
            None,
            None,
            None,
        )
        .await
        .expect("statement_timeout setting");
    response.rows[0]["setting"]
        .as_str()
        .and_then(|v| v.parse().ok())
        .expect("statement_timeout is a millisecond count")
}

/// Returns a size-1 pool config with the given query timeout.
fn single_connection_config(query_timeout: u64) -> database::Config {
    database::Config {
        query_timeout,
        max_pool_size: 1,
        connection_timeout: Some(5),
        ..base_db_config(false)
    }
}

/// Builds a size-1 pool handler with the given query timeout.
fn single_connection_handler(query_timeout: u64) -> PostgresHandler {
    handler_with(&single_connection_config(query_timeout))
}

/// Asserts that `result` is a timeout and the pool serves `SELECT 1` again.
async fn assert_timed_out<T>(handler: &PostgresHandler, result: Result<T, ToolError>, marker: &str) {
    let err = result.map(|_| ()).expect_err("statement times out");
    assert!(
        err.to_string().contains("timed out"),
        "Expected timeout message, got: {err}"
    );
    assert_statement_gone(marker).await;
    handler
        .read("SELECT 1 AS one".into(), None, None, None)
        .await
        .expect("pool slot freed after timeout");
}

#[tokio::test]
async fn test_write_query_insert_and_verify() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);

    handler
        .write(
            "INSERT INTO users (name, email) VALUES ('WriteTest', 'write@test.com')".into(),
            Some("app".into()),
        )
        .await
        .unwrap();

    // Verify the row was inserted
    let rows = handler
        .read(
            "SELECT name FROM users WHERE email = 'write@test.com'".into(),
            Some("app".into()),
            None,
            None,
        )
        .await
        .unwrap();
    let arr = &rows.rows;
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["name"], "WriteTest");

    // Clean up
    handler
        .write(
            "DELETE FROM users WHERE email = 'write@test.com'".into(),
            Some("app".into()),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn test_write_query_update() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);

    handler
        .write(
            "INSERT INTO users (name, email) VALUES ('Before', 'update@test.com')".into(),
            Some("app".into()),
        )
        .await
        .unwrap();

    handler
        .write(
            "UPDATE users SET name = 'After' WHERE email = 'update@test.com'".into(),
            Some("app".into()),
        )
        .await
        .unwrap();

    let rows = handler
        .read(
            "SELECT name FROM users WHERE email = 'update@test.com'".into(),
            Some("app".into()),
            None,
            None,
        )
        .await
        .unwrap();
    let arr = &rows.rows;
    assert_eq!(arr[0]["name"], "After");

    // Clean up
    handler
        .write(
            "DELETE FROM users WHERE email = 'update@test.com'".into(),
            Some("app".into()),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn test_write_query_delete() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);

    handler
        .write(
            "INSERT INTO users (name, email) VALUES ('Deletable', 'delete@test.com')".into(),
            Some("app".into()),
        )
        .await
        .unwrap();

    handler
        .write(
            "DELETE FROM users WHERE email = 'delete@test.com'".into(),
            Some("app".into()),
        )
        .await
        .unwrap();

    let rows = handler
        .read(
            "SELECT * FROM users WHERE email = 'delete@test.com'".into(),
            Some("app".into()),
            None,
            None,
        )
        .await
        .unwrap();
    let arr = &rows.rows;
    assert!(arr.is_empty(), "Row should be deleted");
}

#[tokio::test]
async fn test_lists_databases() {
    let handler = handler(false, false, database::Config::DEFAULT_PAGE_SIZE);

    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::Database,
            ..Default::default()
        })
        .await
        .unwrap();
    let dbs = response.objects.into_brief().expect("database names");

    assert!(dbs.iter().any(|db| db == "app"), "Expected 'app' in: {dbs:?}");
}

#[tokio::test]
async fn test_lists_tables() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = handler
        .objects(ObjectsRequest {
            database: Some("app".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    let tables = response.objects.as_brief().expect("brief mode").to_vec();

    for expected in ["users", "posts", "tags", "post_tags"] {
        assert!(
            tables.iter().any(|t| t == expected),
            "Missing '{expected}' in: {tables:?}"
        );
    }
}

#[tokio::test]
async fn test_executes_sql() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = handler
        .read("SELECT * FROM users ORDER BY id".into(), Some("app".into()), None, None)
        .await
        .unwrap();
    assert_eq!(response.rows.len(), 3, "Expected 3 users, got {}", response.rows.len());
}

#[tokio::test]
async fn test_blocks_writes_in_read_only_mode() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = handler
        .read(
            "INSERT INTO users (name, email) VALUES ('Hacker', 'hack@evil.com')".into(),
            Some("app".into()),
            None,
            None,
        )
        .await;

    assert!(response.is_err(), "Expected error for write in read-only mode");
}

#[tokio::test]
async fn test_lists_tables_cross_database() {
    let handler = handler(false, false, database::Config::DEFAULT_PAGE_SIZE);

    let response = handler
        .objects(ObjectsRequest {
            database: Some("analytics".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    let tables = response.objects.as_brief().expect("brief mode").to_vec();

    assert!(
        tables.iter().any(|t| t == "events"),
        "Expected 'events' in analytics tables: {tables:?}"
    );
    assert!(
        !tables.iter().any(|t| t == "users"),
        "Should not see 'users' from default db in analytics: {tables:?}"
    );
}

#[tokio::test]
async fn test_executes_sql_cross_database() {
    let handler = handler(false, false, database::Config::DEFAULT_PAGE_SIZE);

    let response = handler
        .read(
            "SELECT * FROM events ORDER BY id".into(),
            Some("analytics".into()),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(response.rows.len(), 2, "Expected 2 events, got {}", response.rows.len());
}

#[tokio::test]
async fn test_lists_databases_includes_cross_db() {
    let handler = handler(false, false, database::Config::DEFAULT_PAGE_SIZE);

    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::Database,
            ..Default::default()
        })
        .await
        .unwrap();
    let dbs = response.objects.into_brief().expect("database names");

    assert!(
        dbs.iter().any(|db| db == "analytics"),
        "Expected 'analytics' in databases: {dbs:?}"
    );
}

#[tokio::test]
async fn test_blocks_writes_cross_database_in_read_only_mode() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = handler
        .read(
            "INSERT INTO events (name) VALUES ('hack')".into(),
            Some("analytics".into()),
            None,
            None,
        )
        .await;

    assert!(
        response.is_err(),
        "Expected error for write in read-only mode on cross-database"
    );
}

#[tokio::test]
async fn test_returns_error_for_nonexistent_database() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = handler
        .objects(ObjectsRequest {
            database: Some("nonexistent_db_xyz".into()),
            ..Default::default()
        })
        .await;

    assert!(response.is_err(), "Expected error for nonexistent database");
}

#[tokio::test]
async fn test_uses_default_pool_for_matching_database() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = handler
        .objects(ObjectsRequest {
            database: Some("app".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    let tables = response.objects.as_brief().expect("brief mode").to_vec();

    assert!(
        tables.iter().any(|t| t == "users"),
        "Expected 'users' when explicitly passing default db: {tables:?}"
    );
}

#[tokio::test]
async fn test_server_timeout_mapped_under_zero() {
    let handler = single_connection_handler(0);
    handler
        .write("SET statement_timeout = '1s'".into(), None)
        .await
        .expect("session timeout set");

    let result = handler.read(slow_sql("qt_mapped_zero"), None, None, None).await;
    assert_timed_out(&handler, result, "qt_mapped_zero").await;
}

#[tokio::test]
async fn test_session_timeout_set_from_query_timeout() {
    let handler = handler_with(&database::Config {
        query_timeout: 3,
        ..base_db_config(true)
    });
    // The time left of the 3 s query timeout when the statement starts.
    let millis = session_timeout(&handler).await;
    assert!((2900..=3000).contains(&millis), "statement_timeout {millis} ms");
}

#[tokio::test]
async fn test_read_query_timeout_sets_session_timeout() {
    let handler = handler_with(&database::Config {
        query_timeout: 3,
        max_query_timeout: 10,
        ..base_db_config(true)
    });
    let response = handler
        .read(
            "SELECT setting FROM pg_settings WHERE name = 'statement_timeout'".into(),
            None,
            None,
            Some(7),
        )
        .await
        .expect("statement_timeout setting");
    // The time left of the 7 s call timeout when the statement starts.
    let millis: u64 = response.rows[0]["setting"]
        .as_str()
        .and_then(|v| v.parse().ok())
        .expect("statement_timeout is a millisecond count");
    assert!((6900..=7000).contains(&millis), "statement_timeout {millis} ms");
}

#[tokio::test]
async fn test_read_query_timeout_above_cap_is_rejected() {
    let handler = handler_with(&database::Config {
        query_timeout: 3,
        max_query_timeout: 10,
        ..base_db_config(true)
    });
    let err = handler
        .read("SELECT 1".into(), None, None, Some(11))
        .await
        .expect_err("above the cap");
    assert_eq!(err.to_string(), "timeout 11s exceeds the maximum of 10s");
}

#[tokio::test]
async fn test_explain_query_timeout_raises_the_limit() {
    let handler = handler_with(&database::Config {
        query_timeout: 1,
        max_query_timeout: 10,
        ..base_db_config(true)
    });
    let marker = "explain_timeout_marker";
    let sql = format!("SELECT '{marker}' AS m, pg_sleep(1.2)");
    let result = handler.explain(None, sql.clone(), true, None).await;
    assert_timed_out(&handler, result, marker).await;
    handler
        .explain(None, sql, true, Some(5))
        .await
        .expect("5 s call timeout lets the analyze finish");
}

#[tokio::test]
async fn test_explain_query_timeout_above_cap_is_rejected() {
    let handler = handler_with(&database::Config {
        query_timeout: 3,
        max_query_timeout: 10,
        ..base_db_config(true)
    });
    let err = handler
        .explain(None, "SELECT 1".into(), false, Some(11))
        .await
        .expect_err("above the cap");
    assert_eq!(err.to_string(), "timeout 11s exceeds the maximum of 10s");
}

#[tokio::test]
async fn test_query_timeout_zero_leaves_server_defaults() {
    let handler = handler_with(&database::Config {
        query_timeout: 0,
        ..base_db_config(true)
    });
    assert_eq!(session_timeout(&handler).await, 0);

    let response = handler.read("SELECT 1 AS value".into(), None, None, None).await;
    assert!(response.is_ok(), "Fast query should succeed without timeout");
}

#[tokio::test]
async fn test_server_timeout_stops_slow_read() {
    let handler = single_connection_handler(1);
    let start = std::time::Instant::now();
    let result = handler.read(slow_sql("qt_server_read"), None, None, None).await;
    let elapsed = start.elapsed();
    assert!(elapsed.as_secs_f64() < 6.0, "server timeout took {elapsed:?}");
    assert_timed_out(&handler, result, "qt_server_read").await;
}

#[tokio::test]
async fn test_server_timeout_stops_slow_write() {
    let handler = single_connection_handler(1);
    let sql = format!(
        "CREATE TEMPORARY TABLE qt_server_write AS {}",
        slow_sql("qt_server_write")
    );
    let start = std::time::Instant::now();
    let result = handler.write(sql, None).await;
    let elapsed = start.elapsed();
    assert!(elapsed.as_secs_f64() < 6.0, "server timeout took {elapsed:?}");
    assert_timed_out(&handler, result, "qt_server_write").await;
}

#[tokio::test]
async fn test_explain_query_select() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = handler
        .explain(Some("app".into()), "SELECT * FROM users".into(), false, None)
        .await
        .unwrap();
    let plan = &response.rows;
    assert!(!plan.is_empty(), "Expected non-empty execution plan");
}

#[tokio::test]
async fn test_explain_query_analyze() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = handler
        .explain(Some("app".into()), "SELECT * FROM users".into(), true, None)
        .await
        .unwrap();
    let plan = &response.rows;
    assert!(!plan.is_empty(), "Expected non-empty execution plan with analyze");
}

#[tokio::test]
async fn test_explain_query_analyze_write_blocked() {
    for read_only in [true, false] {
        let response = handler(read_only, true, database::Config::DEFAULT_PAGE_SIZE)
            .explain(
                Some("app".into()),
                "INSERT INTO users (name, email) VALUES ('x', 'x@x.com')".into(),
                true,
                None,
            )
            .await;
        assert!(
            response.is_err(),
            "Expected error for EXPLAIN ANALYZE on write statement (read_only={read_only})"
        );
    }
}

#[tokio::test]
async fn test_explain_query_plain_write_allowed() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = handler
        .explain(
            Some("app".into()),
            "INSERT INTO users (name, email) VALUES ('x', 'x@x.com')".into(),
            false,
            None,
        )
        .await
        .unwrap();
    let plan = &response.rows;
    assert!(
        !plan.is_empty(),
        "Plain EXPLAIN should work for write statements even in read-only mode"
    );
}

#[tokio::test]
async fn test_explain_query_multi_statement_blocked_read_only() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = handler
        .explain(
            Some("app".into()),
            "SELECT 1; CREATE TABLE readonly_probe_explain(i int)".into(),
            false,
            None,
        )
        .await;
    let err_msg = format!(
        "{}",
        response.expect_err("Expected multi-statement EXPLAIN to be blocked")
    );
    assert!(
        err_msg.contains("single statements"),
        "Expected multi-statement error, got: {err_msg}"
    );

    let rows = handler
        .read(
            "SELECT to_regclass('readonly_probe_explain')::text AS t".into(),
            Some("app".into()),
            None,
            None,
        )
        .await
        .unwrap();
    assert!(rows.rows[0]["t"].is_null(), "Second statement must not have executed");
}

#[tokio::test]
async fn test_explain_query_invalid_query() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = handler
        .explain(Some("app".into()), "NOT VALID SQL AT ALL".into(), false, None)
        .await;
    assert!(response.is_err(), "Expected error for invalid SQL");
}

#[tokio::test]
async fn test_list_tables_empty_database_falls_back_to_default() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = handler
        .objects(ObjectsRequest {
            database: Some(String::new()),
            ..Default::default()
        })
        .await
        .expect("empty db should default to --db-name");
    let names = response.objects.as_brief().expect("brief mode");
    assert!(
        names.iter().any(|t| t == "users"),
        "expected default-database tables, got {names:?}"
    );
}

#[tokio::test]
async fn test_list_tables_omitted_database_falls_back_to_default() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = handler
        .objects(ObjectsRequest::default())
        .await
        .expect("omitted db should default to --db-name");
    let names = response.objects.as_brief().expect("brief mode");
    assert!(
        names.iter().any(|t| t == "users"),
        "expected default-database tables, got {names:?}"
    );
}

#[tokio::test]
async fn test_read_query_empty_query() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = handler.read(String::new(), Some("app".into()), None, None).await;
    assert!(response.is_err(), "Expected error for empty query");
}

#[tokio::test]
async fn test_read_query_whitespace_only_query() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = handler.read("   \t\n  ".into(), Some("app".into()), None, None).await;
    assert!(response.is_err(), "Expected error for whitespace-only query");
}

#[tokio::test]
async fn test_read_query_multi_statement_blocked() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = handler
        .read("SELECT 1; DROP TABLE users".into(), Some("app".into()), None, None)
        .await;
    assert!(response.is_err(), "Expected error for multi-statement query");
}

#[tokio::test]
async fn test_read_query_into_outfile_blocked() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = handler
        .read(
            "SELECT * FROM users INTO OUTFILE '/tmp/out'".into(),
            Some("app".into()),
            None,
            None,
        )
        .await;
    assert!(response.is_err(), "Expected error for INTO OUTFILE");
}

#[tokio::test]
async fn test_read_query_explain_analyze_write_blocked() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);
    for sql in [
        "EXPLAIN ANALYZE DELETE FROM users WHERE id < 0",
        "EXPLAIN (ANALYZE) UPDATE users SET name = name WHERE id < 0",
        "EXPLAIN ANALYZE WITH x AS (DELETE FROM users WHERE id < 0 RETURNING *) SELECT * FROM x",
        "WITH x AS (DELETE FROM users WHERE id < 0 RETURNING *) SELECT * FROM x",
    ] {
        let response = handler.read(sql.into(), Some("app".into()), None, None).await;
        let err_msg = format!(
            "{}",
            response.expect_err("Expected EXPLAIN ANALYZE write to be blocked")
        );
        assert!(
            err_msg.contains("read-only mode"),
            "Unexpected error for {sql:?}: {err_msg}"
        );
    }
}

#[tokio::test]
async fn test_read_query_explain_select_allowed() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = handler
        .read("EXPLAIN SELECT * FROM users".into(), Some("app".into()), None, None)
        .await
        .unwrap();
    assert!(!response.rows.is_empty(), "Expected a query plan");
}

#[tokio::test]
async fn test_read_query_dangerous_functions_blocked() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);
    for sql in [
        "SELECT pg_read_file('/etc/passwd')",
        "SELECT * FROM pg_ls_dir('/')",
        "SELECT lo_import('/etc/passwd')",
    ] {
        let response = handler.read(sql.into(), Some("app".into()), None, None).await;
        let err_msg = format!("{}", response.expect_err("Expected dangerous function to be blocked"));
        assert!(
            err_msg.contains("is not allowed"),
            "Unexpected error for {sql:?}: {err_msg}"
        );
    }
}

#[tokio::test]
async fn test_write_query_cross_database() {
    let handler = handler(false, false, database::Config::DEFAULT_PAGE_SIZE);

    handler
        .write(
            "INSERT INTO events (name, payload) VALUES ('cross_test', '{\"test\":true}')".into(),
            Some("analytics".into()),
        )
        .await
        .unwrap();

    let rows = handler
        .read(
            "SELECT name FROM events WHERE name = 'cross_test'".into(),
            Some("analytics".into()),
            None,
            None,
        )
        .await
        .unwrap();
    let arr = &rows.rows;
    assert!(!arr.is_empty(), "Cross-database write should persist");

    // Clean up
    handler
        .write(
            "DELETE FROM events WHERE name = 'cross_test'".into(),
            Some("analytics".into()),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn test_read_query_empty_result_set() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = handler
        .read(
            "SELECT * FROM users WHERE email = 'nobody@nowhere.com'".into(),
            Some("app".into()),
            None,
            None,
        )
        .await
        .unwrap();
    let rows = &response.rows;
    assert!(rows.is_empty(), "Expected empty result set");
}

#[tokio::test]
async fn test_read_query_aggregate() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = handler
        .read(
            "SELECT COUNT(*) AS total FROM users".into(),
            Some("app".into()),
            None,
            None,
        )
        .await
        .unwrap();
    let rows = &response.rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["total"], 3);
}

#[tokio::test]
async fn test_read_query_group_by() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = handler
        .read(
            "SELECT user_id, COUNT(*) AS post_count FROM posts GROUP BY user_id ORDER BY user_id".into(),
            Some("app".into()),
            None,
            None,
        )
        .await
        .unwrap();
    let rows = &response.rows;
    assert!(rows.len() >= 2, "Expected at least 2 groups");
}

#[tokio::test]
async fn test_explain_query_cross_database() {
    let handler = handler(false, false, database::Config::DEFAULT_PAGE_SIZE);

    let response = handler
        .explain(Some("analytics".into()), "SELECT * FROM events".into(), false, None)
        .await
        .unwrap();
    let plan = &response.rows;
    assert!(!plan.is_empty(), "EXPLAIN should work cross-database");
}

#[tokio::test]
async fn test_read_query_with_comments() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = handler
        .read(
            "/* fetch users */ SELECT * FROM users ORDER BY id".into(),
            Some("app".into()),
            None,
            None,
        )
        .await
        .unwrap();
    let rows = &response.rows;
    assert_eq!(rows.len(), 3, "Comment-prefixed SELECT should work");
}

#[tokio::test]
async fn test_read_query_subquery() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = handler
        .read(
            "SELECT * FROM users WHERE id IN (SELECT user_id FROM posts WHERE published = true)".into(),
            Some("app".into()),
            None,
            None,
        )
        .await
        .unwrap();
    let rows = &response.rows;
    assert!(!rows.is_empty(), "Subquery should return results");
}

#[tokio::test]
async fn test_read_query_with_join() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = handler
        .read(
            "SELECT p.title, u.name FROM posts p JOIN users u ON p.user_id = u.id ORDER BY p.id".into(),
            Some("app".into()),
            None,
            None,
        )
        .await
        .unwrap();
    let rows = &response.rows;
    assert_eq!(rows.len(), 5, "Should return all 5 posts with user names");
    assert!(rows[0].get("title").is_some());
    assert!(rows[0].get("name").is_some());
}

#[tokio::test]
async fn test_explain_query_analyze_select_allowed_in_read_only() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = handler
        .explain(Some("app".into()), "SELECT * FROM users".into(), true, None)
        .await
        .unwrap();
    let plan = &response.rows;
    assert!(
        !plan.is_empty(),
        "EXPLAIN ANALYZE on SELECT should succeed in read-only mode"
    );
}

#[tokio::test]
async fn test_write_query_invalid_sql() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = handler.write("NOT VALID SQL AT ALL".into(), Some("app".into())).await;
    assert!(response.is_err(), "Expected error for invalid SQL in write_query");
}

#[tokio::test]
async fn test_read_query_with_limit() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = handler
        .read(
            "SELECT * FROM users ORDER BY id LIMIT 2".into(),
            Some("app".into()),
            None,
            None,
        )
        .await
        .unwrap();
    let rows = &response.rows;
    assert_eq!(rows.len(), 2, "LIMIT 2 should return exactly 2 rows");
}

#[tokio::test]
async fn test_read_query_with_line_comment() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = handler
        .read(
            "-- get users\nSELECT * FROM users ORDER BY id".into(),
            Some("app".into()),
            None,
            None,
        )
        .await
        .unwrap();
    let rows = &response.rows;
    assert_eq!(rows.len(), 3, "Line-comment prefixed SELECT should work");
}

#[tokio::test]
async fn test_read_query_control_char_database_name_rejected() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let result = handler
        .read("SELECT 1".into(), Some("test\x01db".into()), None, None)
        .await;
    assert!(result.is_err(), "control char in database name should be rejected");
}

#[tokio::test]
async fn test_list_tables_control_char_database_rejected() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let result = handler
        .objects(ObjectsRequest {
            database: Some("test\x00db".into()),
            ..Default::default()
        })
        .await;
    assert!(result.is_err(), "control char in database name should be rejected");
}

const PG_DB: &str = "app";

async fn collect_all_paged(handler: &PostgresHandler) -> Vec<String> {
    let mut all = Vec::new();
    let mut cursor: Option<dbmcp_server::listing::Cursor> = None;
    loop {
        let response = handler
            .objects(ObjectsRequest {
                database: Some(PG_DB.into()),
                cursor: cursor.take(),
                ..Default::default()
            })
            .await
            .expect("list page");
        all.extend(response.objects.as_brief().expect("brief mode").iter().cloned());
        match response.next_cursor {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }
    all
}

#[tokio::test]
async fn test_list_tables_pagination_traverses_pages() {
    let handler_paged = handler(false, true, 2);
    let handler_full = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);

    let collected = collect_all_paged(&handler_paged).await;

    let single_page = handler_full
        .objects(ObjectsRequest {
            database: Some(PG_DB.into()),
            ..Default::default()
        })
        .await
        .expect("single page");

    let single_page_names = single_page.objects.as_brief().expect("brief mode").to_vec();
    assert_eq!(
        collected, single_page_names,
        "paged traversal must yield identical results (and ordering) to a single full page"
    );
    let unique: std::collections::HashSet<&String> = collected.iter().collect();
    assert_eq!(unique.len(), collected.len(), "no duplicates across pages");
}

#[tokio::test]
async fn test_list_tables_pagination_small_table_set_no_next_cursor() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = handler
        .objects(ObjectsRequest {
            database: Some(PG_DB.into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(
        response.next_cursor.is_none(),
        "seeded fixture below default page_size must not emit nextCursor"
    );
}

#[tokio::test]
async fn test_list_tables_pagination_boundary_page_size_equals_total() {
    let handler_full = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let total = handler_full
        .objects(ObjectsRequest {
            database: Some(PG_DB.into()),
            ..Default::default()
        })
        .await
        .expect("discover total")
        .objects
        .len();
    let page_size = u16::try_from(total).expect("seed total fits in u16");

    let handler_boundary = handler(false, true, page_size);
    let response = handler_boundary
        .objects(ObjectsRequest {
            database: Some(PG_DB.into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(
        response.objects.len(),
        total,
        "page_size equal to total must return everything on one page"
    );
    assert!(
        response.next_cursor.is_none(),
        "page_size equal to total must NOT emit nextCursor"
    );
}

#[tokio::test]
async fn test_list_tables_pagination_off_the_end_cursor_returns_empty_page() {
    use dbmcp_server::listing::Cursor;

    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = handler
        .objects(ObjectsRequest {
            database: Some(PG_DB.into()),
            cursor: Some(Cursor { offset: 10_000 }),
            ..Default::default()
        })
        .await
        .unwrap();

    assert!(
        response.objects.is_empty(),
        "off-the-end cursor must return empty tables, got {:?}",
        response.objects
    );
    assert!(response.next_cursor.is_none(), "off-the-end must not emit nextCursor");
}

#[tokio::test]
async fn test_list_tables_respects_configured_page_size() {
    let handler = handler(false, true, 2);
    let first = handler
        .objects(ObjectsRequest {
            database: Some(PG_DB.into()),
            ..Default::default()
        })
        .await
        .expect("first page");
    assert_eq!(first.objects.len(), 2, "configured page_size=2 must cap page 1");
    assert!(
        first.next_cursor.is_some(),
        "page 1 must emit nextCursor when total > page_size"
    );
}

#[tokio::test]
async fn test_list_tables_respects_configured_page_size_minimum() {
    let handler = handler(false, true, 1);
    let first = handler
        .objects(ObjectsRequest {
            database: Some(PG_DB.into()),
            ..Default::default()
        })
        .await
        .expect("first page");
    assert_eq!(first.objects.len(), 1, "page_size=1 must return one table per page");
    assert!(first.next_cursor.is_some(), "page 1 must emit nextCursor");
}

async fn collect_all_paged_databases(handler: &PostgresHandler) -> Vec<String> {
    let mut all = Vec::new();
    let mut cursor: Option<dbmcp_server::listing::Cursor> = None;
    loop {
        let request = ObjectsRequest {
            kind: ObjectKind::Database,
            cursor,
            ..Default::default()
        };
        let response = handler.objects(request).await.expect("list page");
        all.extend(response.objects.into_brief().expect("database names"));
        match response.next_cursor {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }
    all
}

#[tokio::test]
async fn test_list_databases_pagination_traverses_pages() {
    let handler_paged = handler(false, false, 1);
    let handler_full = handler(false, false, database::Config::DEFAULT_PAGE_SIZE);

    let collected = collect_all_paged_databases(&handler_paged).await;

    let single_page = handler_full
        .objects(ObjectsRequest {
            kind: ObjectKind::Database,
            ..Default::default()
        })
        .await
        .expect("single page");

    assert_eq!(
        collected,
        single_page.objects.into_brief().expect("database names"),
        "paged traversal must yield identical results (and ordering) to a single full page"
    );
    let unique: std::collections::HashSet<&String> = collected.iter().collect();
    assert_eq!(unique.len(), collected.len(), "no duplicates across pages");
}

#[tokio::test]
async fn test_list_databases_pagination_small_set_no_next_cursor() {
    let handler = handler(false, false, database::Config::DEFAULT_PAGE_SIZE);
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::Database,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(
        response.next_cursor.is_none(),
        "seeded fixture below default page_size must not emit nextCursor"
    );
}

#[tokio::test]
async fn test_list_databases_pagination_boundary_page_size_equals_total() {
    let handler_full = handler(false, false, database::Config::DEFAULT_PAGE_SIZE);
    let total = handler_full
        .objects(ObjectsRequest {
            kind: ObjectKind::Database,
            ..Default::default()
        })
        .await
        .expect("discover total")
        .objects
        .into_brief()
        .expect("database names")
        .len();
    let page_size = u16::try_from(total).expect("seed total fits in u16");

    let handler_boundary = handler(false, false, page_size);
    let response = handler_boundary
        .objects(ObjectsRequest {
            kind: ObjectKind::Database,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(
        response.objects.len(),
        total,
        "page_size equal to total must return everything on one page"
    );
    assert!(
        response.next_cursor.is_none(),
        "page_size equal to total must NOT emit nextCursor"
    );
}

#[tokio::test]
async fn test_list_databases_pagination_off_the_end_cursor_returns_empty_page() {
    use dbmcp_server::listing::Cursor;

    let handler = handler(false, false, database::Config::DEFAULT_PAGE_SIZE);
    let request = ObjectsRequest {
        kind: ObjectKind::Database,
        cursor: Some(Cursor { offset: 10_000 }),
        ..Default::default()
    };
    let response = handler.objects(request).await.unwrap();

    assert!(
        response.objects.is_empty(),
        "off-the-end cursor must return empty databases, got {:?}",
        response.objects.into_brief().expect("database names")
    );
    assert!(response.next_cursor.is_none(), "off-the-end must not emit nextCursor");
}

#[tokio::test]
async fn test_list_databases_respects_configured_page_size() {
    let handler = handler(false, false, 1);
    let first = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::Database,
            ..Default::default()
        })
        .await
        .expect("first page");
    assert_eq!(first.objects.len(), 1, "page_size=1 must return one database per page");
    assert!(
        first.next_cursor.is_some(),
        "page 1 must emit nextCursor when total > page_size"
    );
}

async fn collect_all_paged_read_query(handler: &PostgresHandler, query: &str) -> Vec<Value> {
    let mut all = Vec::new();
    let mut cursor: Option<dbmcp_server::listing::Cursor> = None;
    loop {
        let response = handler
            .read(query.into(), Some("app".into()), cursor.take(), None)
            .await
            .expect("read_query page");
        all.extend(response.rows);
        match response.next_cursor {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }
    all
}

#[tokio::test]
async fn test_read_query_pagination_traverses_pages() {
    let handler_paged = handler(false, true, 2);
    let handler_full = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let query = "SELECT id FROM users ORDER BY id";

    let collected = collect_all_paged_read_query(&handler_paged, query).await;

    let single = handler_full
        .read(query.into(), Some("app".into()), None, None)
        .await
        .expect("single page");
    assert_eq!(
        collected, single.rows,
        "paged traversal must yield identical rows (and ordering) to a single full page"
    );
    let ids: Vec<i64> = collected
        .iter()
        .map(|row| row["id"].as_i64().expect("id is integer"))
        .collect();
    assert_eq!(ids, vec![1, 2, 3], "seeded users should be ids 1..=3");
}

#[tokio::test]
async fn test_read_query_pagination_small_result_no_next_cursor() {
    let handler = handler(false, true, 2);
    let response = handler
        .read(
            "SELECT id FROM users WHERE id = 1".into(),
            Some("app".into()),
            None,
            None,
        )
        .await
        .unwrap();
    assert!(
        response.next_cursor.is_none(),
        "single-row result must not emit nextCursor"
    );
    assert_eq!(response.rows.len(), 1);
}

#[tokio::test]
async fn test_read_query_pagination_empty_result_no_next_cursor() {
    let handler = handler(false, true, 2);
    let response = handler
        .read(
            "SELECT id FROM users WHERE id = -1".into(),
            Some("app".into()),
            None,
            None,
        )
        .await
        .unwrap();
    assert!(&response.rows.is_empty());
    assert!(response.next_cursor.is_none());
}

#[tokio::test]
async fn test_read_query_pagination_preserves_inner_limit() {
    let handler = handler(false, true, 2);
    let response = handler
        .read(
            "SELECT id FROM users ORDER BY id LIMIT 1 OFFSET 1".into(),
            Some("app".into()),
            None,
            None,
        )
        .await
        .unwrap();
    let rows = &response.rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0]["id"].as_i64(),
        Some(2),
        "inner OFFSET 1 LIMIT 1 must return id=2"
    );
    assert!(response.next_cursor.is_none());
}

#[tokio::test]
async fn test_read_query_pagination_off_the_end_cursor_returns_empty() {
    use dbmcp_server::listing::Cursor;
    let handler = handler(false, true, 2);
    let response = handler
        .read(
            "SELECT id FROM users ORDER BY id".into(),
            Some("app".into()),
            Some(Cursor { offset: 10_000 }),
            None,
        )
        .await
        .unwrap();
    assert!(&response.rows.is_empty());
    assert!(response.next_cursor.is_none());
}

#[tokio::test]
async fn test_read_query_pagination_invalid_cursor_rejected_at_deserialize() {
    use serde_json::json;

    let bad_cursors = ["!!!not-base64", "bm90LWpzb24", "eyJ4IjoxfQ", "eyJvZmZzZXQiOi0xfQ"];

    for bad in bad_cursors {
        let err = serde_json::from_value::<dbmcp_server::types::ReadRequest>(json!({
            "query": "SELECT 1",
            "database": "app",
            "cursor": bad,
        }))
        .expect_err(&format!("cursor {bad:?} should be rejected at deserialize time"));
        let msg = err.to_string().to_lowercase();
        assert!(
            msg.contains("cursor") || msg.contains("base64") || msg.contains("malformed"),
            "cursor {bad:?} error is not descriptive: {err}"
        );
    }
}

#[tokio::test]
async fn test_read_query_non_select_show_server_version_single_page() {
    // SHOW is classified as NonSelect; cursor must be ignored.
    use dbmcp_server::listing::Cursor;
    let handler = handler(false, true, 2);

    let without_cursor = handler
        .read("SHOW server_version".into(), Some("app".into()), None, None)
        .await
        .expect("SHOW server_version should succeed");

    let with_cursor = handler
        .read(
            "SHOW server_version".into(),
            Some("app".into()),
            Some(Cursor { offset: 100 }),
            None,
        )
        .await
        .expect("SHOW with cursor should succeed — cursor must be ignored");

    assert!(without_cursor.next_cursor.is_none());
    assert!(with_cursor.next_cursor.is_none());
    assert_eq!(
        without_cursor.rows, with_cursor.rows,
        "cursor must be silently ignored for non-SELECT statements"
    );
}

#[tokio::test]
async fn test_read_query_non_select_explain_single_page() {
    // EXPLAIN <query> is classified as NonSelect; cursor must be ignored.
    let handler = handler(false, true, 2);

    let response = handler
        .read("EXPLAIN SELECT 1".into(), Some("app".into()), None, None)
        .await
        .expect("EXPLAIN should succeed");

    assert!(response.next_cursor.is_none(), "EXPLAIN must not paginate");
    assert!(!&response.rows.is_empty(), "EXPLAIN must return plan rows");
}

#[tokio::test]
async fn test_read_query_returns_non_null_temporal_columns() {
    // Feature 038: PG temporal columns must round-trip as RFC 3339 strings,
    // with TIMESTAMPTZ normalized to UTC and emitted with a trailing Z.
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = handler
        .read(
            r#"SELECT "date", "time", "timestamp", "timestamptz" FROM temporal WHERE id = 1"#.into(),
            Some("app".into()),
            None,
            None,
        )
        .await
        .expect("temporal SELECT should succeed");

    let arr = &response.rows;
    assert_eq!(arr.len(), 1, "temporal seeds exactly one row");
    assert_eq!(arr[0]["date"], "2026-04-20", "DATE → YYYY-MM-DD");
    assert_eq!(arr[0]["time"], "14:30:00", "TIME → HH:MM:SS");
    assert_eq!(
        arr[0]["timestamp"], "2026-04-20T14:30:00",
        "TIMESTAMP (naive) → no Z, no offset (FR-004)"
    );
    assert_eq!(
        arr[0]["timestamptz"], "2026-04-20T12:30:00Z",
        "TIMESTAMPTZ → UTC-normalized from +02:00, with Z suffix (FR-004 / Q2)"
    );
}

#[tokio::test]
async fn test_list_views_returns_seeded_views() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::View,
            database: Some("app".into()),
            ..Default::default()
        })
        .await
        .expect("list_views");

    let names = response.objects.as_brief().expect("brief mode");
    assert!(
        names.contains(&"active_users".to_string()),
        "expected seeded active_users view, got {names:?}"
    );
    assert!(
        names.contains(&"published_posts".to_string()),
        "expected seeded published_posts view, got {names:?}"
    );
}

#[tokio::test]
async fn test_list_views_excludes_base_tables() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::View,
            database: Some("app".into()),
            ..Default::default()
        })
        .await
        .expect("list_views");

    let names = response.objects.as_brief().expect("brief mode");
    for table in ["users", "posts", "tags", "post_tags", "temporal"] {
        assert!(
            !names.contains(&table.to_string()),
            "base table `{table}` must not appear in listViews, got {names:?}"
        );
    }
}

#[tokio::test]
async fn test_list_views_empty_for_view_less_database() {
    let handler = handler(true, false, database::Config::DEFAULT_PAGE_SIZE);
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::View,
            database: Some("analytics".into()),
            ..Default::default()
        })
        .await
        .expect("list_views");

    assert!(
        response.objects.as_brief().expect("brief").is_empty(),
        "analytics has no views, got {:?}",
        response.objects
    );
}

#[tokio::test]
async fn test_list_views_pagination_traverses_pages() {
    let handler_paged = handler(false, true, 1);
    let handler_full = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);

    let mut all = Vec::new();
    let mut cursor: Option<dbmcp_server::listing::Cursor> = None;
    loop {
        let response = handler_paged
            .objects(ObjectsRequest {
                kind: ObjectKind::View,
                database: Some("app".into()),
                cursor: cursor.take(),
                ..Default::default()
            })
            .await
            .expect("paged list_views");
        all.extend(response.objects.as_brief().expect("brief").iter().cloned());
        match response.next_cursor {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }

    let single = handler_full
        .objects(ObjectsRequest {
            kind: ObjectKind::View,
            database: Some("app".into()),
            cursor: cursor.take(),
            ..Default::default()
        })
        .await
        .expect("single-page list_views");

    let single_names = single.objects.as_brief().expect("brief").to_vec();
    assert_eq!(all, single_names, "paginated traversal should equal single page");
}

#[tokio::test]
async fn test_list_views_works_in_read_only_mode() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::View,
            database: Some("app".into()),
            ..Default::default()
        })
        .await
        .expect("list_views in read-only mode");

    assert!(
        !response.objects.as_brief().expect("brief").is_empty(),
        "read-only mode must still allow listViews"
    );
}

// === spec 063: search + detailed mode tests ===

async fn list_views_brief(handler: &PostgresHandler, search: Option<&str>) -> Vec<String> {
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::View,
            database: Some("app".into()),
            search: search.map(str::to_owned),
            ..Default::default()
        })
        .await
        .expect("list_views");
    response.objects.as_brief().expect("brief mode").to_vec()
}

async fn list_views_detailed(handler: &PostgresHandler, search: Option<&str>) -> IndexMap<String, Value> {
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::View,
            database: Some("app".into()),
            search: search.map(str::to_owned),
            detail: Detail::Full,
            ..Default::default()
        })
        .await
        .expect("list_views detailed");
    response.objects.as_detailed().expect("detailed mode").clone()
}

#[tokio::test]
async fn test_list_views_search_filter_returns_only_matches() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let names = list_views_brief(&handler, Some("active")).await;
    assert_eq!(
        names,
        vec!["active_orders".to_string(), "active_users".to_string()],
        "search=active must return only the two active_* views, got {names:?}"
    );
}

#[tokio::test]
async fn test_list_views_search_is_case_insensitive() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let lower = list_views_brief(&handler, Some("active")).await;
    let upper = list_views_brief(&handler, Some("ACTIVE")).await;
    assert_eq!(lower, upper, "ILIKE must be case-insensitive");
}

#[tokio::test]
async fn test_list_views_search_no_match_returns_empty() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let names = list_views_brief(&handler, Some("nonexistent_view_xyz")).await;
    assert!(names.is_empty(), "no match must return empty array, got {names:?}");
}

#[tokio::test]
async fn test_list_views_search_supports_wildcard_semantics() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    // `%` matches any sequence — `active%users` matches `active_users` only.
    let percent = list_views_brief(&handler, Some("active%users")).await;
    assert_eq!(
        percent,
        vec!["active_users".to_string()],
        "% wildcard must match active_users only"
    );
    // `_` matches a single character — `a_chived` matches `archived_orders`.
    let underscore = list_views_brief(&handler, Some("a_chived")).await;
    assert!(
        underscore.contains(&"archived_orders".to_string()),
        "_ wildcard must match archived_orders, got {underscore:?}"
    );
}

#[tokio::test]
async fn test_list_views_search_sql_meta_payloads_are_safe() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    for payload in ["'", ";", "--", "\\"] {
        let response = handler
            .objects(ObjectsRequest {
                kind: ObjectKind::View,
                database: Some("app".into()),
                search: Some(payload.into()),
                ..Default::default()
            })
            .await
            .unwrap_or_else(|e| panic!("search={payload:?} must not raise SQL error: {e:?}"));
        assert!(
            response.objects.as_brief().is_some(),
            "search={payload:?} must return brief mode"
        );
    }
}

#[tokio::test]
async fn test_list_views_search_paginates_filtered_results() {
    let paged = handler(false, true, 1);
    let full = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);

    let mut all = Vec::new();
    let mut cursor: Option<dbmcp_server::listing::Cursor> = None;
    loop {
        let response = paged
            .objects(ObjectsRequest {
                kind: ObjectKind::View,
                database: Some("app".into()),
                cursor: cursor.take(),
                search: Some("active".into()),
                ..Default::default()
            })
            .await
            .expect("paged list_views");
        all.extend(response.objects.as_brief().expect("brief").to_vec());
        match response.next_cursor {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }

    let single = full
        .objects(ObjectsRequest {
            kind: ObjectKind::View,
            database: Some("app".into()),
            cursor: cursor.take(),
            search: Some("active".into()),
            ..Default::default()
        })
        .await
        .expect("single-page list_views");
    let single_names = single.objects.as_brief().expect("brief").to_vec();
    assert_eq!(all, single_names, "paginated filter must equal single page");
}

#[tokio::test]
async fn test_list_views_search_empty_is_same_as_no_filter() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let no_filter = list_views_brief(&handler, None).await;
    let empty = list_views_brief(&handler, Some("")).await;
    let whitespace = list_views_brief(&handler, Some("   ")).await;
    assert_eq!(no_filter, empty, "empty search must be treated as no filter");
    assert_eq!(
        no_filter, whitespace,
        "whitespace-only search must be treated as no filter"
    );
}

#[tokio::test]
async fn test_list_views_excludes_materialized_views_and_system_schemas() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let all = list_views_brief(&handler, None).await;
    // Materialized views must not appear.
    assert!(
        !all.contains(&"mv_recent_orders".to_string()),
        "mv_recent_orders is a materialized view; must not appear in listViews, got {all:?}"
    );
    assert!(
        !all.contains(&"mv_user_cohort".to_string()),
        "mv_user_cohort is a materialized view; must not appear, got {all:?}"
    );
    // System-schema views must not match either.
    let sys = list_views_brief(&handler, Some("pg_indexes")).await;
    assert!(
        sys.is_empty(),
        "pg_catalog views must never appear in listViews, got {sys:?}"
    );
}

#[tokio::test]
async fn test_list_views_detailed_returns_full_metadata_for_active_users() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let map = list_views_detailed(&handler, Some("active_users")).await;
    let entry = map
        .get("active_users")
        .expect("active_users must be present under bare-name key");
    assert_eq!(entry["schema"], Value::String("public".into()));
    assert_eq!(entry["owner"], Value::String("app_user".into()));
    assert_eq!(
        entry["description"],
        Value::String("Currently-active user accounts".into())
    );
    let definition = entry["definition"].as_str().expect("definition string");
    assert!(
        definition.contains("SELECT"),
        "definition must contain SELECT, got: {definition}"
    );
    assert!(
        definition.contains("users"),
        "definition must reference users, got: {definition}"
    );
    // Bare-name key contract: no `name` field inside the value.
    assert!(
        entry.get("name").is_none(),
        "value must not repeat `name` (it is the map key), got entry: {entry}"
    );
}

#[tokio::test]
async fn test_list_views_detailed_no_comment_yields_null_description() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let map = list_views_detailed(&handler, Some("active_orders")).await;
    let entry = map.get("active_orders").expect("active_orders entry");
    assert_eq!(
        entry["description"],
        Value::Null,
        "no COMMENT ON VIEW → JSON null, not empty string. entry: {entry}"
    );
}

#[tokio::test]
async fn test_list_views_detailed_owner_reflects_alter_view_owner() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let map = list_views_detailed(&handler, Some("archived_orders")).await;
    let entry = map.get("archived_orders").expect("archived_orders entry");
    assert_eq!(
        entry["owner"],
        Value::String("reporting_role".into()),
        "owner must reflect ALTER VIEW OWNER TO reporting_role"
    );
}

#[tokio::test]
async fn test_list_views_detailed_definition_round_trip_multiline() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let map = list_views_detailed(&handler, Some("user_order_summary")).await;
    let entry = map.get("user_order_summary").expect("user_order_summary entry");
    let definition = entry["definition"].as_str().expect("definition string");
    assert!(definition.contains("WITH recent AS"), "must contain CTE: {definition}");
    assert!(
        definition.contains("LEFT JOIN recent"),
        "must contain LEFT JOIN: {definition}"
    );
    assert!(
        definition.contains('\n'),
        "multi-line definition must preserve newlines: {definition:?}"
    );
}

#[tokio::test]
async fn test_list_views_detailed_definition_round_trip_quote() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let map = list_views_detailed(&handler, Some("audit_log")).await;
    let entry = map.get("audit_log").expect("audit_log entry");
    let definition = entry["definition"].as_str().expect("definition string");
    assert!(
        definition.contains("'admin'"),
        "single-quote literal must round-trip in definition, got: {definition}"
    );
}

#[tokio::test]
async fn test_list_views_detailed_with_search_only_includes_filtered() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let map = list_views_detailed(&handler, Some("active")).await;
    let keys: Vec<&str> = map.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        vec!["active_orders", "active_users"],
        "detailed+search must include only matching views"
    );
}

#[tokio::test]
async fn test_list_views_detailed_paginates() {
    let paged = handler(false, true, 2);
    let mut all = Vec::new();
    let mut cursor: Option<dbmcp_server::listing::Cursor> = None;
    loop {
        let response = paged
            .objects(ObjectsRequest {
                kind: ObjectKind::View,
                database: Some("app".into()),
                cursor: cursor.take(),
                detail: Detail::Full,
                ..Default::default()
            })
            .await
            .expect("paged detailed list_views");
        all.extend(
            response
                .objects
                .as_detailed()
                .expect("detailed")
                .keys()
                .cloned()
                .collect::<Vec<_>>(),
        );
        match response.next_cursor {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }
    // Brief and detailed pagination must traverse the same row sequence.
    let full = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let brief = list_views_brief(&full, None).await;
    assert_eq!(all, brief, "detailed pagination must match brief order/keys");
}

#[tokio::test]
async fn test_list_views_brief_returns_bare_strings() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::View,
            database: Some("app".into()),
            ..Default::default()
        })
        .await
        .expect("list_views brief");
    let serialized = serde_json::to_value(&response).expect("serialize");
    let views = serialized.get("objects").expect("objects field");
    assert!(views.is_array(), "brief mode views must serialise as bare-string array");
    for entry in views.as_array().expect("array") {
        assert!(
            entry.is_string(),
            "brief mode objects must be raw strings, got: {entry:?}"
        );
    }
}

#[tokio::test]
async fn test_list_views_detailed_omits_value_fields() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let map = list_views_detailed(&handler, Some("active_users")).await;
    let entry = map.get("active_users").expect("active_users entry");
    let object = entry.as_object().expect("entry must be object");
    let keys: std::collections::BTreeSet<&str> = object.keys().map(String::as_str).collect();
    let expected: std::collections::BTreeSet<&str> =
        ["schema", "owner", "description", "definition"].into_iter().collect();
    assert_eq!(
        keys, expected,
        "detailed value must contain exactly the four contract fields"
    );
    for forbidden in [
        "name",
        "columns",
        "securityBarrier",
        "securityInvoker",
        "withCheckOption",
    ] {
        assert!(
            !object.contains_key(forbidden),
            "detailed value must NOT contain `{forbidden}` field, got entry: {entry}"
        );
    }
}

#[tokio::test]
async fn test_list_views_detailed_excludes_materialized_views() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let map = list_views_detailed(&handler, None).await;
    assert!(
        !map.contains_key("mv_recent_orders"),
        "materialized view must not appear in detailed listViews, got keys: {:?}",
        map.keys().collect::<Vec<_>>()
    );
    assert!(
        !map.contains_key("mv_user_cohort"),
        "materialized view must not appear in detailed listViews, got keys: {:?}",
        map.keys().collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn test_list_triggers_returns_seeded_triggers() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::Trigger,
            database: Some("app".into()),
            ..Default::default()
        })
        .await
        .expect("list_triggers");

    let names = response.objects.as_brief().expect("brief mode");
    assert!(
        names.contains(&"users_before_insert".to_string()),
        "expected seeded users_before_insert trigger, got {names:?}"
    );
    assert!(
        names.contains(&"posts_before_update".to_string()),
        "expected seeded posts_before_update trigger, got {names:?}"
    );
}

#[tokio::test]
async fn test_list_triggers_excludes_internal_triggers() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::Trigger,
            database: Some("app".into()),
            ..Default::default()
        })
        .await
        .expect("list_triggers");

    let names = response.objects.as_brief().expect("brief mode");
    // RI_ConstraintTrigger_* are the internal triggers backing FK constraints.
    for trg in names {
        assert!(
            !trg.starts_with("RI_ConstraintTrigger"),
            "internal FK trigger {trg} leaked into listTriggers output: {names:?}"
        );
    }
}

#[tokio::test]
async fn test_list_triggers_empty_for_trigger_less_database() {
    let handler = handler(true, false, database::Config::DEFAULT_PAGE_SIZE);
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::Trigger,
            database: Some("analytics".into()),
            ..Default::default()
        })
        .await
        .expect("list_triggers");

    let names = response.objects.as_brief().expect("brief mode");
    assert!(names.is_empty(), "analytics has no user triggers, got {names:?}");
}

#[tokio::test]
async fn test_list_triggers_works_in_read_only_mode() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::Trigger,
            database: Some("app".into()),
            ..Default::default()
        })
        .await
        .expect("list_triggers in read-only mode");

    assert!(
        !response.objects.is_empty(),
        "read-only mode must still allow listTriggers"
    );
}

#[tokio::test]
async fn test_list_triggers_search_filter_returns_only_matches() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::Trigger,
            database: Some("app".into()),
            search: Some("audit".into()),
            ..Default::default()
        })
        .await
        .expect("list_triggers");

    let names = response.objects.as_brief().expect("brief mode");
    assert_eq!(names, &["orders_audit_trigger".to_string()], "got {names:?}");
}

#[tokio::test]
async fn test_list_triggers_search_is_case_insensitive() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let upper = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::Trigger,
            database: Some("app".into()),
            search: Some("AUDIT".into()),
            ..Default::default()
        })
        .await
        .expect("upper");
    let lower = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::Trigger,
            database: Some("app".into()),
            search: Some("audit".into()),
            ..Default::default()
        })
        .await
        .expect("lower");
    assert_eq!(upper.objects.as_brief(), lower.objects.as_brief());
}

#[tokio::test]
async fn test_list_triggers_search_no_match_returns_empty() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::Trigger,
            database: Some("app".into()),
            search: Some("nonexistent_trigger_xyz".into()),
            ..Default::default()
        })
        .await
        .expect("list_triggers");

    assert!(response.objects.as_brief().expect("brief").is_empty());
    assert!(response.next_cursor.is_none());
}

#[tokio::test]
async fn test_list_triggers_search_supports_wildcard_semantics() {
    // Mirrors the `listTables` contract: ILIKE wildcards (`%`, `_`) are exposed
    // as pattern semantics. `%audit%` and the implicit `%term%` produce the
    // same match set.
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let plain = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::Trigger,
            database: Some("app".into()),
            search: Some("audit".into()),
            ..Default::default()
        })
        .await
        .expect("plain");
    let with_wildcard = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::Trigger,
            database: Some("app".into()),
            search: Some("%audit%".into()),
            ..Default::default()
        })
        .await
        .expect("wildcard");
    assert_eq!(plain.objects.as_brief(), with_wildcard.objects.as_brief());
}

#[tokio::test]
async fn test_list_triggers_search_sql_meta_payloads_are_safe() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    for payload in ["'", ";", "--", "\\", "%", "_"] {
        let response = handler
            .objects(ObjectsRequest {
                kind: ObjectKind::Trigger,
                database: Some("app".into()),
                search: Some(payload.into()),
                ..Default::default()
            })
            .await
            .unwrap_or_else(|e| panic!("list_triggers failed for payload {payload:?}: {e:?}"));

        assert!(
            response.objects.as_brief().is_some(),
            "payload {payload:?} returned non-brief shape"
        );
    }
}

#[tokio::test]
async fn test_list_triggers_search_paginates_filtered_results() {
    let paged = handler(false, true, 1);
    let mut all = Vec::new();
    let mut cursor = None;
    loop {
        let response = paged
            .objects(ObjectsRequest {
                kind: ObjectKind::Trigger,
                database: Some("app".into()),
                cursor: cursor.take(),
                search: Some("before".into()),
                ..Default::default()
            })
            .await
            .expect("list_triggers paginated");
        let names = response.objects.as_brief().expect("brief").to_vec();
        all.extend(names);
        cursor = response.next_cursor;
        if cursor.is_none() {
            break;
        }
    }

    let single = handler(true, true, database::Config::DEFAULT_PAGE_SIZE)
        .objects(ObjectsRequest {
            kind: ObjectKind::Trigger,
            database: Some("app".into()),
            search: Some("before".into()),
            ..Default::default()
        })
        .await
        .expect("single-page list_triggers");
    assert_eq!(
        all,
        single.objects.as_brief().expect("brief"),
        "paginated traversal should equal single-page result"
    );
}

#[tokio::test]
async fn test_list_triggers_search_empty_is_same_as_no_filter() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let no_filter = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::Trigger,
            database: Some("app".into()),
            ..Default::default()
        })
        .await
        .expect("no filter");
    let empty = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::Trigger,
            database: Some("app".into()),
            search: Some(String::new()),
            ..Default::default()
        })
        .await
        .expect("empty filter");
    let whitespace = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::Trigger,
            database: Some("app".into()),
            search: Some("   ".into()),
            ..Default::default()
        })
        .await
        .expect("whitespace");

    assert_eq!(no_filter.objects.as_brief(), empty.objects.as_brief());
    assert_eq!(no_filter.objects.as_brief(), whitespace.objects.as_brief());
}

#[tokio::test]
async fn test_list_triggers_brief_without_parameters_returns_bare_strings() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::Trigger,
            database: Some("app".into()),
            ..Default::default()
        })
        .await
        .expect("list_triggers");
    let payload = serde_json::to_value(&response).expect("serialize");
    let triggers = payload.get("objects").expect("objects field");
    assert!(triggers.is_array(), "expected array, got {triggers:?}");
    assert!(
        triggers.as_array().unwrap().iter().all(serde_json::Value::is_string),
        "expected every brief-mode entry to be a JSON string, got {triggers:?}"
    );
}

#[tokio::test]
async fn test_list_triggers_detailed_returns_full_metadata_for_orders_audit() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::Trigger,
            database: Some("app".into()),
            search: Some("orders_audit_trigger".into()),
            detail: Detail::Full,
            ..Default::default()
        })
        .await
        .expect("list_triggers");

    let map = response.objects.as_detailed().expect("detailed mode");
    let entry = map.get("orders_audit_trigger").expect("orders_audit_trigger entry");
    assert_eq!(entry["schema"], serde_json::json!("public"));
    assert_eq!(entry["table"], serde_json::json!("orders"));
    assert_eq!(entry["status"], serde_json::json!("ENABLED"));
    assert_eq!(entry["timing"], serde_json::json!("AFTER"));
    assert_eq!(entry["events"], serde_json::json!(["INSERT", "UPDATE"]));
    assert_eq!(entry["activationLevel"], serde_json::json!("ROW"));
    assert_eq!(entry["functionName"], serde_json::json!("orders_audit_fn"));
    assert!(
        entry["definition"]
            .as_str()
            .expect("definition string")
            .starts_with("CREATE TRIGGER orders_audit_trigger"),
        "definition shape: {:?}",
        entry["definition"]
    );
}

#[tokio::test]
async fn test_list_triggers_detailed_disabled_status() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::Trigger,
            database: Some("app".into()),
            search: Some("block_inventory_delete".into()),
            detail: Detail::Full,
            ..Default::default()
        })
        .await
        .expect("list_triggers");
    let map = response.objects.as_detailed().expect("detailed mode");
    let entry = map.get("block_inventory_delete").expect("entry");
    assert_eq!(entry["status"], serde_json::json!("DISABLED"));
    assert_eq!(entry["timing"], serde_json::json!("BEFORE"));
    assert_eq!(entry["events"], serde_json::json!(["DELETE"]));
    assert_eq!(entry["activationLevel"], serde_json::json!("STATEMENT"));
}

#[tokio::test]
async fn test_list_triggers_detailed_partitioned_parent() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::Trigger,
            database: Some("app".into()),
            search: Some("logs_redact_before_insert".into()),
            detail: Detail::Full,
            ..Default::default()
        })
        .await
        .expect("list_triggers");
    let map = response.objects.as_detailed().expect("detailed mode");
    let entry = map.get("logs_redact_before_insert").expect("entry");
    assert_eq!(entry["table"], serde_json::json!("logs"));
    assert_eq!(entry["timing"], serde_json::json!("BEFORE"));
    assert_eq!(entry["events"], serde_json::json!(["INSERT"]));
    assert_eq!(entry["activationLevel"], serde_json::json!("ROW"));
}

#[tokio::test]
async fn test_list_triggers_detailed_with_search_only_includes_filtered() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::Trigger,
            database: Some("app".into()),
            search: Some("audit".into()),
            detail: Detail::Full,
            ..Default::default()
        })
        .await
        .expect("list_triggers");

    let map = response.objects.as_detailed().expect("detailed");
    assert!(map.contains_key("orders_audit_trigger"));
    assert!(!map.contains_key("block_inventory_delete"));
    assert!(!map.contains_key("logs_redact_before_insert"));
}

#[tokio::test]
async fn test_list_triggers_detailed_paginates() {
    let paged = handler(false, true, 1);
    let mut all = Vec::new();
    let mut cursor = None;
    loop {
        let response = paged
            .objects(ObjectsRequest {
                kind: ObjectKind::Trigger,
                database: Some("app".into()),
                cursor: cursor.take(),
                detail: Detail::Full,
                ..Default::default()
            })
            .await
            .expect("list_triggers paginated");

        let map = response.objects.as_detailed().expect("detailed");
        assert!(map.len() <= 1, "page exceeded page_size=1: {} objects", map.len());
        all.extend(map.keys().cloned());
        cursor = response.next_cursor;
        if cursor.is_none() {
            break;
        }
    }

    let single = handler(true, true, database::Config::DEFAULT_PAGE_SIZE)
        .objects(ObjectsRequest {
            kind: ObjectKind::Trigger,
            database: Some("app".into()),
            ..Default::default()
        })
        .await
        .expect("single-page brief");
    assert_eq!(
        all,
        single.objects.as_brief().expect("brief").to_vec(),
        "paginated detailed traversal must walk every trigger in brief order"
    );
}

#[tokio::test]
async fn test_list_triggers_detailed_internal_triggers_excluded() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::Trigger,
            database: Some("app".into()),
            detail: Detail::Full,
            ..Default::default()
        })
        .await
        .expect("list_triggers");
    let map = response.objects.as_detailed().expect("detailed");
    for name in map.keys() {
        assert!(
            !name.starts_with("RI_ConstraintTrigger"),
            "internal FK trigger leaked: {name}"
        );
    }
}

#[tokio::test]
async fn test_list_functions_returns_seeded_functions() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::Function,
            database: Some("app".into()),
            ..Default::default()
        })
        .await
        .expect("list_functions");

    let names = response.objects.as_brief().expect("brief mode").to_vec();
    assert!(
        names.contains(&"calc_total".to_string()),
        "expected calc_total, got {names:?}"
    );
    assert!(
        names.contains(&"double_it".to_string()),
        "expected double_it, got {names:?}"
    );
}

#[tokio::test]
async fn test_list_functions_excludes_procedures() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::Function,
            database: Some("app".into()),
            ..Default::default()
        })
        .await
        .expect("list_functions");

    let names = response.objects.as_brief().expect("brief mode").to_vec();
    for proc_name in ["archive_user", "touch_post"] {
        assert!(
            !names.contains(&proc_name.to_string()),
            "procedure `{proc_name}` leaked into listFunctions output: {names:?}",
        );
    }
}

// -----------------------------------------------------------------------
// listFunctions search + detailed mode (spec 057)
// -----------------------------------------------------------------------

async fn list_functions_brief(handler: &PostgresHandler, search: Option<&str>) -> Vec<String> {
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::Function,
            database: Some("app".into()),
            search: search.map(str::to_string),
            ..Default::default()
        })
        .await
        .expect("list_functions");
    response.objects.as_brief().expect("brief mode").to_vec()
}

async fn list_functions_detailed(
    handler: &PostgresHandler,
    search: &str,
) -> indexmap::IndexMap<String, serde_json::Value> {
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::Function,
            database: Some("app".into()),
            search: Some(search.into()),
            detail: Detail::Full,
            ..Default::default()
        })
        .await
        .expect("list_functions detailed");
    response.objects.as_detailed().expect("detailed mode").clone()
}

#[tokio::test]
async fn test_list_functions_search_filter_returns_only_matches() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let names = list_functions_brief(&handler, Some("calc_order")).await;
    assert_eq!(
        names,
        vec![
            "calc_order_subtotal".to_string(),
            "calc_order_total".to_string(),
            "calc_order_total".to_string(),
        ],
        "expected three calc_order_* matches (overload duplication)"
    );
}

#[tokio::test]
async fn test_list_functions_search_is_case_insensitive() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let lower = list_functions_brief(&handler, Some("calc_order")).await;
    let upper = list_functions_brief(&handler, Some("CALC_ORDER")).await;
    assert_eq!(lower, upper);
}

#[tokio::test]
async fn test_list_functions_search_no_match_returns_empty() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::Function,
            database: Some("app".into()),
            search: Some("nonexistent_function_xyz".into()),
            ..Default::default()
        })
        .await
        .expect("list_functions");
    assert!(response.objects.as_brief().expect("brief").is_empty());
    assert!(response.next_cursor.is_none());
}

#[tokio::test]
async fn test_list_functions_search_supports_wildcard_semantics() {
    // `_` is the ILIKE single-char wildcard. `c_lc` matches any 4-char substring
    // starting with `c` then any char then `lc` — i.e. matches `calc` in every
    // calc_* seeded function. A literal-substring contract would match nothing
    // (no function contains the four characters `c`, `_`, `l`, `c` in order).
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let names = list_functions_brief(&handler, Some("c_lc")).await;
    assert!(
        !names.is_empty(),
        "expected `_` to be honoured as wildcard; empty result implies literal-substring mode"
    );
    assert!(
        names.iter().all(|n| n.contains("calc")),
        "all wildcard matches should contain `calc`, got {names:?}"
    );
}

#[tokio::test]
async fn test_list_functions_search_sql_meta_payloads_are_safe() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    for payload in ["'", ";", "--", "\\", "%", "_"] {
        let response = handler
            .objects(ObjectsRequest {
                kind: ObjectKind::Function,
                database: Some("app".into()),
                search: Some(payload.into()),
                ..Default::default()
            })
            .await
            .unwrap_or_else(|e| panic!("list_functions failed for payload {payload:?}: {e:?}"));
        assert!(
            response.objects.as_brief().is_some(),
            "payload {payload:?} returned non-brief shape"
        );
    }
}

#[tokio::test]
async fn test_list_functions_search_paginates_filtered_results() {
    let paged = handler(false, true, 1);
    let mut all = Vec::new();
    let mut cursor = None;
    loop {
        let response = paged
            .objects(ObjectsRequest {
                kind: ObjectKind::Function,
                database: Some("app".into()),
                cursor: cursor.take(),
                search: Some("calc_order".into()),
                ..Default::default()
            })
            .await
            .expect("list_functions paged");
        all.extend(response.objects.as_brief().expect("brief").to_vec());
        cursor = response.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    let single = list_functions_brief(
        &handler(true, true, database::Config::DEFAULT_PAGE_SIZE),
        Some("calc_order"),
    )
    .await;
    assert_eq!(all, single, "paginated traversal should equal single-page result");
}

#[tokio::test]
async fn test_list_functions_search_empty_is_same_as_no_filter() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let none_filter = list_functions_brief(&handler, None).await;
    let empty = list_functions_brief(&handler, Some("")).await;
    let whitespace = list_functions_brief(&handler, Some("   ")).await;
    assert_eq!(none_filter, empty);
    assert_eq!(none_filter, whitespace);
}

#[tokio::test]
async fn test_list_functions_excludes_aggregates_and_window_and_procedures() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    // Aggregate sum_demo (prokind='a') must not appear.
    let agg = list_functions_brief(&handler, Some("sum_demo")).await;
    assert!(agg.is_empty(), "aggregate leaked into listFunctions: {agg:?}");
    // Procedure noop_proc (prokind='p') must not appear.
    let proc_match = list_functions_brief(&handler, Some("noop_proc")).await;
    assert!(
        proc_match.is_empty(),
        "procedure leaked into listFunctions: {proc_match:?}"
    );
}

#[tokio::test]
async fn test_list_functions_detailed_returns_full_metadata_for_calc_order_subtotal() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let detailed = list_functions_detailed(&handler, "calc_order_subtotal").await;
    let key = "calc_order_subtotal(order_id integer)";
    let entry = detailed
        .get(key)
        .unwrap_or_else(|| panic!("missing key {key}; got keys {:?}", detailed.keys().collect::<Vec<_>>()));
    assert_eq!(entry["schema"], "public");
    assert_eq!(entry["name"], "calc_order_subtotal");
    assert_eq!(entry["language"], "sql");
    assert_eq!(entry["arguments"], "order_id integer");
    assert_eq!(entry["returnType"], "numeric");
    assert_eq!(entry["volatility"], "IMMUTABLE");
    assert_eq!(entry["strict"], true);
    assert_eq!(entry["security"], "INVOKER");
    assert_eq!(entry["parallelSafety"], "SAFE");
    assert_eq!(entry["owner"], "app_user");
    assert_eq!(entry["description"], "Sums line items minus discounts");
    let definition = entry["definition"].as_str().expect("definition is string");
    assert!(
        definition.contains("calc_order_subtotal"),
        "definition missing function name: {definition}"
    );
}

#[tokio::test]
async fn test_list_functions_detailed_volatile_plpgsql() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let detailed = list_functions_detailed(&handler, "audit_user_login").await;
    let entry = detailed.values().next().expect("audit_user_login entry");
    assert_eq!(entry["language"], "plpgsql");
    assert_eq!(entry["volatility"], "VOLATILE");
    assert_eq!(entry["strict"], false);
}

#[tokio::test]
async fn test_list_functions_detailed_security_definer() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let detailed = list_functions_detailed(&handler, "elevate_user").await;
    let entry = detailed.values().next().expect("elevate_user entry");
    assert_eq!(entry["security"], "DEFINER");
    assert_eq!(entry["description"], "Privileged helper - runs as definer.");
}

#[tokio::test]
async fn test_list_functions_detailed_parallel_safety_safe() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let detailed = list_functions_detailed(&handler, "ratelimit_check").await;
    let entry = detailed.values().next().expect("ratelimit_check entry");
    assert_eq!(entry["parallelSafety"], "SAFE");
    assert_eq!(entry["volatility"], "STABLE");
}

#[tokio::test]
async fn test_list_functions_detailed_no_comment_yields_null_description() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let detailed = list_functions_detailed(&handler, "tmp_helper").await;
    let entry = detailed.get("tmp_helper()").expect("no-arg key");
    assert_eq!(entry["arguments"], "");
    assert!(
        entry["description"].is_null(),
        "description should be null, got {:?}",
        entry["description"]
    );
}

#[tokio::test]
async fn test_list_functions_detailed_multi_arg_signature() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let detailed = list_functions_detailed(&handler, "multi_arg_demo").await;
    let entry = detailed.values().next().expect("multi_arg_demo entry");
    let args = entry["arguments"].as_str().expect("arguments string");
    for substring in ["a integer", "b integer", "OUT total integer", "VARIADIC tags"] {
        assert!(args.contains(substring), "arguments missing {substring:?}: {args}");
    }
}

#[tokio::test]
async fn test_list_functions_detailed_overload_disambiguation() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let detailed = list_functions_detailed(&handler, "calc_order_total").await;
    let keys: Vec<&str> = detailed.keys().map(String::as_str).collect();
    assert!(
        keys.contains(&"calc_order_total(order_id integer)"),
        "missing single-arg overload key, got {keys:?}"
    );
    assert!(
        keys.contains(&"calc_order_total(order_id integer, tax_rate numeric)"),
        "missing two-arg overload key, got {keys:?}"
    );
    assert_eq!(detailed.len(), 2, "expected exactly two overload objects, got {keys:?}");
}

#[tokio::test]
async fn test_list_functions_brief_returns_bare_strings() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::Function,
            database: Some("app".into()),
            ..Default::default()
        })
        .await
        .expect("list_functions");
    let value = serde_json::to_value(&response).expect("serialise");
    let arr = value["objects"].as_array().expect("objects is array in brief mode");
    for entry in arr {
        assert!(entry.is_string(), "expected string entry, got {entry:?}");
    }
}

#[tokio::test]
async fn test_list_functions_detailed_with_search_only_includes_filtered() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let detailed = list_functions_detailed(&handler, "calc_order").await;
    let keys: Vec<&str> = detailed.keys().map(String::as_str).collect();
    for excluded in [
        "audit_user_login",
        "elevate_user",
        "ratelimit_check",
        "tmp_helper",
        "multi_arg_demo",
    ] {
        assert!(
            !keys.iter().any(|k| k.starts_with(excluded)),
            "excluded function {excluded} leaked: {keys:?}"
        );
    }
}

#[tokio::test]
async fn test_list_functions_detailed_paginates() {
    let paged = handler(false, true, 1);
    let mut all_keys = Vec::new();
    let mut cursor = None;
    loop {
        let response = paged
            .objects(ObjectsRequest {
                kind: ObjectKind::Function,
                database: Some("app".into()),
                cursor: cursor.take(),
                search: Some("calc_order".into()),
                detail: Detail::Full,
            })
            .await
            .expect("list_functions detailed paged");
        let page = response.objects.as_detailed().expect("detailed").clone();
        assert!(page.len() <= 1, "page size 1 must not exceed 1 entry");
        all_keys.extend(page.into_keys());
        cursor = response.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(
        all_keys.len(),
        3,
        "expected 3 calc_order objects across pages, got {all_keys:?}"
    );
}

#[tokio::test]
async fn test_list_procedures_returns_seeded_procedures() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::Procedure,
            database: Some("app".into()),
            ..Default::default()
        })
        .await
        .expect("list_procedures");

    let names = response.objects.as_brief().expect("brief mode").to_vec();
    assert!(
        names.contains(&"archive_user".to_string()),
        "expected seeded archive_user procedure, got {names:?}"
    );
    assert!(
        names.contains(&"touch_post".to_string()),
        "expected seeded touch_post procedure, got {names:?}"
    );
}

#[tokio::test]
async fn test_list_procedures_excludes_functions() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::Procedure,
            database: Some("app".into()),
            ..Default::default()
        })
        .await
        .expect("list_procedures");

    let names = response.objects.as_brief().expect("brief mode").to_vec();
    for func_name in ["calc_total", "double_it"] {
        assert!(
            !names.contains(&func_name.to_string()),
            "function `{func_name}` leaked into listProcedures output: {names:?}"
        );
    }
}

// -----------------------------------------------------------------------
// listProcedures search + detailed mode (spec 061)
// -----------------------------------------------------------------------

async fn list_procedures_brief(handler: &PostgresHandler, search: Option<&str>) -> Vec<String> {
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::Procedure,
            database: Some("app".into()),
            search: search.map(str::to_string),
            ..Default::default()
        })
        .await
        .expect("list_procedures");
    response.objects.as_brief().expect("brief mode").to_vec()
}

async fn list_procedures_detailed(
    handler: &PostgresHandler,
    search: &str,
) -> indexmap::IndexMap<String, serde_json::Value> {
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::Procedure,
            database: Some("app".into()),
            search: Some(search.into()),
            detail: Detail::Full,
            ..Default::default()
        })
        .await
        .expect("list_procedures detailed");
    response.objects.as_detailed().expect("detailed mode").clone()
}

#[tokio::test]
async fn test_list_procedures_search_filter_returns_only_matches() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let names = list_procedures_brief(&handler, Some("archive_order")).await;
    assert_eq!(
        names,
        vec![
            "archive_order".to_string(),
            "archive_order_history".to_string(),
            "archive_order_history".to_string(),
        ],
        "expected three archive_order* matches (overload duplication)"
    );
}

#[tokio::test]
async fn test_list_procedures_search_is_case_insensitive() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let lower = list_procedures_brief(&handler, Some("archive_order")).await;
    let upper = list_procedures_brief(&handler, Some("ARCHIVE_ORDER")).await;
    assert_eq!(lower, upper);
}

#[tokio::test]
async fn test_list_procedures_search_no_match_returns_empty() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::Procedure,
            database: Some("app".into()),
            search: Some("nonexistent_procedure_xyz".into()),
            ..Default::default()
        })
        .await
        .expect("list_procedures");
    assert!(response.objects.as_brief().expect("brief").is_empty());
    assert!(response.next_cursor.is_none());
}

#[tokio::test]
async fn test_list_procedures_search_supports_wildcard_semantics() {
    // `_` is the ILIKE single-char wildcard. `a_chive` matches `archive` —
    // a literal-substring contract would not.
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let names = list_procedures_brief(&handler, Some("a_chive")).await;
    assert!(
        !names.is_empty(),
        "expected `_` to be honoured as wildcard; empty result implies literal-substring mode"
    );
    assert!(
        names.iter().all(|n| n.contains("archive")),
        "all wildcard matches should contain `archive`, got {names:?}"
    );
}

#[tokio::test]
async fn test_list_procedures_search_sql_meta_payloads_are_safe() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    for payload in ["'", ";", "--", "\\"] {
        let response = handler
            .objects(ObjectsRequest {
                kind: ObjectKind::Procedure,
                database: Some("app".into()),
                search: Some(payload.into()),
                ..Default::default()
            })
            .await
            .unwrap_or_else(|e| panic!("list_procedures failed for payload {payload:?}: {e:?}"));
        assert!(
            response.objects.as_brief().is_some(),
            "payload {payload:?} returned non-brief shape"
        );
    }
}

#[tokio::test]
async fn test_list_procedures_search_paginates_filtered_results() {
    let paged = handler(false, true, 1);
    let mut all = Vec::new();
    let mut cursor = None;
    loop {
        let response = paged
            .objects(ObjectsRequest {
                kind: ObjectKind::Procedure,
                database: Some("app".into()),
                cursor: cursor.take(),
                search: Some("archive_order".into()),
                ..Default::default()
            })
            .await
            .expect("list_procedures paged");
        all.extend(response.objects.as_brief().expect("brief").to_vec());
        cursor = response.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    let single = list_procedures_brief(
        &handler(true, true, database::Config::DEFAULT_PAGE_SIZE),
        Some("archive_order"),
    )
    .await;
    assert_eq!(all, single, "paginated traversal should equal single-page result");
}

#[tokio::test]
async fn test_list_procedures_search_empty_is_same_as_no_filter() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let none_filter = list_procedures_brief(&handler, None).await;
    let empty = list_procedures_brief(&handler, Some("")).await;
    let whitespace = list_procedures_brief(&handler, Some("   ")).await;
    assert_eq!(none_filter, empty);
    assert_eq!(none_filter, whitespace);
}

#[tokio::test]
async fn test_list_procedures_excludes_functions_aggregates_and_window() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    // Function calc_total (prokind='f') must not appear.
    let func = list_procedures_brief(&handler, Some("calc_total")).await;
    assert!(func.is_empty(), "function leaked into listProcedures: {func:?}");
    // Aggregate sum_demo (prokind='a') must not appear.
    let agg = list_procedures_brief(&handler, Some("sum_demo")).await;
    assert!(agg.is_empty(), "aggregate leaked into listProcedures: {agg:?}");
}

#[tokio::test]
async fn test_list_procedures_detailed_returns_full_metadata_for_archive_order() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let detailed = list_procedures_detailed(&handler, "archive_order").await;
    // `archive_order` (single-arg) should be present; the overload pair
    // `archive_order_history` also matches and shares the search prefix, so the
    // result has at least three objects — pick the single-arg `archive_order`.
    let key = detailed
        .keys()
        .find(|k| k.starts_with("archive_order(") && !k.starts_with("archive_order_history"))
        .cloned()
        .unwrap_or_else(|| {
            panic!(
                "archive_order key missing; got {:?}",
                detailed.keys().collect::<Vec<_>>()
            )
        });
    let entry = &detailed[&key];
    assert_eq!(entry["schema"], "public");
    assert_eq!(entry["name"], "archive_order");
    assert_eq!(entry["language"], "plpgsql");
    let args = entry["arguments"].as_str().expect("arguments string");
    assert!(args.contains("order_id integer"), "arguments missing param: {args}");
    assert_eq!(entry["security"], "INVOKER");
    assert_eq!(entry["owner"], "app_user");
    assert_eq!(entry["description"], "Moves an order into the archive table");
    let definition = entry["definition"].as_str().expect("definition is string");
    assert!(
        definition.contains("archive_order"),
        "definition missing procedure name: {definition}"
    );
}

#[tokio::test]
async fn test_list_procedures_detailed_security_definer() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let detailed = list_procedures_detailed(&handler, "elevate_user_proc").await;
    let entry = detailed.values().next().expect("elevate_user_proc entry");
    assert_eq!(entry["security"], "DEFINER");
    assert_eq!(entry["description"], "Privileged helper - runs as definer.");
}

#[tokio::test]
async fn test_list_procedures_detailed_no_comment_yields_null_description() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let detailed = list_procedures_detailed(&handler, "tmp_cleanup").await;
    let entry = detailed.get("tmp_cleanup()").expect("zero-arg key with empty parens");
    assert_eq!(entry["arguments"], "");
    assert!(
        entry["description"].is_null(),
        "description should be null, got {:?}",
        entry["description"]
    );
}

#[tokio::test]
async fn test_list_procedures_detailed_zero_arg_key_uniformity() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let detailed = list_procedures_detailed(&handler, "tmp_cleanup").await;
    let keys: Vec<&str> = detailed.keys().map(String::as_str).collect();
    assert!(
        keys.contains(&"tmp_cleanup()"),
        "zero-arg key MUST be `tmp_cleanup()` (with empty parens), got {keys:?}"
    );
    assert!(
        !keys.contains(&"tmp_cleanup"),
        "zero-arg key MUST NOT be bare `tmp_cleanup`; got {keys:?}"
    );
}

#[tokio::test]
async fn test_list_procedures_detailed_multi_arg_signature() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let detailed = list_procedures_detailed(&handler, "summarise_orders").await;
    let entry = detailed.values().next().expect("summarise_orders entry");
    let args = entry["arguments"].as_str().expect("arguments string");
    for substring in [
        "tenant_id integer",
        "OUT total integer",
        "INOUT cursor_name",
        "VARIADIC tags",
    ] {
        assert!(args.contains(substring), "arguments missing {substring:?}: {args}");
    }
}

#[tokio::test]
async fn test_list_procedures_detailed_overload_disambiguation() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let detailed = list_procedures_detailed(&handler, "archive_order_history").await;
    let keys: Vec<&str> = detailed.keys().map(String::as_str).collect();
    assert!(
        keys.iter()
            .any(|k| k.starts_with("archive_order_history(") && !k.contains("boolean")),
        "missing single-arg overload key, got {keys:?}"
    );
    assert!(
        keys.iter()
            .any(|k| k.starts_with("archive_order_history(") && k.contains("boolean")),
        "missing two-arg overload key (with boolean), got {keys:?}"
    );
    assert_eq!(detailed.len(), 2, "expected exactly two overload objects, got {keys:?}");
}

#[tokio::test]
async fn test_list_procedures_brief_returns_bare_strings() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::Procedure,
            database: Some("app".into()),
            ..Default::default()
        })
        .await
        .expect("list_procedures");
    let value = serde_json::to_value(&response).expect("serialise");
    let arr = value["objects"].as_array().expect("objects is array in brief mode");
    for entry in arr {
        assert!(entry.is_string(), "expected string entry, got {entry:?}");
    }
}

#[tokio::test]
async fn test_list_procedures_detailed_with_search_only_includes_filtered() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let detailed = list_procedures_detailed(&handler, "archive_order_history").await;
    let keys: Vec<&str> = detailed.keys().map(String::as_str).collect();
    for excluded in [
        "archive_user",
        "archive_order(",
        "elevate_user_proc",
        "tmp_cleanup",
        "summarise_orders",
        "noop_proc",
        "touch_post",
    ] {
        assert!(
            !keys.iter().any(|k| k.starts_with(excluded)),
            "excluded procedure {excluded} leaked: {keys:?}"
        );
    }
}

#[tokio::test]
async fn test_list_procedures_detailed_paginates() {
    let paged = handler(false, true, 1);
    let mut all_keys = Vec::new();
    let mut cursor = None;
    loop {
        let response = paged
            .objects(ObjectsRequest {
                kind: ObjectKind::Procedure,
                database: Some("app".into()),
                cursor: cursor.take(),
                search: Some("archive_order".into()),
                detail: Detail::Full,
            })
            .await
            .expect("list_procedures detailed paged");
        let page = response.objects.as_detailed().expect("detailed").clone();
        assert!(page.len() <= 1, "page size 1 must not exceed 1 entry");
        all_keys.extend(page.into_keys());
        cursor = response.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(
        all_keys.len(),
        3,
        "expected 3 archive_order* objects across pages, got {all_keys:?}"
    );
}

#[tokio::test]
async fn test_list_procedures_detailed_omits_function_only_fields() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let detailed = list_procedures_detailed(&handler, "archive_order").await;
    let entry = detailed.values().next().expect("at least one entry");
    let obj = entry.as_object().expect("entry is object");
    let keys: std::collections::BTreeSet<&str> = obj.keys().map(String::as_str).collect();
    let expected: std::collections::BTreeSet<&str> = [
        "schema",
        "name",
        "language",
        "arguments",
        "security",
        "owner",
        "description",
        "definition",
    ]
    .into_iter()
    .collect();
    assert_eq!(
        keys, expected,
        "detailed entry must carry exactly the eight procedure fields; got {keys:?}"
    );
}

#[tokio::test]
async fn test_list_materialized_views_returns_seeded_matviews() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::MaterializedView,
            database: Some("app".into()),
            ..Default::default()
        })
        .await
        .expect("list_materialized_views");

    let names = response.objects.as_brief().expect("brief mode");
    assert!(
        names.contains(&"mv_recent_orders".to_string()),
        "expected seeded mv_recent_orders matview, got {names:?}"
    );
    assert!(
        names.contains(&"mv_user_cohort".to_string()),
        "expected seeded mv_user_cohort matview, got {names:?}"
    );
}

#[tokio::test]
async fn test_list_views_excludes_materialized_views() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::View,
            database: Some("app".into()),
            ..Default::default()
        })
        .await
        .expect("list_views");

    let names = response.objects.as_brief().expect("brief mode");
    for matview in ["mv_recent_orders", "mv_user_cohort"] {
        assert!(
            !names.contains(&matview.to_string()),
            "materialized view `{matview}` leaked into listViews output: {names:?}"
        );
    }
}

#[tokio::test]
async fn test_list_materialized_views_excludes_regular_views() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::MaterializedView,
            database: Some("app".into()),
            ..Default::default()
        })
        .await
        .expect("list_materialized_views");

    let names = response.objects.as_brief().expect("brief mode");
    for view in ["active_users", "published_posts"] {
        assert!(
            !names.contains(&view.to_string()),
            "regular view `{view}` leaked into listMaterializedViews output: {names:?}"
        );
    }
}

#[tokio::test]
async fn test_list_materialized_views_empty_for_empty_database() {
    let handler = handler(true, false, database::Config::DEFAULT_PAGE_SIZE);
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::MaterializedView,
            database: Some("analytics".into()),
            ..Default::default()
        })
        .await
        .expect("list_materialized_views");

    assert!(
        response.objects.is_empty(),
        "analytics has no matviews, got len={}",
        response.objects.len()
    );
}

// === spec 067: search + detailed mode tests for listMaterializedViews ===

async fn list_matviews_brief(handler: &PostgresHandler, search: Option<&str>) -> Vec<String> {
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::MaterializedView,
            database: Some("app".into()),
            search: search.map(str::to_owned),
            ..Default::default()
        })
        .await
        .expect("list_materialized_views");
    response.objects.as_brief().expect("brief mode").to_vec()
}

async fn list_matviews_detailed(handler: &PostgresHandler, search: Option<&str>) -> IndexMap<String, Value> {
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::MaterializedView,
            database: Some("app".into()),
            search: search.map(str::to_owned),
            detail: Detail::Full,
            ..Default::default()
        })
        .await
        .expect("list_materialized_views detailed");
    response.objects.as_detailed().expect("detailed mode").clone()
}

#[tokio::test]
async fn test_list_materialized_views_search_filter_returns_only_matches() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let names = list_matviews_brief(&handler, Some("orders")).await;
    assert_eq!(
        names,
        vec![
            "mv_archived_orders".to_string(),
            "mv_orders_by_region".to_string(),
            "mv_recent_orders".to_string(),
        ],
        "search=orders must return the three *orders* matviews alphabetically, got {names:?}"
    );
}

#[tokio::test]
async fn test_list_materialized_views_search_is_case_insensitive() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let lower = list_matviews_brief(&handler, Some("orders")).await;
    let upper = list_matviews_brief(&handler, Some("ORDERS")).await;
    assert_eq!(lower, upper, "ILIKE must be case-insensitive");
}

#[tokio::test]
async fn test_list_materialized_views_search_no_match_returns_empty() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let names = list_matviews_brief(&handler, Some("zzznomatchxyz")).await;
    assert!(names.is_empty(), "no match must return empty array, got {names:?}");
}

#[tokio::test]
async fn test_list_materialized_views_search_supports_wildcard_semantics() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    // `%` wildcard — `mv_orders%region` matches only `mv_orders_by_region`.
    let percent = list_matviews_brief(&handler, Some("mv_orders%region")).await;
    assert_eq!(
        percent,
        vec!["mv_orders_by_region".to_string()],
        "% wildcard must match mv_orders_by_region only"
    );
    // `_` matches a single character — `mv_or_ers_by_region` matches `mv_orders_by_region`.
    let underscore = list_matviews_brief(&handler, Some("mv_or_ers_by_region")).await;
    assert!(
        underscore.contains(&"mv_orders_by_region".to_string()),
        "_ wildcard must match mv_orders_by_region, got {underscore:?}"
    );
}

#[tokio::test]
async fn test_list_materialized_views_search_sql_meta_payloads_are_safe() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    for payload in ["'", ";", "--", "\\"] {
        let response = handler
            .objects(ObjectsRequest {
                kind: ObjectKind::MaterializedView,
                database: Some("app".into()),
                search: Some(payload.into()),
                ..Default::default()
            })
            .await
            .unwrap_or_else(|e| panic!("search={payload:?} must not raise SQL error: {e:?}"));
        assert!(
            response.objects.as_brief().is_some(),
            "search={payload:?} must return brief mode"
        );
    }
}

#[tokio::test]
async fn test_list_materialized_views_search_paginates_filtered_results() {
    let paged = handler(false, true, 1);
    let full = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);

    let mut all = Vec::new();
    let mut cursor: Option<dbmcp_server::listing::Cursor> = None;
    loop {
        let response = paged
            .objects(ObjectsRequest {
                kind: ObjectKind::MaterializedView,
                database: Some("app".into()),
                cursor: cursor.take(),
                search: Some("orders".into()),
                ..Default::default()
            })
            .await
            .expect("paged list_materialized_views");
        all.extend(response.objects.as_brief().expect("brief").to_vec());
        match response.next_cursor {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }

    let single = full
        .objects(ObjectsRequest {
            kind: ObjectKind::MaterializedView,
            database: Some("app".into()),
            cursor: cursor.take(),
            search: Some("orders".into()),
            ..Default::default()
        })
        .await
        .expect("single-page list_materialized_views");
    let single_names = single.objects.as_brief().expect("brief").to_vec();
    assert_eq!(all, single_names, "paginated filter must equal single page");
}

#[tokio::test]
async fn test_list_materialized_views_search_empty_is_same_as_no_filter() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let no_filter = list_matviews_brief(&handler, None).await;
    let empty = list_matviews_brief(&handler, Some("")).await;
    let whitespace = list_matviews_brief(&handler, Some("   ")).await;
    assert_eq!(no_filter, empty, "empty search must be treated as no filter");
    assert_eq!(
        no_filter, whitespace,
        "whitespace-only search must be treated as no filter"
    );
}

#[tokio::test]
async fn test_list_materialized_views_excludes_regular_views_and_system_schemas() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let all = list_matviews_brief(&handler, None).await;
    for view in [
        "active_users",
        "active_orders",
        "archived_orders",
        "audit_log",
        "published_posts",
    ] {
        assert!(
            !all.contains(&view.to_string()),
            "regular view `{view}` must not appear in listMaterializedViews, got {all:?}"
        );
    }
    let sys = list_matviews_brief(&handler, Some("pg_stat")).await;
    assert!(
        sys.is_empty(),
        "pg_catalog matviews must never appear in listMaterializedViews, got {sys:?}"
    );
}

#[tokio::test]
async fn test_list_materialized_views_detailed_returns_full_metadata_for_orders_by_region() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let map = list_matviews_detailed(&handler, Some("mv_orders_by_region")).await;
    let entry = map
        .get("mv_orders_by_region")
        .expect("mv_orders_by_region must be present under bare-name key");
    assert_eq!(entry["schema"], Value::String("public".into()));
    assert_eq!(entry["owner"], Value::String("app_user".into()));
    assert_eq!(
        entry["description"],
        Value::String("Orders rolled up by region for the BI dashboard.".into())
    );
    let definition = entry["definition"].as_str().expect("definition string");
    assert!(
        definition.contains("SELECT"),
        "definition must contain SELECT: {definition}"
    );
    assert!(
        definition.contains("paid_orders"),
        "definition must contain CTE name: {definition}"
    );
    assert!(
        definition.contains("'paid'"),
        "single-quote literal must round-trip: {definition}"
    );
    assert_eq!(entry["populated"], Value::Bool(true), "matview should be populated");
    assert_eq!(
        entry["indexed"],
        Value::Bool(true),
        "matview has a unique index, indexed must be true"
    );
    // Bare-name key contract: no `name` field inside the value.
    assert!(
        entry.get("name").is_none(),
        "value must not repeat `name` (it is the map key), got entry: {entry}"
    );
}

#[tokio::test]
async fn test_list_materialized_views_detailed_no_comment_yields_null_description() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let map = list_matviews_detailed(&handler, Some("mv_archived_orders")).await;
    let entry = map.get("mv_archived_orders").expect("mv_archived_orders entry");
    assert_eq!(
        entry["description"],
        Value::Null,
        "no COMMENT ON MATERIALIZED VIEW → JSON null, not empty string. entry: {entry}"
    );
}

#[tokio::test]
async fn test_list_materialized_views_detailed_owner_reflects_alter_owner() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let map = list_matviews_detailed(&handler, Some("mv_archived_orders")).await;
    let entry = map.get("mv_archived_orders").expect("mv_archived_orders entry");
    assert_eq!(
        entry["owner"],
        Value::String("reporting_role".into()),
        "owner must reflect ALTER MATERIALIZED VIEW OWNER TO reporting_role"
    );
}

#[tokio::test]
async fn test_list_materialized_views_detailed_definition_round_trip_multiline() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let map = list_matviews_detailed(&handler, Some("mv_orders_by_region")).await;
    let entry = map.get("mv_orders_by_region").expect("entry");
    let definition = entry["definition"].as_str().expect("definition string");
    assert!(
        definition.contains("WITH paid_orders AS"),
        "must contain CTE: {definition}"
    );
    assert!(definition.contains("GROUP BY"), "must contain GROUP BY: {definition}");
    assert!(
        definition.contains('\n'),
        "multi-line definition must preserve newlines: {definition:?}"
    );
}

#[tokio::test]
async fn test_list_materialized_views_detailed_reports_populated_false_for_with_no_data() {
    let reader = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);

    let map = list_matviews_detailed(&reader, Some("mv_pending_data")).await;
    let entry = map.get("mv_pending_data").expect("mv_pending_data entry");
    assert_eq!(
        entry["populated"],
        Value::Bool(false),
        "WITH NO DATA matview must report populated=false until refreshed"
    );

    // Refresh and re-check — populated flips to true. Use a non-read-only handler
    // so writeQuery is allowed.
    let writer = handler(false, true, 50);
    writer
        .write("REFRESH MATERIALIZED VIEW mv_pending_data".into(), Some("app".into()))
        .await
        .expect("refresh mv_pending_data");

    let map = list_matviews_detailed(&reader, Some("mv_pending_data")).await;
    let entry = map.get("mv_pending_data").expect("mv_pending_data entry after refresh");
    assert_eq!(
        entry["populated"],
        Value::Bool(true),
        "after REFRESH MATERIALIZED VIEW, populated must be true"
    );
}

#[tokio::test]
async fn test_list_materialized_views_detailed_reports_indexed_per_index_existence() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let map = list_matviews_detailed(&handler, None).await;

    let with_idx = map.get("mv_orders_by_region").expect("mv_orders_by_region entry");
    assert_eq!(
        with_idx["indexed"],
        Value::Bool(true),
        "matview with a unique index must report indexed=true"
    );

    let no_idx = map.get("mv_archived_orders").expect("mv_archived_orders entry");
    assert_eq!(
        no_idx["indexed"],
        Value::Bool(false),
        "matview without any index must report indexed=false"
    );
}

#[tokio::test]
async fn test_list_materialized_views_detailed_with_search_only_includes_filtered() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let map = list_matviews_detailed(&handler, Some("orders")).await;
    let keys: Vec<&str> = map.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        vec!["mv_archived_orders", "mv_orders_by_region", "mv_recent_orders"],
        "detailed+search must include only matching matviews"
    );
}

#[tokio::test]
async fn test_list_materialized_views_detailed_paginates() {
    let paged = handler(false, true, 2);
    let mut all = Vec::new();
    let mut cursor: Option<dbmcp_server::listing::Cursor> = None;
    loop {
        let response = paged
            .objects(ObjectsRequest {
                kind: ObjectKind::MaterializedView,
                database: Some("app".into()),
                cursor: cursor.take(),
                detail: Detail::Full,
                ..Default::default()
            })
            .await
            .expect("paged detailed list_materialized_views");
        all.extend(
            response
                .objects
                .as_detailed()
                .expect("detailed")
                .keys()
                .cloned()
                .collect::<Vec<_>>(),
        );
        match response.next_cursor {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }
    let full = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let brief = list_matviews_brief(&full, None).await;
    assert_eq!(all, brief, "detailed pagination must match brief order/keys");
}

#[tokio::test]
async fn test_list_materialized_views_brief_returns_bare_strings() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = handler
        .objects(ObjectsRequest {
            kind: ObjectKind::MaterializedView,
            database: Some("app".into()),
            ..Default::default()
        })
        .await
        .expect("list_materialized_views brief");
    let serialized = serde_json::to_value(&response).expect("serialize");
    let objects = serialized.get("objects").expect("objects field");
    assert!(
        objects.is_array(),
        "brief mode materializedViews must serialise as bare-string array"
    );
    for entry in objects.as_array().expect("array") {
        assert!(
            entry.is_string(),
            "brief mode objects must be raw strings, got: {entry:?}"
        );
    }
}

#[tokio::test]
async fn test_list_materialized_views_detailed_value_has_exactly_six_fields() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let map = list_matviews_detailed(&handler, Some("mv_orders_by_region")).await;
    let entry = map.get("mv_orders_by_region").expect("entry");
    let object = entry.as_object().expect("entry must be object");
    let keys: std::collections::BTreeSet<&str> = object.keys().map(String::as_str).collect();
    let expected: std::collections::BTreeSet<&str> =
        ["schema", "owner", "description", "definition", "populated", "indexed"]
            .into_iter()
            .collect();
    assert_eq!(
        keys, expected,
        "detailed value must contain exactly the six contract fields"
    );
    for forbidden in [
        "name",
        "columns",
        "tablespace",
        "isPopulated",
        "hasIndexes",
        "is_populated",
        "has_indexes",
    ] {
        assert!(
            !object.contains_key(forbidden),
            "detailed value must NOT contain `{forbidden}` field, got entry: {entry}"
        );
    }
}

#[tokio::test]
async fn test_list_materialized_views_detailed_excludes_regular_views() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let map = list_matviews_detailed(&handler, None).await;
    for view in ["active_users", "active_orders", "archived_orders", "audit_log"] {
        assert!(
            !map.contains_key(view),
            "regular view `{view}` must not appear in detailed listMaterializedViews, got keys: {:?}",
            map.keys().collect::<Vec<_>>()
        );
    }
}

/// Returns a cloned Vec<String> of matched table names for a given search term.
async fn search_names(handler: &PostgresHandler, search: &str) -> Vec<String> {
    let response = handler
        .objects(ObjectsRequest {
            database: Some(PG_DB.into()),
            search: Some(search.into()),
            ..Default::default()
        })
        .await
        .expect("listTables ok");
    response.objects.as_brief().expect("brief mode").to_vec()
}

#[tokio::test]
async fn test_list_tables_search_filter_returns_only_matches() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let names = search_names(&handler, "order").await;
    assert_eq!(
        names,
        vec!["erp_orders", "order_items", "orders"],
        "search 'order' must return only matching tables, alphabetically"
    );
}

#[tokio::test]
async fn test_list_tables_search_is_case_insensitive() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    assert_eq!(
        search_names(&handler, "order").await,
        search_names(&handler, "ORDER").await,
        "ILIKE must be case-insensitive"
    );
}

#[tokio::test]
async fn test_list_tables_search_no_match_returns_empty() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let names = search_names(&handler, "nonexistent_concept_xyz").await;
    assert!(names.is_empty(), "no match must return empty, got {names:?}");
}

#[tokio::test]
async fn test_list_tables_search_supports_like_wildcards() {
    // `_` is the LIKE single-char wildcard — `_rder` must match any name
    // with one char + `rder` (e.g. `orders`, `order_items`, `erp_orders`).
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let names = search_names(&handler, "_rder").await;
    assert_eq!(names, vec!["erp_orders", "order_items", "orders"]);
}

#[tokio::test]
async fn test_list_tables_search_empty_is_same_as_no_filter() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let with_empty = search_names(&handler, "").await;
    let without = handler
        .objects(ObjectsRequest {
            database: Some(PG_DB.into()),
            ..Default::default()
        })
        .await
        .expect("listTables ok")
        .objects
        .as_brief()
        .expect("brief")
        .to_vec();
    assert_eq!(with_empty, without, "empty search must behave like no filter");
}

#[tokio::test]
async fn test_list_tables_search_sql_meta_payloads_are_safe() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    for payload in ["'", ";", "--", "\\", "%", "_"] {
        let result = handler
            .objects(ObjectsRequest {
                database: Some(PG_DB.into()),
                search: Some(payload.into()),
                ..Default::default()
            })
            .await;
        assert!(
            result.is_ok(),
            "adversarial search payload {payload:?} must not raise a SQL error: {result:?}"
        );
    }
}

#[tokio::test]
async fn test_list_tables_search_paginates_filtered_results() {
    let handler = handler(false, true, 2);
    // Collect every page with the filter held constant.
    let mut collected: Vec<String> = Vec::new();
    let mut cursor: Option<dbmcp_server::listing::Cursor> = None;
    loop {
        let response = handler
            .objects(ObjectsRequest {
                database: Some(PG_DB.into()),
                cursor: cursor.take(),
                search: Some("order".into()),
                ..Default::default()
            })
            .await
            .expect("page");
        collected.extend(response.objects.as_brief().expect("brief mode").iter().cloned());
        match response.next_cursor {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }
    assert_eq!(
        collected,
        vec!["erp_orders", "order_items", "orders"],
        "filter must hold across pages"
    );
}

/// Returns the keyed detailed-mode map (table name → metadata) for a search term.
async fn detailed_objects(handler: &PostgresHandler, search: &str) -> IndexMap<String, Value> {
    let response = handler
        .objects(ObjectsRequest {
            database: Some(PG_DB.into()),
            search: Some(search.into()),
            detail: Detail::Full,
            ..Default::default()
        })
        .await
        .expect("listTables detailed ok");
    response.objects.as_detailed().expect("detailed mode").clone()
}

#[tokio::test]
async fn test_list_tables_detailed_returns_full_metadata_for_orders() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let objects = detailed_objects(&handler, "orders").await;
    let orders = objects.get("orders").expect("orders entry present");
    assert_eq!(orders["kind"], "TABLE");
    assert_eq!(orders["schema"], "public");

    // Columns — check a few by name.
    let columns = orders["columns"].as_array().expect("columns array");
    let col_names: Vec<_> = columns
        .iter()
        .filter_map(|c| c["name"].as_str().map(String::from))
        .collect();
    for expected in ["id", "customer_id", "total", "status", "created_at"] {
        assert!(col_names.contains(&expected.into()), "missing column: {expected}");
    }
    let status = columns.iter().find(|c| c["name"] == "status").expect("status column");
    assert_eq!(status["nullable"], false);

    // Constraints — PRIMARY KEY, FOREIGN KEY, CHECK at minimum.
    let constraints = orders["constraints"].as_array().expect("constraints array");
    let types: Vec<_> = constraints
        .iter()
        .filter_map(|c| c["type"].as_str().map(String::from))
        .collect();
    assert!(types.contains(&"PRIMARY KEY".into()), "no PRIMARY KEY: {types:?}");
    assert!(types.contains(&"FOREIGN KEY".into()), "no FOREIGN KEY: {types:?}");
    assert!(types.contains(&"CHECK".into()), "no CHECK: {types:?}");
    let fk = constraints.iter().find(|c| c["type"] == "FOREIGN KEY").expect("FK row");
    assert_eq!(fk["referencedTable"], "customers");
    assert_eq!(fk["referencedColumns"].as_array().expect("refcols").len(), 1);

    // Indexes — primary + secondary.
    let indexes = orders["indexes"].as_array().expect("indexes array");
    let names: Vec<_> = indexes
        .iter()
        .filter_map(|i| i["name"].as_str().map(String::from))
        .collect();
    assert!(names.iter().any(|n| n == "orders_pkey"), "no primary index: {names:?}");
    assert!(
        names.iter().any(|n| n == "orders_customer_created_idx"),
        "no secondary index: {names:?}"
    );

    // Triggers.
    let triggers = orders["triggers"].as_array().expect("triggers array");
    let trigger_names: Vec<_> = triggers
        .iter()
        .filter_map(|t| t["name"].as_str().map(String::from))
        .collect();
    assert!(
        trigger_names.iter().any(|n| n == "orders_audit_trigger"),
        "no trigger: {trigger_names:?}"
    );
}

#[tokio::test]
async fn test_list_tables_detailed_distinguishes_partitioned_tables() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let objects = detailed_objects(&handler, "logs").await;
    let logs = objects.get("logs").expect("logs entry present");
    assert_eq!(logs["kind"], "PARTITIONED_TABLE");
}

#[tokio::test]
async fn test_list_tables_detailed_empty_arrays_when_no_metadata() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    // `erp_orders` has a PK and an external_ref column but no trigger, no non-PK constraints,
    // and no secondary indexes — exercises the empty-array `COALESCE` paths in the CTE.
    let objects = detailed_objects(&handler, "erp_orders").await;
    let entry = objects.get("erp_orders").expect("erp_orders entry present");
    assert!(entry["triggers"].is_array(), "triggers must be array");
    assert!(entry["constraints"].is_array(), "constraints must be array");
    assert!(entry["indexes"].is_array(), "indexes must be array");
    assert!(entry["columns"].is_array(), "columns must be array");
    assert_eq!(
        entry["triggers"].as_array().expect("array").len(),
        0,
        "erp_orders has no triggers"
    );
}

#[tokio::test]
async fn test_list_tables_brief_without_parameters_returns_bare_strings() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = handler
        .objects(ObjectsRequest {
            database: Some(PG_DB.into()),
            ..Default::default()
        })
        .await
        .expect("list");
    let value = serde_json::to_value(&response.objects).expect("serialize");
    assert!(
        value
            .as_array()
            .expect("array")
            .first()
            .expect("at least one")
            .is_string(),
        "brief-mode objects must be strings on the wire, got {value:?}"
    );
}

#[tokio::test]
async fn test_list_tables_detailed_with_search_only_fetches_filtered_subset() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    // "order" matches three tables: erp_orders, order_items, orders.
    let objects = detailed_objects(&handler, "order").await;
    let names: Vec<_> = objects.keys().cloned().collect();
    assert_eq!(
        names,
        vec!["erp_orders", "order_items", "orders"],
        "detailed search must return only filtered subset"
    );
}

#[tokio::test]
async fn test_list_tables_detailed_values_have_no_redundant_name_field() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let objects = detailed_objects(&handler, "order").await;
    assert!(!objects.is_empty(), "fixture must yield at least one match for 'order'");
    for (key, value) in &objects {
        assert!(value.is_object(), "value for {key} must be a JSON object: {value}");
        assert!(
            value.get("name").is_none(),
            "FR-002 violated: value for {key} still carries 'name': {value}"
        );
    }
}

#[tokio::test]
async fn test_list_tables_detailed_paginates() {
    let handler = handler(false, true, 1);
    let mut collected_names: Vec<String> = Vec::new();
    let mut cursor: Option<dbmcp_server::listing::Cursor> = None;
    loop {
        let response = handler
            .objects(ObjectsRequest {
                database: Some(PG_DB.into()),
                cursor: cursor.take(),
                search: Some("order".into()),
                detail: Detail::Full,
                ..Default::default()
            })
            .await
            .expect("page");
        let objects = response.objects.as_detailed().expect("detailed");
        assert!(objects.len() <= 1, "page_size=1 must cap to 1 per page");
        collected_names.extend(objects.keys().cloned());
        match response.next_cursor {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }
    assert_eq!(
        collected_names,
        vec!["erp_orders", "order_items", "orders"],
        "detailed pagination must yield filtered sequence"
    );
}

#[tokio::test]
async fn test_list_tables_detailed_key_order_matches_brief_order() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let brief = handler
        .objects(ObjectsRequest {
            database: Some(PG_DB.into()),
            search: Some("order".into()),
            ..Default::default()
        })
        .await
        .expect("listTables brief ok");
    let detailed = detailed_objects(&handler, "order").await;
    let brief_names: Vec<String> = brief.objects.as_brief().expect("brief mode").to_vec();
    let detailed_keys: Vec<String> = detailed.keys().cloned().collect();
    assert_eq!(
        brief_names, detailed_keys,
        "detailed key order must match brief string order — FR-003"
    );
}

fn replace_privacy(on: bool) -> Option<privacy::Config> {
    on.then(|| privacy::Config {
        operator: privacy::Operator::Replace,
        ..privacy::Config::default()
    })
}

fn handler_with_redaction(redact_privacy: bool) -> PostgresHandler {
    PostgresHandler::new(&base_db_config(false), replace_privacy(redact_privacy).as_ref()).expect("handler builds")
}

/// HMAC key for the `hash` operator: the 32-byte keyed-token spec test key.
const PRIVACY_TEST_KEY: &str = "0123456789abcdef0123456789abcdef";

fn handler_with_operator(operator: privacy::Operator) -> PostgresHandler {
    PostgresHandler::new(
        &base_db_config(false),
        Some(&privacy::Config {
            operator,
            key: (operator == privacy::Operator::Hash).then(|| PRIVACY_TEST_KEY.into()),
            ..privacy::Config::default()
        }),
    )
    .expect("handler builds")
}

#[tokio::test]
async fn read_query_redacts_email_when_enabled() {
    let handler = handler_with_redaction(true);
    let rows = handler
        .read(
            "SELECT 'ping me at jane.doe@example.com' AS msg".into(),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(rows.rows.len(), 1);
    assert_eq!(rows.rows[0]["msg"], "ping me at <EMAIL_ADDRESS>");
}

#[tokio::test]
async fn read_query_unchanged_when_disabled() {
    let handler = handler_with_redaction(false);
    let rows = handler
        .read(
            "SELECT 'ping me at jane.doe@example.com' AS msg".into(),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(rows.rows[0]["msg"], "ping me at jane.doe@example.com");
}

#[tokio::test]
async fn write_query_redacts_returning_clause() {
    let handler = handler_with_redaction(true);
    let rows = handler
        .write(
            "INSERT INTO users (name, email) VALUES ('PIIRet', 'piiret@example.com') RETURNING email".into(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(rows.rows.len(), 1);
    assert_eq!(rows.rows[0]["email"], "<EMAIL_ADDRESS>");

    handler_with_redaction(false)
        .write("DELETE FROM users WHERE name = 'PIIRet'".into(), None)
        .await
        .unwrap();
}

#[tokio::test]
async fn explain_analyze_redacts_plan_text() {
    let handler = handler_with_redaction(true);
    let rows = handler
        .explain(
            None,
            "SELECT 'ping me at jane.doe@example.com' AS msg".into(),
            true,
            None,
        )
        .await
        .unwrap();
    let serialized = serde_json::to_string(&rows.rows).unwrap();
    assert!(
        !serialized.contains("jane.doe@example.com"),
        "raw email leaked into EXPLAIN plan: {serialized}"
    );
}

#[tokio::test]
async fn read_query_hashes_email_keys_in_json_and_jsonb() {
    let rows = handler_with_operator(privacy::Operator::Hash)
        .read(
            r#"SELECT '{"x@y.com": 1}'::json AS j, '{"x@y.com": 1}'::jsonb AS jb"#.into(),
            None,
            None,
            None,
        )
        .await
        .expect("read");
    let expected = serde_json::json!({"<EMAIL_ADDRESS_06fff299b93c0784>": 1});
    assert_eq!(rows.rows[0]["j"], expected);
    assert_eq!(rows.rows[0]["jb"], expected);
}

#[tokio::test]
async fn read_query_suffixes_colliding_email_keys_in_json_and_jsonb() {
    let rows = handler_with_operator(privacy::Operator::Replace)
        .read(
            r#"SELECT '{"a@b.com": 1, "c@d.com": 2}'::json AS j, '{"a@b.com": 1, "c@d.com": 2}'::jsonb AS jb"#.into(),
            None,
            None,
            None,
        )
        .await
        .expect("read");
    let expected = serde_json::json!({"<EMAIL_ADDRESS>": 1, "<EMAIL_ADDRESS>#2": 2});
    for column in ["j", "jb"] {
        assert_eq!(rows.rows[0][column], expected, "{column}");
        assert_eq!(
            keys(&rows.rows[0][column]),
            ["<EMAIL_ADDRESS>", "<EMAIL_ADDRESS>#2"],
            "{column}"
        );
    }
}

#[tokio::test]
async fn read_query_mask_operator_replaces_with_asterisks() {
    let handler = handler_with_operator(privacy::Operator::Mask);
    let rows = handler
        .read("SELECT 'jane.doe@example.com' AS msg".into(), None, None, None)
        .await
        .unwrap();
    let out = rows.rows[0]["msg"].as_str().unwrap();
    assert_eq!(out.len(), "jane.doe@example.com".len(), "mask preserves length");
    assert!(out.chars().all(|c| c == '*'), "mask must use '*': {out}");
}

#[tokio::test]
async fn read_query_redact_operator_returns_empty_span() {
    let handler = handler_with_operator(privacy::Operator::Redact);
    let rows = handler
        .read("SELECT 'jane.doe@example.com' AS msg".into(), None, None, None)
        .await
        .unwrap();
    assert_eq!(rows.rows[0]["msg"], "");
}

#[tokio::test]
async fn read_query_hash_operator_emits_keyed_token() {
    let handler = handler_with_operator(privacy::Operator::Hash);
    let rows = handler
        .read(
            "SELECT 'jane.doe@example.com' AS a, 'jane.doe@example.com' AS b".into(),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let a = rows.rows[0]["a"].as_str().unwrap();
    let b = rows.rows[0]["b"].as_str().unwrap();
    assert_eq!(a, "<EMAIL_ADDRESS_4e1f0dd69c51e84c>");
    assert_eq!(b, a, "same text must give the same token");
}

#[tokio::test]
async fn test_read_types_without_rust_decode_keep_text() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);
    let rows = handler
        .read(
            "SELECT '6f1c2a4e-3b9d-4c1a-9e2f-1a2b3c4d5e6f'::uuid AS uuid, '10.0.0.1/24'::inet AS inet, \
                interval '1 day 2 hours' AS span, '12:00:00+02'::timetz AS timetz, B'101'::bit(3) AS bits, \
                ARRAY[1, 2] AS ints, int4range(1, 5) AS range, ROW(1, 'a') AS record, \
                'infinity'::timestamp AS ts_inf, '-infinity'::timestamptz AS tstz_neg_inf, \
                '0044-03-15 BC'::date AS bc, '24:00:00'::time AS midnight, \
                26::oid AS small_oid, 4294967295::oid AS max_oid"
                .into(),
            Some("app".into()),
            None,
            None,
        )
        .await
        .unwrap();

    let row = &rows.rows[0];
    assert_eq!(row["uuid"], "6f1c2a4e-3b9d-4c1a-9e2f-1a2b3c4d5e6f");
    assert_eq!(row["inet"], "10.0.0.1/24");
    assert_eq!(row["span"], "1 day 02:00:00");
    assert_eq!(row["timetz"], "12:00:00+02");
    assert_eq!(row["bits"], "101");
    assert_eq!(row["ints"], "{1,2}");
    assert_eq!(row["range"], "[1,5)");
    assert_eq!(row["record"], "(1,a)");
    assert_eq!(row["ts_inf"], "infinity");
    assert_eq!(row["tstz_neg_inf"], "-infinity");
    assert_eq!(row["bc"], "0044-03-15 BC");
    assert_eq!(row["midnight"], "24:00:00");
    assert_eq!(row["small_oid"], serde_json::json!(26));
    assert_eq!(row["max_oid"], serde_json::json!(4_294_967_295_u64));
}

// Spec 092 / issue #141 (US3) — NUMERIC, MONEY, REAL, DOUBLE PRECISION round-trip
// through readQuery without silent nulls or precision loss. Asserts against
// the value-driven JSON shape rule from data-model.md.
#[tokio::test]
async fn test_read_numeric_columns_round_trip() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);
    let rows = handler
        .read(
            "SELECT label, n_small, n_int, n_overflow, f4, f8, m_small, m_overflow FROM numeric_samples ORDER BY id"
                .into(),
            Some("app".into()),
            None,
            None,
        )
        .await
        .unwrap();
    let by_label: std::collections::HashMap<&str, &Value> = rows
        .rows
        .iter()
        .map(|r| (r["label"].as_str().expect("label is a string"), r))
        .collect();

    let basic = by_label["basic"];
    assert_eq!(basic["n_small"], serde_json::json!(123.45), "NUMERIC(12,2) basic");
    assert_eq!(basic["n_int"], serde_json::json!(42), "NUMERIC(10,0) integer");
    assert_eq!(basic["n_overflow"], serde_json::json!(1.5));
    assert_eq!(basic["f4"], serde_json::json!(1.5), "REAL must not be null");
    assert_eq!(basic["f8"], serde_json::json!(2.5), "DOUBLE PRECISION");
    assert_eq!(basic["m_small"], serde_json::json!(123.45), "MONEY $123.45");
    assert_eq!(
        basic["m_overflow"],
        serde_json::json!("92233720368547758.07"),
        "MONEY at i64::MAX cents must emit as exact-text string"
    );

    let trailing = by_label["trailing_zero"];
    assert_eq!(trailing["n_small"], serde_json::json!(1.2));
    assert_eq!(trailing["n_int"], serde_json::json!(10));
    assert_eq!(trailing["n_overflow"], serde_json::json!(0.1));
    assert_eq!(trailing["m_small"], serde_json::json!(0.1), "MONEY $0.10 normalized");

    let neg = by_label["negative"];
    assert_eq!(neg["n_small"], serde_json::json!(-99.99));
    assert_eq!(neg["n_int"], serde_json::json!(-7));
    assert_eq!(neg["n_overflow"], serde_json::json!(-123.45));
    assert_eq!(neg["f4"], serde_json::json!(-1.5));
    assert_eq!(neg["f8"], serde_json::json!(-2.5));
    assert_eq!(neg["m_small"], serde_json::json!(-99.99));
    assert_eq!(neg["m_overflow"], serde_json::json!("-92233720368547758.08"));

    let overflow = by_label["overflow"];
    assert_eq!(overflow["n_small"], serde_json::json!(0.01));
    assert_eq!(overflow["n_int"], serde_json::json!(1));
    assert_eq!(
        overflow["n_overflow"],
        serde_json::json!("12345678901234567890.123456789"),
        "NUMERIC(38,10) beyond f64 precision must be exact-text string"
    );
    assert_eq!(overflow["f4"], serde_json::json!(1.5));
    assert_eq!(overflow["f8"], serde_json::json!(1e100));
    // $1.00 normalizes to integer 1; bigdecimal_to_json emits as integer
    // JSON number per the integer fast-path in numeric.rs.
    assert_eq!(overflow["m_small"], serde_json::json!(1));

    let null_row = by_label["all_null"];
    assert_eq!(null_row["n_small"], Value::Null, "explicit SQL NULL preserved");
    assert_eq!(null_row["n_int"], Value::Null);
    assert_eq!(null_row["n_overflow"], Value::Null);
    assert_eq!(null_row["f4"], Value::Null);
    assert_eq!(null_row["f8"], Value::Null);
    assert_eq!(null_row["m_small"], Value::Null);
    assert_eq!(null_row["m_overflow"], Value::Null);
}

// Spec 092 US2 — NUMERIC aggregation preserves precision end-to-end (SC-003).
#[tokio::test]
async fn test_read_numeric_aggregation_exact_precision() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);
    let rows = handler
        .read(
            "SELECT SUM(n_small) AS total FROM numeric_samples WHERE label IN ('basic', 'trailing_zero', 'overflow')"
                .into(),
            Some("app".into()),
            None,
            None,
        )
        .await
        .unwrap();
    // 123.45 + 1.20 + 0.01 = 124.66 — fits in f64 → JSON number.
    assert_eq!(rows.rows[0]["total"], serde_json::json!(124.66));
}

// AVG over NUMERIC produces a higher-scale result than the input columns
// (Postgres widens scale for AVG). Verifies the digit-gate path: integers
// inside the avg widen to a fraction with extra zero scale digits but the
// canonical decimal still fits in 15 significant digits → JSON number.
#[tokio::test]
async fn test_read_numeric_avg_preserves_precision() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);
    let rows = handler
        .read(
            "SELECT AVG(n_int)::numeric(20, 6) AS avg_int FROM numeric_samples \
                WHERE label IN ('basic', 'trailing_zero')"
                .into(),
            Some("app".into()),
            None,
            None,
        )
        .await
        .unwrap();
    // (42 + 10) / 2 = 26 — integer-valued AVG normalises back to integer.
    assert_eq!(rows.rows[0]["avg_int"], serde_json::json!(26));
}

// NUMERIC 'NaN' and ±Infinity don't fit BigDecimal.
#[tokio::test]
async fn test_read_numeric_special_values_keep_text() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);
    let rows = handler
        .read(
            "SELECT 'NaN'::numeric AS n_nan, \
                       'Infinity'::numeric AS n_inf, \
                       '-Infinity'::numeric AS n_neg_inf"
                .into(),
            Some("app".into()),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(rows.rows[0]["n_nan"], "NaN");
    assert_eq!(rows.rows[0]["n_inf"], "Infinity");
    assert_eq!(rows.rows[0]["n_neg_inf"], "-Infinity");
}

// Float NaN/Infinity round-trip: sqlx decodes as f64::NAN / f64::INFINITY,
// then `Value::from(f64)` emits Null because serde_json::Number cannot
// represent non-finite floats. Locks behaviour explicitly so a future
// switch to a JSON encoder that admits NaN does not silently change the
// wire shape.
#[tokio::test]
async fn test_read_float_nan_inf_emit_null() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);
    let rows = handler
        .read(
            "SELECT 'NaN'::float8 AS f_nan, \
                       'Infinity'::float8 AS f_inf, \
                       '-Infinity'::float8 AS f_neg_inf, \
                       'NaN'::float4 AS f4_nan, \
                       'Infinity'::float4 AS f4_inf"
                .into(),
            Some("app".into()),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(rows.rows[0]["f_nan"], Value::Null);
    assert_eq!(rows.rows[0]["f_inf"], Value::Null);
    assert_eq!(rows.rows[0]["f_neg_inf"], Value::Null);
    assert_eq!(rows.rows[0]["f4_nan"], Value::Null);
    assert_eq!(rows.rows[0]["f4_inf"], Value::Null);
}

// Negative-scale NUMERIC magnitudes: 1e30 has 1 mantissa digit but 31
// significant decimal digits when canonicalised. The shape rule must route
// to string (not a lossy f64 number) and preserve magnitude/sign — exact
// textual form depends on `BigDecimal::Display` (scientific past internal
// thresholds), so we assert shape, not literal text.
#[tokio::test]
async fn test_read_numeric_huge_magnitude_emits_string() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);
    let rows = handler
        .read(
            "SELECT 1e30::numeric AS huge, (-1e30)::numeric AS huge_neg".into(),
            Some("app".into()),
            None,
            None,
        )
        .await
        .unwrap();
    let huge = rows.rows[0]["huge"].as_str().expect("huge magnitude must be string");
    assert!(
        !huge.starts_with('-'),
        "positive magnitude has no leading minus: {huge}"
    );
    let parsed: f64 = huge.replace('E', "e").parse().expect("parses as f64");
    assert!(
        (parsed - 1e30).abs() / 1e30 < 1e-10,
        "wire form must round-trip to ~1e30, got {huge}"
    );
    let huge_neg = rows.rows[0]["huge_neg"]
        .as_str()
        .expect("negative huge magnitude must be string");
    assert!(huge_neg.starts_with('-'), "negative magnitude keeps sign: {huge_neg}");
}

// f64 underflow regression: NUMERIC values smaller than ~5e-324 round to
// 0.0 when converted to f64. Without an underflow guard, the shape rule
// would emit JSON `0` and silently lose the value. End-to-end check that
// the wire form preserves magnitude for tiny non-zero NUMERICs.
#[tokio::test]
async fn test_read_numeric_f64_underflow_emits_string() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);
    let rows = handler
        .read(
            "SELECT 1e-500::numeric AS tiny, (-1e-500)::numeric AS tiny_neg".into(),
            Some("app".into()),
            None,
            None,
        )
        .await
        .unwrap();
    let tiny = rows.rows[0]["tiny"].as_str().expect("tiny non-zero must be string");
    assert!(
        tiny.to_ascii_lowercase().contains("e-500") || tiny.starts_with("0.0"),
        "magnitude must survive: {tiny}"
    );
    assert_ne!(
        rows.rows[0]["tiny"],
        serde_json::json!(0),
        "must not silently round to JSON 0"
    );
    let tiny_neg = rows.rows[0]["tiny_neg"].as_str().expect("negative tiny is string");
    assert!(tiny_neg.starts_with('-'), "negative sign preserved: {tiny_neg}");
}

// `DOUBLE PRECISION` value at f64-magnitude boundary (spec data-model:74).
// `1e308` is within f64 range and must round-trip as a JSON number;
// `1e400` overflows to ±Infinity and emits Null (spec out-of-scope, but
// pinned here so the wire shape stays consistent if upstream changes).
#[tokio::test]
async fn test_read_float8_extreme_magnitude() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);
    let rows = handler
        .read(
            "SELECT 1e308::float8 AS big, (-1e308)::float8 AS big_neg, \
                       'Infinity'::float8 / 1e308::float8 AS overflows"
                .into(),
            Some("app".into()),
            None,
            None,
        )
        .await
        .unwrap();
    let big = rows.rows[0]["big"].as_f64().expect("1e308 fits in f64");
    assert!(
        (big / 1e308 - 1.0).abs() < 1e-10,
        "big magnitude round-trips: got {big}"
    );
    let big_neg = rows.rows[0]["big_neg"].as_f64().expect("-1e308 fits");
    assert!(big_neg < 0.0);
    // Infinity / 1e308 = Infinity → Null.
    assert_eq!(rows.rows[0]["overflows"], Value::Null);
}

// PII redaction interaction with stringified NUMERIC overflow values.
//
// Issue #141 changed NUMERIC overflow rendering from `Null` → JSON string
// (e.g. `"12345678901234567890.123456789"`). With PII enabled, every
// string leaf is scanned, so a stringified numeric is now eligible for
// redaction. The trailing 9-digit run matches the US_SSN recogniser's
// dotted pattern (e.g. `123.45.6789` → `<US_SSN>`). This test pins that
// interaction so a future PII-recogniser tweak (or a decision to skip
// digit-only/decimal-only leaves) surfaces as an obvious diff. PII is
// off by default; operators who enable it accept fuzzy-match collateral.
#[tokio::test]
async fn test_pii_redaction_applies_to_numeric_overflow_string() {
    let handler = handler_with_redaction(true);
    let rows = handler
        .read(
            "SELECT n_overflow FROM numeric_samples WHERE label = 'overflow'".into(),
            Some("app".into()),
            None,
            None,
        )
        .await
        .unwrap();
    let value = rows.rows[0]["n_overflow"].as_str().expect("string after PII walk");
    // Integer prefix is unanchored against current recognisers and survives
    // intact; trailing 9-digit run hits US_SSN. Document the split so any
    // future change is visible.
    assert!(
        value.starts_with("12345678901234567890."),
        "integer prefix must survive PII walk verbatim: {value}"
    );
    assert!(
        value.contains("<US_SSN>") || value == "12345678901234567890.123456789",
        "trailing digits either match SSN recogniser or pass through verbatim: {value}"
    );
}

#[tokio::test]
async fn test_read_only_rejects_side_effecting_functions() {
    let writer = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);
    for query in [
        "DROP TABLE IF EXISTS ro_probe",
        "CREATE TABLE ro_probe (id int)",
        "CREATE OR REPLACE FUNCTION ro_probe_writer() RETURNS int LANGUAGE sql VOLATILE \
         AS $$ INSERT INTO ro_probe VALUES (1) RETURNING 1 $$",
        "DROP SEQUENCE IF EXISTS ro_probe_seq",
        "CREATE SEQUENCE ro_probe_seq",
        "CREATE OR REPLACE FUNCTION ro_probe_immutable() RETURNS bigint LANGUAGE plpgsql IMMUTABLE \
         AS $$ BEGIN RETURN nextval('ro_probe_seq'); END $$",
    ] {
        writer
            .write(query.into(), Some("app".into()))
            .await
            .unwrap_or_else(|e| panic!("{query}: {e:?}"));
    }

    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    for query in [
        "SELECT ro_probe_writer()",
        "SELECT set_config('transaction_read_only', 'off', true), ro_probe_writer()",
        "SELECT nextval('ro_probe_seq')",
        "SELECT lo_from_bytea(0, 'x'::bytea)",
    ] {
        let response = handler.read(query.into(), Some("app".into()), None, None).await;
        assert!(response.is_err(), "readQuery must reject {query:?}");
        let response = handler.explain(Some("app".into()), query.into(), true, None).await;
        assert!(response.is_err(), "explainQuery(analyze) must reject {query:?}");
    }
    // The planner constant-folds IMMUTABLE calls, so plain EXPLAIN runs them too.
    let response = handler
        .explain(Some("app".into()), "SELECT ro_probe_immutable()".into(), false, None)
        .await;
    assert!(response.is_err(), "explainQuery must reject a folded writing function");

    let rows = handler
        .read(
            "SELECT count(*) AS n FROM ro_probe".into(),
            Some("app".into()),
            None,
            None,
        )
        .await
        .expect("count ro_probe");
    assert_eq!(rows.rows[0]["n"], 0, "no row may be written");

    let rows = handler
        .read(
            "SELECT is_called FROM ro_probe_seq".into(),
            Some("app".into()),
            None,
            None,
        )
        .await
        .expect("read sequence");
    assert_eq!(rows.rows[0]["is_called"], false, "sequence must not advance");

    for query in [
        "DROP FUNCTION ro_probe_writer()",
        "DROP FUNCTION ro_probe_immutable()",
        "DROP TABLE ro_probe",
        "DROP SEQUENCE ro_probe_seq",
    ] {
        writer
            .write(query.into(), Some("app".into()))
            .await
            .unwrap_or_else(|e| panic!("{query}: {e:?}"));
    }
}

#[tokio::test]
async fn test_read_only_discards_session_settings() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    handler
        .read(
            "SELECT set_config('search_path', 'ro_probe_evil', false)".into(),
            Some("app".into()),
            None,
            None,
        )
        .await
        .expect("set_config is a read");

    for _ in 0..10 {
        let rows = handler
            .read(
                "SELECT current_setting('search_path') AS sp".into(),
                Some("app".into()),
                None,
                None,
            )
            .await
            .expect("read search_path");
        assert_ne!(rows.rows[0]["sp"], "ro_probe_evil", "session setting leaked onto pool");
    }
}

#[tokio::test]
async fn test_read_only_session_per_connection() {
    for (read_only, expected) in [(true, "on"), (false, "off")] {
        let handler = handler(read_only, false, database::Config::DEFAULT_PAGE_SIZE);
        for database in ["app", "analytics"] {
            let rows = handler
                .read(
                    "SELECT current_setting('default_transaction_read_only') AS ro".into(),
                    Some(database.into()),
                    None,
                    None,
                )
                .await
                .expect("read default_transaction_read_only");
            assert_eq!(
                rows.rows[0]["ro"], expected,
                "session read-only on {database} (read_only={read_only})"
            );
        }
    }
}

#[tokio::test]
async fn http_probes_answer_without_token() {
    probe::assert_ready(probe::backend_command("postgres", "postgres")).await;
}

#[tokio::test]
async fn http_readyz_fails_when_database_unreachable() {
    probe::assert_unready(probe::unreachable(probe::backend_command("postgres", "postgres"))).await;
}

#[tokio::test]
async fn test_write_query_reports_rows_affected() {
    let handler = handler(false, true, database::Config::DEFAULT_PAGE_SIZE);
    let db = Some("app".to_string());

    let insert = handler
        .write(
            "INSERT INTO users (name, email) VALUES ('Counter', 'counter1@test.com'), ('Counter', 'counter2@test.com')"
                .into(),
            db.clone(),
        )
        .await
        .unwrap();
    assert!(insert.rows.is_empty());
    assert_eq!(insert.rows_affected, 2);
    assert_eq!(
        insert.last_insert_id, None,
        "PostgreSQL reports generated keys via RETURNING"
    );

    let returning = handler
        .write(
            "UPDATE users SET name = 'Counted' WHERE email LIKE 'counter_@test.com' RETURNING id".into(),
            db.clone(),
        )
        .await
        .unwrap();
    assert_eq!(returning.rows.len(), 2);
    assert_eq!(returning.rows_affected, 2);

    let create = handler
        .write("CREATE TABLE counter_ddl (id INT PRIMARY KEY)".into(), db.clone())
        .await
        .unwrap();
    assert_eq!(create.rows_affected, 0);
    handler
        .write("DROP TABLE counter_ddl".into(), db.clone())
        .await
        .unwrap();

    let delete = handler
        .write("DELETE FROM users WHERE email LIKE 'counter_@test.com'".into(), db)
        .await
        .unwrap();
    assert_eq!(delete.rows_affected, 2);
}

fn handler_with_caps(max_cell_chars: usize, max_response_chars: usize, redact_privacy: bool) -> PostgresHandler {
    PostgresHandler::new(
        &database::Config {
            max_cell_chars,
            max_response_chars,
            ..base_db_config(false)
        },
        replace_privacy(redact_privacy).as_ref(),
    )
    .expect("handler builds")
}

#[tokio::test]
async fn read_query_cuts_long_cells_and_reports_truncation() {
    let handler = handler_with_caps(4, 0, false);
    let response = handler
        .read("SELECT 'abcdefghij' AS s".into(), Some("app".into()), None, None)
        .await
        .expect("read_query");
    assert_eq!(response.rows[0]["s"], "abcd…[truncated, 10 chars total]");
    assert!(response.truncation.truncated);
    assert_eq!(response.truncation.hint, Some(dbmcp_server::truncate::HINT));
}

#[tokio::test]
async fn read_query_response_cap_defers_dropped_rows_to_the_next_page() {
    // `{"id":N}` is 8 chars, so a 12-char budget fits one row per page.
    let handler = handler_with_caps(0, 12, false);
    let query = "SELECT id FROM users ORDER BY id";

    let first = handler
        .read(query.into(), Some("app".into()), None, None)
        .await
        .expect("read_query");
    assert_eq!(first.rows.len(), 1);
    assert!(first.truncation.truncated);
    assert!(first.next_cursor.is_some());

    let collected = collect_all_paged_read_query(&handler, query).await;
    let ids: Vec<i64> = collected.iter().map(|row| row["id"].as_i64().expect("id")).collect();
    assert_eq!(ids, vec![1, 2, 3], "capped pages must not lose rows");
}

#[tokio::test]
async fn read_query_response_cap_counts_unpaged_rows_it_drops() {
    // A non-`SELECT` cannot resume, so dropped rows are counted instead.
    let handler = handler_with_caps(0, 12, false);
    let response = handler
        .read("SHOW ALL".into(), Some("app".into()), None, None)
        .await
        .expect("read_query");
    assert_eq!(response.rows.len(), 1);
    assert!(response.truncation.truncated);
    assert!(response.next_cursor.is_none());
    assert!(response.truncation.rows_omitted.is_some_and(|omitted| omitted > 0));
}

#[tokio::test]
async fn write_query_response_cap_counts_returned_rows_it_drops() {
    let handler = handler_with_caps(0, 12, false);
    let response = handler
        .write(
            "UPDATE users SET name = name WHERE id IN (1, 2, 3) RETURNING id".into(),
            Some("app".into()),
        )
        .await
        .expect("write_query");
    assert_eq!(response.rows.len(), 1);
    assert_eq!(response.rows_affected, 3);
    assert!(response.truncation.truncated);
    assert_eq!(response.truncation.rows_omitted, Some(2));
}

#[tokio::test]
async fn read_query_redacts_before_cutting() {
    let handler = handler_with_caps(14, 0, true);
    let response = handler
        .read(
            "SELECT 'contact jane.doe@example.com now' AS msg".into(),
            Some("app".into()),
            None,
            None,
        )
        .await
        .expect("read_query");
    let msg = response.rows[0]["msg"].as_str().expect("msg is text");
    assert_eq!(msg, "contact <EMAIL…[truncated, 27 chars total]");
}

#[tokio::test]
async fn read_query_default_caps_leave_small_results_unchanged() {
    let handler = handler(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = handler
        .read("SELECT 'abc' AS s".into(), Some("app".into()), None, None)
        .await
        .expect("read_query");
    assert_eq!(response.rows[0]["s"], "abc");
    assert!(!response.truncation.truncated);
    assert!(response.truncation.hint.is_none());
}

/// Collected ids of `query` paged two rows at a time.
async fn collect_paged_ids(query: &str) -> Vec<i64> {
    let handler = handler(false, true, 2);
    collect_all_paged_read_query(&handler, query)
        .await
        .iter()
        .map(|row| row["id"].as_i64().expect("id is integer"))
        .collect()
}

#[tokio::test]
async fn test_read_query_pagination_keeps_order_by_desc_when_merged() {
    let ids = collect_paged_ids("SELECT id FROM users ORDER BY id DESC").await;
    assert_eq!(ids, vec![3, 2, 1]);
}

#[tokio::test]
async fn test_read_query_pagination_keeps_order_by_desc_when_skipped() {
    // `FETCH FIRST` is a `Skip` shape.
    let ids = collect_paged_ids("SELECT id FROM users ORDER BY id DESC FETCH FIRST 100 ROWS ONLY").await;
    assert_eq!(ids, vec![3, 2, 1]);
}

/// Pages through `query`, whose two output columns are both named `id`.
async fn assert_duplicate_names_page(query: &str) {
    let handler = handler(false, true, 2);
    let rows = collect_all_paged_read_query(&handler, query).await;
    assert_eq!(rows.len(), 3, "input = {query:?}");
    for row in &rows {
        let keys: Vec<&String> = row.as_object().expect("row is an object").keys().collect();
        assert_eq!(keys, ["id"], "input = {query:?}");
    }
}

#[tokio::test]
async fn test_read_query_pagination_duplicate_names_when_merged() {
    assert_duplicate_names_page("SELECT id, name AS id FROM users ORDER BY users.id").await;
}

#[tokio::test]
async fn test_read_query_pagination_duplicate_names_when_skipped() {
    assert_duplicate_names_page("SELECT id, name AS id FROM users ORDER BY users.id FETCH FIRST 100 ROWS ONLY").await;
}

/// Five rows that fail at the fourth. `10 / (4 - g)` divides by zero at `g = 4`.
const LATE_ERROR: &str = "SELECT g, 10 / (4 - g) AS v FROM generate_series(1, 5) AS g";

#[tokio::test]
async fn test_read_query_pagination_late_error_fails_skipped_page() {
    let handler = handler(false, true, 2);
    let result = handler
        .read(
            format!("{LATE_ERROR} FETCH FIRST 100 ROWS ONLY"),
            Some("app".into()),
            None,
            None,
        )
        .await;
    assert!(result.is_err(), "a skipped page reads the whole result: {result:?}");
}

#[tokio::test]
async fn test_read_query_pagination_late_error_spares_merged_first_page() {
    let handler = handler(false, true, 2);
    let response = handler
        .read(format!("{LATE_ERROR} LIMIT 100"), Some("app".into()), None, None)
        .await
        .expect("a merged first page stops before the failing row");
    assert_eq!(response.rows.len(), 2);
    assert!(response.next_cursor.is_some());
}

// Column rules (`privacy.rules`)

fn column_rule(
    schema: &str,
    table: &str,
    column: &str,
    entity: &'static str,
    operator: privacy::Operator,
) -> privacy::ColumnRule {
    privacy::ColumnRule {
        name: format!("{schema}_{table}_{column}"),
        item: 0,
        key: ["app", schema, table, column].map(|segment| Segment::Exact(segment.into())),
        entity: entity.parse().expect("known entity"),
        operator,
    }
}

/// The rules [`handler_with_rules`] uses: hash e-mails (`users`, `invoices`,
/// the `policy_hashed*` tables, the `policy_cascade_*` children's `k`), mask phones, redact SSNs, and replace card numbers.
fn standard_rules() -> Vec<privacy::ColumnRule> {
    vec![
        column_rule("public", "users", "email", "EMAIL_ADDRESS", privacy::Operator::Hash),
        column_rule(
            "public",
            "invoices",
            "billing_email",
            "EMAIL_ADDRESS",
            privacy::Operator::Hash,
        ),
        column_rule("public", "users", "phone", "PHONE_NUMBER", privacy::Operator::Mask),
        column_rule("public", "users", "ssn", "US_SSN", privacy::Operator::Redact),
        column_rule(
            "public",
            "users",
            "credit_card",
            "CREDIT_CARD",
            privacy::Operator::Replace,
        ),
        column_rule("public", "users", "phone", "PHONE_NUMBER", privacy::Operator::Mask),
        column_rule("public", "users", "ssn", "US_SSN", privacy::Operator::Redact),
        column_rule(
            "public",
            "users",
            "credit_card",
            "CREDIT_CARD",
            privacy::Operator::Replace,
        ),
        column_rule(
            "public",
            "policy_hashed",
            "email",
            "EMAIL_ADDRESS",
            privacy::Operator::Hash,
        ),
        column_rule(
            "public",
            "policy_hashed_copy",
            "email",
            "EMAIL_ADDRESS",
            privacy::Operator::Hash,
        ),
        column_rule(
            "public",
            "policy_hashed_default",
            "email",
            "EMAIL_ADDRESS",
            privacy::Operator::Hash,
        ),
        column_rule(
            "public",
            "policy_hashed_generated",
            "email",
            "EMAIL_ADDRESS",
            privacy::Operator::Hash,
        ),
        column_rule(
            "public",
            "policy_cascade_child",
            "k",
            "EMAIL_ADDRESS",
            privacy::Operator::Hash,
        ),
        column_rule(
            "public",
            "policy_cascade_default",
            "k",
            "EMAIL_ADDRESS",
            privacy::Operator::Hash,
        ),
        column_rule("public", "policy_json", "doc", "EMAIL_ADDRESS", privacy::Operator::Hash),
        column_rule(
            "public",
            "policy_hashed_trigger",
            "email",
            "EMAIL_ADDRESS",
            privacy::Operator::Hash,
        ),
        column_rule(
            "public",
            "policy_masked",
            "phone",
            "PHONE_NUMBER",
            privacy::Operator::Mask,
        ),
        column_rule(
            "public",
            "policy_masked",
            "note",
            "PHONE_NUMBER",
            privacy::Operator::Mask,
        ),
        column_rule(
            "public",
            "policy_masked_copy",
            "phone",
            "PHONE_NUMBER",
            privacy::Operator::Mask,
        ),
    ]
}

/// A handler connected as `user` (the default user when `None`) under `rules`.
fn ruled_handler(user: Option<&str>, page_size: u16, rules: Vec<privacy::ColumnRule>) -> PostgresHandler {
    let base = base_db_config(false);
    PostgresHandler::new(
        &database::Config {
            page_size,
            user: user.map_or(base.user.clone(), Into::into),
            ..base
        },
        Some(&privacy::Config {
            key: Some(PRIVACY_TEST_KEY.into()),
            rules,
            ..privacy::Config::default()
        }),
    )
    .expect("handler builds")
}

fn handler_with_rules(page_size: u16) -> PostgresHandler {
    ruled_handler(None, page_size, standard_rules())
}

async fn ruled_read(handler: &PostgresHandler, query: &str) -> Result<Vec<Value>, ToolError> {
    handler
        .read(query.into(), None, None, None)
        .await
        .map(|response| response.rows)
}

async fn ruled_refusal(handler: &PostgresHandler, query: &str) -> String {
    ruled_read(handler, query).await.expect_err(query).to_string()
}

fn is_email_token(value: &Value) -> bool {
    value.as_str().is_some_and(|v| v.starts_with("<EMAIL_ADDRESS_"))
}

#[tokio::test]
async fn column_rules_rewrite_each_operator_whole() {
    let handler = handler_with_rules(100);
    let rows = ruled_read(
        &handler,
        "SELECT name, email, phone, ssn, credit_card FROM users WHERE id = 1",
    )
    .await
    .expect("read");
    let row = &rows[0];
    assert_eq!(row["name"], "Alice Johnson");
    assert!(is_email_token(&row["email"]), "{row}");
    assert_ne!(row["phone"], "+14155552671", "{row}");
    assert_ne!(row["ssn"], "078-05-1123", "{row}");
    assert_eq!(row["credit_card"], "<CREDIT_CARD>", "{row}");
}

#[tokio::test]
async fn column_rules_keys_follow_select_order() {
    let handler = handler_with_rules(100);
    let rows = ruled_read(&handler, "SELECT phone, name, email FROM users WHERE id = 1")
        .await
        .expect("read");
    assert_eq!(keys(&rows[0]), ["phone", "name", "email"]);
}

#[tokio::test]
async fn column_rules_apply_to_star_and_keep_nulls() {
    let handler = handler_with_rules(100);
    let rows = ruled_read(&handler, "SELECT * FROM users WHERE id = 2")
        .await
        .expect("read");
    assert!(is_email_token(&rows[0]["email"]), "{}", rows[0]);
    assert_eq!(rows[0]["ssn"], Value::Null);
}

#[tokio::test]
async fn column_rules_follow_star_order_over_natural_joins() {
    // PostgreSQL puts the NATURAL keys first, in the left side's order.
    let handler = handler_with_rules(100);
    let query = "SELECT NULL AS a, NULL AS b, NULL AS c WHERE false UNION ALL \
                 SELECT * FROM (SELECT credit_card, name, id FROM users WHERE id = 1) l \
                 NATURAL JOIN (SELECT id, name FROM users WHERE id = 1) r";
    let rows = ruled_read(&handler, query).await.expect(query);
    rows::assert_cells(
        query,
        &rows,
        &[
            Value::from("Alice Johnson"),
            Value::from(1),
            Value::from("<CREDIT_CARD>"),
        ],
    );
}

#[tokio::test]
async fn column_rules_hash_the_same_value_to_the_same_token_across_tables() {
    let handler = handler_with_rules(100);
    let users = ruled_read(&handler, "SELECT email FROM users WHERE id = 1")
        .await
        .expect("users");
    let invoices = ruled_read(&handler, "SELECT billing_email FROM invoices WHERE user_id = 1")
        .await
        .expect("invoices");
    assert!(is_email_token(&users[0]["email"]));
    assert_eq!(users[0]["email"], invoices[0]["billing_email"]);
}

#[tokio::test]
async fn column_rules_hash_one_json_document_to_one_token_in_any_key_order() {
    let handler = handler_with_rules(100);
    let rows = ruled_read(&handler, "SELECT doc FROM policy_json ORDER BY id")
        .await
        .expect("policy_json");
    rows::assert_json_doc_tokens(&rows);
}

#[tokio::test]
async fn column_rules_hash_token_differs_from_a_literal_hashed_by_global_detection() {
    let handler = handler_with_rules(100);
    let stored = ruled_read(&handler, "SELECT email FROM users WHERE id = 1")
        .await
        .expect("stored")[0]["email"]
        .clone();
    let guess = ruled_read(&handler, "SELECT 'alice@example.com' AS g")
        .await
        .expect("guess")[0]["g"]
        .clone();
    assert!(is_email_token(&stored), "{stored}");
    assert!(is_email_token(&guess), "{guess}");
    assert_ne!(stored, guess, "a chosen literal must not reproduce a rule token");
}

#[tokio::test]
async fn column_rules_read_values_a_query_computes_as_the_placeholder() {
    let handler = handler_with_rules(100);
    let stored = ruled_read(&handler, "SELECT email FROM users WHERE id = 1")
        .await
        .expect("stored")[0]["email"]
        .clone();
    assert!(is_email_token(&stored), "{stored}");
    for guess in ["CASE WHEN email IS NULL THEN 'alice@example.com' ELSE 'alice@example.com' END"] {
        let query = format!("SELECT {guess} AS e FROM users WHERE id = 1");
        let rows = ruled_read(&handler, &query).await.expect(&query);
        assert_eq!(rows[0]["e"], "<EMAIL_ADDRESS>", "{query}");
        assert_ne!(rows[0]["e"], stored, "{query}");
    }
}

#[tokio::test]
async fn column_rules_read_min_and_max_as_the_placeholder() {
    let handler = handler_with_rules(100);
    let rows = ruled_read(&handler, "SELECT MIN(email) AS lo, MAX(email) AS hi FROM users")
        .await
        .expect("aggregates");
    assert_eq!(rows[0]["lo"], "<EMAIL_ADDRESS>", "{}", rows[0]);
    assert_eq!(rows[0]["hi"], "<EMAIL_ADDRESS>", "{}", rows[0]);
}

#[tokio::test]
async fn column_rules_read_select_list_conditions_as_the_placeholder() {
    let handler = handler_with_rules(100);
    for (expression, placeholder) in [
        (
            "CASE WHEN email LIKE '%@example.com' THEN NULL ELSE 1 END",
            "<EMAIL_ADDRESS>",
        ),
        ("CASE WHEN ssn LIKE '078%' THEN NULL ELSE 1 END", "<US_SSN>"),
        ("CASE WHEN credit_card LIKE '4%' THEN NULL ELSE 1 END", "<CREDIT_CARD>"),
        ("CASE WHEN phone LIKE '+1%' THEN 'yes' ELSE 'n' END", "<PHONE_NUMBER>"),
        (
            "CASE WHEN char_length(phone) > 12 THEN 'aaaaaaaaaa' ELSE 'a' END",
            "<PHONE_NUMBER>",
        ),
        (
            "CASE WHEN email LIKE 'a%' THEN 'x@example.com' ELSE 'y@example.com' END",
            "<EMAIL_ADDRESS>",
        ),
        ("left(email, 1) = 'a'", "<EMAIL_ADDRESS>"),
    ] {
        let query = format!("SELECT {expression} AS p FROM users");
        let rows = ruled_read(&handler, &query).await.expect(&query);
        assert!(!rows.is_empty(), "{query}");
        for row in &rows {
            assert_eq!(row["p"], placeholder, "{query}: {row}");
        }
    }
}

#[tokio::test]
async fn column_rules_refuse_row_counts_that_compare_or_multiply_ruled_values() {
    let handler = handler_with_rules(100);
    for (query, role) in [
        (
            "SELECT ssn FROM users WHERE id = 1 UNION SELECT '078-05-1123'",
            "DISTINCT or a set operation",
        ),
        ("SELECT DISTINCT ssn FROM users", "DISTINCT or a set operation"),
        (
            "SELECT count(*) AS n FROM (SELECT DISTINCT CASE WHEN ssn LIKE '0%' THEN 1 ELSE 2 END AS p FROM users) d",
            "DISTINCT or a set operation",
        ),
        (
            "SELECT generate_series(1, ascii(ssn)) AS n FROM users WHERE id = 1",
            "a set-returning function",
        ),
    ] {
        let refusal = ruled_refusal(&handler, query).await;
        assert!(
            refusal.contains(&format!("(ruled) used in {role}")),
            "{query}: {refusal}"
        );
    }
    let query = "SELECT DISTINCT name FROM users WHERE id = 1 UNION SELECT 'x'";
    assert_eq!(ruled_read(&handler, query).await.expect(query).len(), 2);
}

#[tokio::test]
async fn column_rules_keep_hash_on_bare_columns_through_views_ctes_and_unions() {
    let handler = handler_with_rules(100);
    let stored = ruled_read(&handler, "SELECT email FROM users WHERE id = 1")
        .await
        .expect("stored")[0]["email"]
        .clone();
    assert!(is_email_token(&stored), "{stored}");
    for query in [
        "SELECT email FROM user_emails WHERE id = 1",
        "WITH c AS (SELECT id, email FROM users) SELECT email FROM c WHERE id = 1",
    ] {
        let rows = ruled_read(&handler, query).await.expect(query);
        assert_eq!(rows[0]["email"], stored, "{query}");
    }
    let query = "SELECT email FROM users WHERE id = 1 UNION ALL SELECT NULL";
    let rows = ruled_read(&handler, query).await.expect(query);
    let mut emails: Vec<&Value> = rows.iter().map(|row| &row["email"]).collect();
    emails.sort_by_key(|email| email.is_null());
    assert_eq!(emails, [&stored, &Value::Null], "{query}");
}

#[tokio::test]
async fn column_rules_follow_views_and_refuse_ruled_view_bodies() {
    let handler = handler_with_rules(100);
    let rows = ruled_read(&handler, "SELECT email FROM user_emails WHERE id = 1")
        .await
        .expect("view");
    assert!(is_email_token(&rows[0]["email"]), "{}", rows[0]);
    let refusal = ruled_refusal(&handler, "SELECT id FROM users_with_ssn").await;
    assert!(refusal.contains("users_with_ssn"), "{refusal}");
}

#[tokio::test]
async fn column_rules_refuse_ruled_columns_outside_the_output() {
    let handler = handler_with_rules(100);
    for query in [
        "SELECT id FROM users WHERE email = 'alice@example.com'",
        "SELECT u.id FROM users u JOIN invoices i ON i.billing_email = u.email",
        "SELECT count(*) FROM users GROUP BY email",
        "SELECT id FROM users ORDER BY ssn",
    ] {
        let refusal = ruled_refusal(&handler, query).await;
        assert!(refusal.contains("(ruled) used in"), "{query}: {refusal}");
    }
}

#[tokio::test]
async fn column_rules_refuse_conflicting_rules_in_one_column() {
    let handler = handler_with_rules(100);
    let refusal = ruled_refusal(&handler, "SELECT email || phone AS contact FROM users").await;
    assert!(refusal.contains("conflicting"), "{refusal}");
}

#[tokio::test]
async fn column_rules_refuse_unknown_functions() {
    let handler = handler_with_rules(100);
    for query in [
        "SELECT no_such_function(name) FROM users",
        "SELECT set_config('x.y', email, true) FROM users",
    ] {
        let refusal = ruled_refusal(&handler, query).await;
        assert!(refusal.contains("column policy"), "{query}: {refusal}");
    }
}

#[tokio::test]
async fn column_rules_refuse_optimizer_hint_comments() {
    let handler = handler_with_rules(100);
    for query in [
        "SELECT /*+ IndexOnlyScan(users) */ id FROM users",
        "SELECT id /*+ IndexOnlyScan(users) */ FROM users",
        "SELECT id FROM users --+ SeqScan(users)",
    ] {
        let refusal = ruled_refusal(&handler, query).await;
        assert!(
            refusal.contains("column policy: statement could not be analyzed (unsupported SQL)"),
            "{query}: {refusal}"
        );
    }
}

#[tokio::test]
async fn column_rules_deny_relations_missing_from_the_server() {
    let handler = handler_with_rules(100);
    let refusal = ruled_refusal(&handler, "SELECT * FROM pg_stat_statements").await;
    assert!(
        refusal.contains(r#"column policy: relation "pg_stat_statements" is denied"#),
        "{refusal}"
    );
}

#[tokio::test]
async fn column_rules_explain_ruled_relations_returns_pruned_plan() {
    let handler = handler_with_rules(100);
    let response = handler
        .explain(None, "SELECT email FROM users WHERE id = 1".into(), false, None)
        .await
        .expect("ruled explain");
    let plan = &response.rows[0]["QUERY PLAN"];
    assert_eq!(plan[0]["Plan"]["Relation Name"], "users", "{plan}");
    for key in ["Filter", "Index Cond", "Output"] {
        assert!(!has_key(plan, key), "{key} in {plan}");
    }
}

#[tokio::test]
async fn column_rules_refuse_explain_analyze_of_ruled_relations() {
    let handler = handler_with_rules(100);
    let error = handler
        .explain(None, "SELECT email FROM users WHERE id = 1".into(), true, None)
        .await
        .expect_err("ruled analyze");
    assert!(error.to_string().contains("explain without ANALYZE"), "{error}");
}

#[tokio::test]
async fn column_rules_refuse_read_query_explain_of_ruled_relations_in_other_forms() {
    let handler = handler_with_rules(100);
    for query in [
        "EXPLAIN SELECT email FROM users",
        "EXPLAIN (VERBOSE, FORMAT JSON) SELECT email FROM users",
    ] {
        let error = ruled_refusal(&handler, query).await;
        assert!(error.contains("use the explain tool"), "{query}: {error}");
    }
    let error = ruled_refusal(&handler, "EXPLAIN (ANALYZE, FORMAT JSON) SELECT email FROM users").await;
    assert!(error.contains("explain without ANALYZE"), "{error}");
}

#[tokio::test]
async fn column_rules_read_query_json_explain_of_ruled_relations_returns_pruned_plan() {
    let handler = handler_with_rules(100);
    let rows = ruled_read(&handler, "EXPLAIN (FORMAT JSON) SELECT email FROM users WHERE id = 1")
        .await
        .expect("ruled explain");
    let plan = &rows[0]["QUERY PLAN"];
    assert_eq!(plan[0]["Plan"]["Relation Name"], "users", "{plan}");
    for key in ["Filter", "Index Cond", "Output"] {
        assert!(!has_key(plan, key), "{key} in {plan}");
    }
}

#[tokio::test]
async fn column_rules_refuse_explaining_ruled_columns_in_conditions() {
    let handler = handler_with_rules(100);
    let error = handler
        .explain(None, "SELECT id FROM users WHERE email = 'x'".into(), false, None)
        .await
        .expect_err("ruled condition");
    assert!(error.to_string().contains("column policy"), "{error}");
    assert!(error.to_string().contains("WHERE"), "{error}");
}

#[tokio::test]
async fn column_rules_leave_unruled_explain_plans_whole() {
    let handler = handler_with_rules(100);
    let response = handler
        .explain(None, "SELECT note FROM audit WHERE note = 'x'".into(), false, None)
        .await
        .expect("unruled explain");
    let plan = &response.rows[0]["QUERY PLAN"];
    assert!(has_key(plan, "Filter"), "{plan}");
}

/// Whether `key` appears in any object at any depth of `value`.
fn has_key(value: &Value, key: &str) -> bool {
    match value {
        Value::Object(map) => map.contains_key(key) || map.values().any(|v| has_key(v, key)),
        Value::Array(items) => items.iter().any(|v| has_key(v, key)),
        _ => false,
    }
}

#[tokio::test]
async fn column_rules_refuse_laundering_writes() {
    let handler = handler_with_rules(100);
    let error = handler
        .write("INSERT INTO audit (note) SELECT email FROM users".into(), None)
        .await
        .expect_err("laundering");
    assert!(error.to_string().contains("column policy"), "{error}");
    let rows = ruled_read(&handler, "SELECT count(*) AS n FROM audit")
        .await
        .expect("count");
    assert_eq!(rows[0]["n"], 2);
}

#[tokio::test]
async fn column_rules_redact_returning_rows() {
    let handler = handler_with_rules(100);
    let response = handler
        .write(
            "UPDATE policy_hashed SET email = email WHERE id = 2 RETURNING id, email".into(),
            None,
        )
        .await
        .expect("update");
    assert_eq!(response.rows_affected, 1);
    assert!(is_email_token(&response.rows[0]["email"]), "{}", response.rows[0]);
}

async fn ruled_write(handler: &PostgresHandler, query: &str) -> Result<u64, ToolError> {
    handler
        .write(query.into(), None)
        .await
        .map(|response| response.rows_affected)
}

#[tokio::test]
async fn column_rules_wildcard_keys_match_across_schemas_and_refuse_writes() {
    let handler = ruled_handler(
        None,
        100,
        vec![privacy::ColumnRule {
            name: "ids".into(),
            item: 0,
            key: parse("*.*.*.*_id", '.')
                .expect("valid key")
                .remove(0)
                .try_into()
                .expect("four segments"),
            entity: "EMAIL_ADDRESS".parse().expect("known entity"),
            operator: privacy::Operator::Hash,
        }],
    );
    let rows = ruled_read(
        &handler,
        "SELECT p.user_id, s.id FROM posts p, shadow.users s WHERE p.id = 1 AND s.id = 1",
    )
    .await
    .expect("read");
    assert!(is_email_token(&rows[0]["user_id"]), "{}", rows[0]);
    assert_eq!(rows[0]["id"], 1, "{}", rows[0]);
    let error = ruled_write(&handler, "INSERT INTO posts (user_id, title) VALUES (1, 'wildcard')")
        .await
        .expect_err("refused");
    assert!(error.to_string().contains("wildcard"), "{error}");
}

#[tokio::test]
async fn column_rules_wildcard_keys_rule_tables_without_a_matching_column() {
    // A column added after the catalog read must not leave the table unruled.
    let handler = ruled_handler(
        None,
        100,
        vec![privacy::ColumnRule {
            name: "ssn".into(),
            item: 0,
            key: parse("*.*.audit.*_ssn", '.')
                .expect("valid key")
                .remove(0)
                .try_into()
                .expect("four segments"),
            entity: "US_SSN".parse().expect("known entity"),
            operator: privacy::Operator::Mask,
        }],
    );
    let refusal = ruled_refusal(&handler, "SELECT a FROM audit a WHERE id = 1").await;
    assert!(refusal.contains("column policy"), "{refusal}");
    let rows = ruled_read(&handler, "SELECT u FROM users u WHERE id = 1")
        .await
        .expect("unmatched table");
    assert_eq!(rows.len(), 1);
}

/// Counts the rows of `table` whose `id` is `id`.
async fn count_id(handler: &PostgresHandler, table: &str, id: i64) -> Value {
    let query = format!("SELECT count(*) AS n FROM {table} WHERE id = {id}");
    ruled_read(handler, &query).await.expect(&query)[0]["n"].clone()
}

/// The token `SELECT email FROM <table> WHERE id = <id>` reads.
async fn stored_token(handler: &PostgresHandler, table: &str, id: i64) -> Value {
    let query = format!("SELECT email FROM {table} WHERE id = {id}");
    ruled_read(handler, &query).await.expect(&query)[0]["email"].clone()
}

#[tokio::test]
async fn column_rules_refuse_chosen_values_in_hashed_columns() {
    let handler = handler_with_rules(100);
    let before = stored_token(&handler, "policy_hashed", 1).await;
    for query in [
        "INSERT INTO policy_hashed (id, email) VALUES (900, 'x@example.com')",
        "INSERT INTO policy_hashed (id, email) SELECT 900, name FROM users WHERE id = 1",
        "UPDATE policy_hashed SET email = 'x@example.com' WHERE id = 1",
        // `excluded` holds what the server filled in for an unwritten column.
        "INSERT INTO policy_hashed (email) VALUES (NULL) \
         ON CONFLICT (id) DO UPDATE SET email = excluded.id",
        "INSERT INTO policy_hashed (id, email) VALUES (1, NULL) \
         ON CONFLICT (id) DO UPDATE SET email = 'x@example.com'",
    ] {
        let error = ruled_write(&handler, query).await.expect_err(query);
        assert!(
            error.to_string().contains(
                r#"column "public.policy_hashed.email" is hashed and only takes copies of columns hashed the same way, or NULL"#
            ),
            "{query}: {error}"
        );
    }
    assert_eq!(count_id(&handler, "policy_hashed", 900).await, 0);
    assert_eq!(stored_token(&handler, "policy_hashed", 1).await, before);
}

#[tokio::test]
async fn column_rules_refuse_derived_copies_into_hashed_columns() {
    let handler = handler_with_rules(100);
    let query = "INSERT INTO policy_hashed_copy (id, email) SELECT 900, lower(email) FROM policy_hashed WHERE id = 1";
    let error = ruled_write(&handler, query).await.expect_err(query);
    assert!(
        error
            .to_string()
            .contains("would weaken the rules of its source columns"),
        "{error}"
    );
    assert_eq!(count_id(&handler, "policy_hashed_copy", 900).await, 0);
}

/// The values of `<table>.<column>`, ordered by `id`.
async fn masked_rows(handler: &PostgresHandler, table: &str, column: &str) -> Vec<Value> {
    let query = format!("SELECT {column} FROM {table} ORDER BY id");
    let rows = ruled_read(handler, &query).await.expect(&query);
    rows.into_iter().map(|row| row[column].clone()).collect()
}

#[tokio::test]
async fn column_rules_refuse_derived_writes_into_same_ruled_columns() {
    let handler = handler_with_rules(100);
    let notes = masked_rows(&handler, "policy_masked", "note").await;
    for query in [
        "INSERT INTO policy_masked_copy (id, phone) SELECT id + 900, CASE WHEN phone LIKE '+1%' THEN NULL ELSE '1' END FROM policy_masked",
        "UPDATE policy_masked SET note = CASE WHEN phone LIKE '+1%' THEN NULL ELSE 'x' END",
    ] {
        let error = ruled_write(&handler, query).await.expect_err(query);
        assert!(
            error
                .to_string()
                .contains("would weaken the rules of its source columns"),
            "{query}: {error}"
        );
    }
    assert_eq!(count_id(&handler, "policy_masked_copy", 901).await, 0);
    assert_eq!(count_id(&handler, "policy_masked_copy", 902).await, 0);
    assert_eq!(masked_rows(&handler, "policy_masked", "note").await, notes);

    let query = "INSERT INTO policy_masked_copy (id, phone) SELECT id + 910, phone FROM policy_masked";
    assert_eq!(ruled_write(&handler, query).await.expect(query), 2);
    assert_eq!(
        masked_rows(&handler, "policy_masked_copy", "phone").await,
        masked_rows(&handler, "policy_masked", "phone").await
    );
    let query = "DELETE FROM policy_masked_copy WHERE id > 900";
    assert_eq!(ruled_write(&handler, query).await.expect(query), 2);
}

#[tokio::test]
async fn column_rules_refuse_writes_the_database_fills_into_hashed_columns() {
    let handler = handler_with_rules(100);
    for (table, query) in [
        (
            "policy_hashed_default",
            "INSERT INTO policy_hashed_default (id) VALUES (900)",
        ),
        (
            "policy_hashed_default",
            "INSERT INTO policy_hashed_default (id, email) VALUES (900, DEFAULT)",
        ),
        (
            "policy_hashed_generated",
            "INSERT INTO policy_hashed_generated (id, name) VALUES (900, 'x')",
        ),
        (
            "policy_hashed_generated",
            "UPDATE policy_hashed_generated SET name = 'x' WHERE id = 900",
        ),
    ] {
        let error = ruled_write(&handler, query).await.expect_err(query);
        assert!(
            error.to_string().contains(&format!(
                r#"column "public.{table}.email" is hashed and filled by the database, so this write is refused"#
            )),
            "{query}: {error}"
        );
        assert_eq!(count_id(&handler, table, 900).await, 0, "{query}");
    }
}

/// Counts the rows of `policy_cascade_parent` whose `k` is `k`.
async fn count_parent(handler: &PostgresHandler, k: &str) -> Value {
    let query = format!("SELECT count(*) AS n FROM policy_cascade_parent WHERE k = '{k}'");
    ruled_read(handler, &query).await.expect(&query)[0]["n"].clone()
}

#[tokio::test]
async fn column_rules_refuse_writes_cascades_or_triggers_could_steer_into_hashed_columns() {
    let handler = handler_with_rules(100);
    let child = stored_k(&handler, "policy_cascade_child").await;
    let default = stored_k(&handler, "policy_cascade_default").await;
    for (query, refusal) in [
        (
            "UPDATE policy_cascade_parent SET k = 'y@example.com' WHERE k = 'alice@example.com'",
            r#"column "public.policy_cascade_child.k" is hashed and filled by the database, so this write is refused"#,
        ),
        (
            "UPDATE policy_cascade_parent SET j = 'b' WHERE j = 'a'",
            r#"column "public.policy_cascade_default.k" is hashed and filled by the database, so this write is refused"#,
        ),
        (
            "DELETE FROM policy_cascade_parent WHERE k = 'alice@example.com'",
            r#"relation "public.policy_hashed_trigger" has triggers or rules, which may fill hashed columns, so writes to it are refused"#,
        ),
        (
            "INSERT INTO policy_hashed_trigger (id, email) VALUES (900, NULL)",
            r#"relation "public.policy_hashed_trigger" has triggers or rules, which may fill hashed columns, so writes to it are refused"#,
        ),
    ] {
        let error = ruled_write(&handler, query).await.expect_err(query);
        assert!(error.to_string().contains(refusal), "{query}: {error}");
    }
    assert_eq!(count_parent(&handler, "alice@example.com").await, 1);
    assert_eq!(stored_k(&handler, "policy_cascade_child").await, child);
    assert_eq!(stored_k(&handler, "policy_cascade_default").await, default);
    assert_eq!(count_id(&handler, "policy_hashed_trigger", 900).await, 0);
}

/// The token `SELECT k FROM <table> WHERE id = 1` reads.
async fn stored_k(handler: &PostgresHandler, table: &str) -> Value {
    let query = format!("SELECT k FROM {table} WHERE id = 1");
    let token = ruled_read(handler, &query).await.expect(&query)[0]["k"].clone();
    assert!(is_email_token(&token), "{token}");
    token
}

#[tokio::test]
async fn column_rules_allow_same_hash_copies_nulls_and_omitted_hashed_columns() {
    let handler = handler_with_rules(100);
    for query in [
        "INSERT INTO policy_hashed_copy (id, email) SELECT 910, email FROM policy_hashed WHERE id = 1",
        "INSERT INTO policy_hashed (id, email) VALUES (911, NULL)",
        "INSERT INTO policy_hashed (id) VALUES (912)",
        "INSERT INTO policy_hashed (id, email) VALUES (913, DEFAULT)",
    ] {
        assert_eq!(ruled_write(&handler, query).await.expect(query), 1, "{query}");
    }
    let copied = stored_token(&handler, "policy_hashed_copy", 910).await;
    assert!(is_email_token(&copied), "{copied}");
    assert_eq!(copied, stored_token(&handler, "policy_hashed", 1).await);
    for id in [911, 912, 913] {
        assert_eq!(stored_token(&handler, "policy_hashed", id).await, Value::Null);
    }
    for query in [
        "DELETE FROM policy_hashed_generated WHERE id = 910",
        "DELETE FROM policy_hashed_copy WHERE id = 910",
        "DELETE FROM policy_hashed WHERE id IN (911, 912, 913)",
    ] {
        ruled_write(&handler, query).await.expect(query);
    }
}

#[tokio::test]
async fn column_rules_keep_positions_across_pages() {
    let handler = handler_with_rules(2);
    let query = "SELECT id, email FROM users ORDER BY id";
    let first = handler.read(query.into(), None, None, None).await.expect("first page");
    assert_eq!(first.rows.len(), 2);
    assert!(first.rows.iter().all(|row| is_email_token(&row["email"])));
    let second = handler
        .read(query.into(), None, first.next_cursor, None)
        .await
        .expect("second page");
    assert!(!second.rows.is_empty());
    assert!(second.rows.iter().all(|row| is_email_token(&row["email"])));
    assert_ne!(first.rows[0]["id"], second.rows[0]["id"]);
}

#[tokio::test]
async fn column_rules_withhold_value_echoing_errors() {
    let handler = handler_with_rules(100);
    for query in [
        "SELECT email::int AS x FROM users",
        "SELECT email::regclass AS x FROM users",
        // Three parts read as a cross-database reference: `0A000` quotes the value.
        "SELECT ('x.' || email)::regclass AS x FROM users",
        // `54000` is withheld whole: `tsvector` and `tsquery` input quote the whole input or its byte count.
        "SELECT repeat(email, 1000000000) AS x FROM users",
    ] {
        let refusal = ruled_refusal(&handler, query).await;
        assert!(refusal.contains("withheld"), "{query}: {refusal}");
        assert!(!refusal.contains("@example.com"), "{query}: {refusal}");
    }
}

#[tokio::test]
async fn column_rules_refuse_casts_to_value_echoing_types() {
    let handler = handler_with_rules(100);
    for (query, name) in [
        (
            "SELECT CAST(repeat('a', 2047 + ascii(email)) AS tsvector) AS x FROM users",
            "tsvector",
        ),
        (
            "SELECT (repeat('x', 2100) || email)::tsquery AS x FROM users",
            "tsquery",
        ),
        ("SELECT email::pg_catalog.tsquery AS x FROM users", "pg_catalog.tsquery"),
    ] {
        let refusal = ruled_refusal(&handler, query).await;
        assert!(
            refusal.contains(&format!("type \"{name}\" is not a known built-in")),
            "{query}: {refusal}"
        );
    }
}

#[tokio::test]
async fn column_rules_refuse_toast_relations() {
    let handler = handler_with_rules(100);
    let rows = ruled_read(
        &handler,
        "SELECT reltoastrelid::regclass::text AS toast FROM pg_class \
         WHERE relname = 'users' AND relnamespace = 'public'::regnamespace",
    )
    .await
    .expect("toast name");
    let toast = rows[0]["toast"].as_str().expect("users has a TOAST table");
    let refusal = ruled_refusal(&handler, &format!("SELECT chunk_data FROM {toast}")).await;
    assert!(refusal.contains("column policy"), "{refusal}");
}

#[tokio::test]
async fn column_rules_run_concurrent_index_statements() {
    let handler = handler_with_rules(100);
    for query in [
        "CREATE INDEX CONCURRENTLY policy_audit_note ON audit (note)",
        "DROP INDEX policy_audit_note",
    ] {
        handler.write(query.into(), None).await.expect(query);
    }
}

#[tokio::test]
async fn column_rules_replace_and_drop_views() {
    let handler = handler_with_rules(100);
    for query in [
        "CREATE VIEW policy_audit_view AS SELECT id FROM audit",
        "CREATE OR REPLACE VIEW policy_audit_view AS SELECT id, note FROM audit",
        "DROP VIEW policy_audit_view",
    ] {
        handler.write(query.into(), None).await.expect(query);
    }
}

#[tokio::test]
async fn column_rules_check_whole_row_references() {
    let handler = handler_with_rules(100);
    let rows = ruled_read(&handler, "SELECT a FROM audit a WHERE id = 1")
        .await
        .expect("unruled whole row");
    assert_eq!(rows.len(), 1);
    let refusal = ruled_refusal(&handler, "SELECT u FROM users u WHERE id = 1").await;
    assert!(refusal.contains("column policy"), "{refusal}");
    assert!(!refusal.contains("@example.com"), "{refusal}");
}

#[tokio::test]
async fn column_rules_refuse_multi_statement_writes() {
    let handler = handler_with_rules(100);
    let error = handler
        .write(
            "UPDATE audit SET note = 'a' WHERE id = 1; UPDATE audit SET note = 'ok' WHERE id = 1".into(),
            None,
        )
        .await
        .expect_err("multi-statement");
    assert!(error.to_string().contains("column policy"), "{error}");
}

#[tokio::test]
async fn column_rules_follow_renamed_columns() {
    let handler = handler_with_rules(100);
    for query in [
        "WITH c(a, b) AS (SELECT email, name FROM users WHERE id = 1) SELECT * FROM c",
        "SELECT * FROM (SELECT email, name FROM users WHERE id = 1) AS t(a, b)",
    ] {
        let rows = ruled_read(&handler, query).await.expect(query);
        assert!(is_email_token(&rows[0]["a"]), "{query}: {}", rows[0]);
        assert_eq!(rows[0]["b"], "Alice Johnson", "{query}");
    }
}

#[tokio::test]
async fn column_rules_bind_bare_names_through_the_search_path() {
    let shadow_ssn = || {
        vec![column_rule(
            "shadow",
            "users",
            "ssn",
            "US_SSN",
            privacy::Operator::Redact,
        )]
    };
    let query = "SELECT id FROM users WHERE ssn IS NOT NULL";
    // `postgres` resolves `users` to `public.users`, which this rule leaves alone.
    ruled_read(&ruled_handler(None, 100, shadow_ssn()), query)
        .await
        .expect("public.users");
    let refusal = ruled_refusal(&ruled_handler(Some("policy_shadow"), 100, shadow_ssn()), query).await;
    assert!(refusal.contains("(ruled) used in"), "{refusal}");
}

#[tokio::test]
async fn column_rules_refuse_every_statement_when_strings_lex_differently() {
    if server_version_num().await >= 190_000 {
        let error = handler(false, true, database::Config::DEFAULT_PAGE_SIZE)
            .write("SET standard_conforming_strings = off".into(), None)
            .await
            .expect_err("PostgreSQL 19 removed standard_conforming_strings = off");
        assert!(error.to_string().contains("non-standard string literals"), "{error}");
        eprintln!("skipped: PostgreSQL 19+ has no standard_conforming_strings = off");
        return;
    }
    let handler = ruled_handler(Some("policy_lexical"), 100, standard_rules());
    let refusal = ruled_refusal(&handler, "SELECT note FROM audit").await;
    assert!(refusal.contains("column policy"), "{refusal}");
}

#[tokio::test]
async fn column_rules_refuse_bare_creates_shadowed_further_along_the_search_path() {
    let query = "CREATE OR REPLACE VIEW user_emails AS SELECT id, email FROM users";
    // `policy_shadow` creates in `shadow`, but `user_emails` resolves to `public`.
    let error = ruled_handler(Some("policy_shadow"), 100, standard_rules())
        .write(query.into(), None)
        .await
        .expect_err("shadowed view");
    assert!(error.to_string().contains("column policy"), "{error}");
    // For `postgres` the same statement replaces `public.user_emails` itself.
    handler_with_rules(100)
        .write(query.into(), None)
        .await
        .expect("replace in the creation schema");
}

#[tokio::test]
async fn column_rules_refuse_bare_creates_when_pg_temp_leads_the_search_path() {
    let query = "CREATE TABLE policy_temp_copy AS SELECT note FROM audit";
    let error = ruled_handler(Some("policy_temp"), 100, standard_rules())
        .write(query.into(), None)
        .await
        .expect_err("pg_temp first");
    assert!(error.to_string().contains("column policy"), "{error}");
    // The same create lands in `public` for `postgres`.
    let handler = handler_with_rules(100);
    handler.write(query.into(), None).await.expect("create");
    handler
        .write("DROP TABLE policy_temp_copy".into(), None)
        .await
        .expect("drop");
}

#[tokio::test]
async fn column_rules_apply_in_the_database_a_tool_selects() {
    // Without a pinned database, a rule applies only in the database its key names.
    let events_name_ruled_in = |catalog: &str| {
        let mut rule = column_rule("public", "events", "name", "PERSON", privacy::Operator::Replace);
        rule.key[0] = Segment::Exact(catalog.into());
        PostgresHandler::new(
            &database::Config {
                name: None,
                ..base_db_config(false)
            },
            Some(&privacy::Config {
                key: Some(PRIVACY_TEST_KEY.into()),
                rules: vec![rule],
                ..privacy::Config::default()
            }),
        )
        .expect("handler builds")
    };
    let analytics = || Some("analytics".into());
    let query = "SELECT id, name FROM events ORDER BY id";
    let ruled = events_name_ruled_in("analytics");
    let events = ruled
        .read(query.into(), analytics(), None, None)
        .await
        .expect("ruled read");
    assert_eq!(events.rows.len(), 2);
    assert!(
        events.rows.iter().all(|row| row["name"] == "<PERSON>"),
        "{:?}",
        events.rows
    );
    let error = ruled
        .read(
            "SELECT id FROM events WHERE name = 'signup'".into(),
            analytics(),
            None,
            None,
        )
        .await
        .expect_err("ruled filter");
    assert!(error.to_string().contains("(ruled) used in"), "{error}");
    // The same rule keyed to `app` leaves `analytics.public.events` alone.
    let events = events_name_ruled_in("app")
        .read(query.into(), analytics(), None, None)
        .await
        .expect("unruled read");
    assert_eq!(events.rows[0]["name"], "signup");
}

#[tokio::test]
async fn column_rules_withhold_errors_raised_at_commit() {
    let query = "INSERT INTO policy_deferred (email) VALUES ('alice@example.com')";
    // The trigger must stay deferred: only then does the error arise at COMMIT.
    let unruled = handler(false, true, database::Config::DEFAULT_PAGE_SIZE)
        .write(query.into(), None)
        .await
        .expect_err("unruled commit");
    assert!(unruled.to_string().contains("alice@example.com"), "{unruled}");
    // `replace`, not `hash`: a `hash`-ruled column takes no literal.
    let error = ruled_handler(
        None,
        100,
        vec![column_rule(
            "public",
            "policy_deferred",
            "email",
            "EMAIL_ADDRESS",
            privacy::Operator::Replace,
        )],
    )
    .write(query.into(), None)
    .await
    .expect_err("ruled commit");
    assert!(error.to_string().contains("withheld"), "{error}");
    assert!(!error.to_string().contains("@example.com"), "{error}");
}

fn keys(row: &Value) -> Vec<&str> {
    row.as_object()
        .expect("row object")
        .keys()
        .map(String::as_str)
        .collect()
}

#[tokio::test]
async fn read_query_keys_follow_select_order() {
    let rows = ruled_read(
        &handler(true, true, database::Config::DEFAULT_PAGE_SIZE),
        "SELECT 3 AS c, 1 AS a, 2 AS b",
    )
    .await
    .expect("read");
    assert_eq!(keys(&rows[0]), ["c", "a", "b"]);
}

#[tokio::test]
async fn write_query_returning_keys_follow_returning_order() {
    let response = handler(false, true, database::Config::DEFAULT_PAGE_SIZE)
        .write(
            "UPDATE users SET name = name WHERE id = 1 RETURNING name, id, email".into(),
            Some(PG_DB.into()),
        )
        .await
        .expect("update");
    assert_eq!(keys(&response.rows[0]), ["name", "id", "email"]);
}

#[tokio::test]
async fn json_keeps_written_order_and_jsonb_canonical_order() {
    let rows = ruled_read(
        &handler(true, true, database::Config::DEFAULT_PAGE_SIZE),
        r#"SELECT '{"b":1,"a":2}'::json AS j, '{"bb":1,"a":2}'::jsonb AS jb"#,
    )
    .await
    .expect("read");
    assert_eq!(keys(&rows[0]["j"]), ["b", "a"]);
    assert_eq!(keys(&rows[0]["jb"]), ["a", "bb"]);
}

#[tokio::test]
async fn list_tables_detailed_values_have_sorted_keys() {
    let users = &detailed_objects(&handler(true, true, database::Config::DEFAULT_PAGE_SIZE), "users").await["users"];
    let mut sorted = users.clone();
    sorted.sort_all_objects();
    assert_eq!(
        serde_json::to_string(users).expect("serializes"),
        serde_json::to_string(&sorted).expect("serializes")
    );
}

// Column rules across inheritance and partitions (#373)

/// An e-mail hash rule on `public.<table>.email`.
fn email_rule(table: &str) -> privacy::ColumnRule {
    column_rule("public", table, "email", "EMAIL_ADDRESS", privacy::Operator::Hash)
}

/// Asserts `rows` hold `count` rows, each with an e-mail token under `email`.
fn assert_email_tokens(rows: &[Value], count: usize) {
    assert_eq!(rows.len(), count, "{rows:?}");
    for row in rows {
        assert!(is_email_token(&row["email"]), "{row}");
    }
}

#[tokio::test]
async fn column_rules_on_members_cover_reads_through_their_parent() {
    let handler = ruled_handler(None, 100, vec![email_rule("ptab_1"), email_rule("inh_child")]);
    for (query, count) in [
        ("SELECT email FROM ptab_1", 2),
        ("SELECT * FROM ptab", 3),
        ("SELECT email FROM inh_child", 2),
        ("SELECT email FROM inh_parent", 3),
    ] {
        let rows = ruled_read(&handler, query).await.expect(query);
        assert_email_tokens(&rows, count);
    }
}

#[tokio::test]
async fn column_rules_on_a_parent_cover_direct_reads_of_its_members() {
    let handler = ruled_handler(None, 100, vec![email_rule("ptab"), email_rule("inh_parent")]);
    for (query, count) in [
        ("SELECT email FROM ptab_1", 2),
        ("SELECT email FROM ptab_2", 1),
        ("SELECT email FROM inh_grandchild", 1),
        // `inh_other` scans `inh_child`'s rows, which `inh_parent`'s rule covers.
        ("SELECT email FROM inh_other", 3),
    ] {
        let rows = ruled_read(&handler, query).await.expect(query);
        assert_email_tokens(&rows, count);
    }
}

#[tokio::test]
async fn column_rules_on_a_members_other_parent_cover_reads_through_its_parent() {
    let handler = ruled_handler(None, 100, vec![email_rule("inh_other")]);
    let rows = ruled_read(&handler, "SELECT email FROM inh_parent")
        .await
        .expect("read");
    assert_email_tokens(&rows, 3);
}

#[tokio::test]
async fn column_rules_on_members_refuse_conditions_through_their_parent() {
    let handler = ruled_handler(None, 100, vec![email_rule("ptab_1")]);
    let refusal = ruled_refusal(&handler, "SELECT id FROM ptab WHERE email LIKE 'p%'").await;
    assert!(refusal.contains("(ruled) used in WHERE"), "{refusal}");
}

#[tokio::test]
async fn column_rules_on_members_prune_explain_of_their_parent() {
    let handler = ruled_handler(None, 100, vec![email_rule("ptab_1")]);
    let response = handler
        .explain(None, "SELECT id FROM ptab WHERE id = 1".into(), false, None)
        .await
        .expect("pruned explain");
    let plan = &response.rows[0]["QUERY PLAN"];
    for key in ["Filter", "Index Cond", "Output"] {
        assert!(!has_key(plan, key), "{key} in {plan}");
    }
    let error = handler
        .explain(None, "SELECT id FROM ptab WHERE id = 1".into(), true, None)
        .await
        .expect_err("analyze");
    assert!(error.to_string().contains("explain without ANALYZE"), "{error}");
}

#[tokio::test]
async fn column_rules_on_members_check_whole_rows_of_their_parent() {
    let handler = ruled_handler(None, 100, vec![email_rule("ptab_1")]);
    for query in ["SELECT p FROM ptab p", "SELECT row_to_json(p) AS j FROM ptab p"] {
        match ruled_read(&handler, query).await {
            Ok(rows) => assert!(
                !Value::from(rows.clone()).to_string().contains("@example.com"),
                "{rows:?}"
            ),
            Err(error) => assert!(!error.to_string().contains("@example.com"), "{error}"),
        }
    }
}

#[tokio::test]
async fn column_rules_on_members_refuse_laundering_through_their_parent() {
    let handler = ruled_handler(None, 100, vec![email_rule("ptab_1")]);
    let error = handler
        .write("INSERT INTO audit (note) SELECT email FROM ptab".into(), None)
        .await
        .expect_err("laundering");
    assert!(error.to_string().contains("column policy"), "{error}");
}

#[tokio::test]
async fn column_rules_refuse_conflicting_rules_across_a_tree() {
    let mask = column_rule("public", "ptab_1", "email", "EMAIL_ADDRESS", privacy::Operator::Mask);
    let handler = ruled_handler(None, 100, vec![email_rule("ptab"), mask]);
    for query in ["SELECT email FROM ptab", "SELECT email FROM ptab_1"] {
        let refusal = ruled_refusal(&handler, query).await;
        assert!(refusal.contains("conflicting"), "{query}: {refusal}");
    }
    let rows = ruled_read(&handler, "SELECT email FROM ptab_2")
        .await
        .expect("a sibling sees the parent's rule only");
    assert_email_tokens(&rows, 1);
}

#[tokio::test]
async fn column_rules_on_members_cover_views_over_their_parent() {
    let handler = ruled_handler(None, 100, vec![email_rule("ptab_2"), email_rule("inh_grandchild")]);
    for (query, count) in [
        ("SELECT email FROM ptab_view", 3),
        ("SELECT email FROM inh_parent_view", 3),
    ] {
        let rows = ruled_read(&handler, query).await.expect(query);
        assert_email_tokens(&rows, count);
    }
}

#[tokio::test]
async fn column_rules_refuse_writes_routed_into_an_unruled_member() {
    let insert = "INSERT INTO ptab (id, email, note) SELECT id + 100, email, note FROM ptab_1 WHERE id < 0";
    let handler = ruled_handler(None, 100, vec![email_rule("ptab_1")]);
    let error = handler
        .write(insert.into(), None)
        .await
        .expect_err("ptab and ptab_2 are unruled");
    assert!(error.to_string().contains("would weaken the rules"), "{error}");
    let handler = ruled_handler(None, 100, vec![email_rule("ptab")]);
    for insert in [insert, &insert.replacen("INTO ptab ", "INTO ptab_1 ", 1)] {
        let response = handler
            .write(insert.into(), None)
            .await
            .expect("every member reads back under ptab's rule");
        assert_eq!(response.rows_affected, 0, "{insert}");
    }
}

#[tokio::test]
async fn column_rules_on_a_child_refuse_copying_through_the_parent() {
    let handler = ruled_handler(None, 100, vec![email_rule("inh_child")]);
    let error = handler
        .write("UPDATE inh_parent SET note = email WHERE id < 0".into(), None)
        .await
        .expect_err("note is unruled");
    assert!(error.to_string().contains("would weaken the rules"), "{error}");
}

#[tokio::test]
async fn column_rules_refuse_row_movement_between_differently_ruled_partitions() {
    let handler = ruled_handler(None, 100, vec![email_rule("ptab_1")]);
    let error = handler
        .write("UPDATE ptab SET id = 160 WHERE id = 1".into(), None)
        .await
        .expect_err("the row would move into unruled ptab_2");
    assert!(
        error
            .to_string()
            .contains("could move rows between differently ruled partitions"),
        "{error}"
    );
    let response = handler
        .write("UPDATE ptab_1 SET id = 60 WHERE id < 0".into(), None)
        .await
        .expect("a named partition keeps its rows");
    assert_eq!(response.rows_affected, 0);
}

#[tokio::test]
async fn test_objects_kind_database_is_unavailable_when_pinned() {
    let error = handler(true, true, database::Config::DEFAULT_PAGE_SIZE)
        .objects(ObjectsRequest {
            kind: ObjectKind::Database,
            ..Default::default()
        })
        .await
        .expect_err("pinned handler must refuse kind database");
    assert!(error.to_string().contains("a database is pinned"), "{error}");
}

#[tokio::test]
async fn test_objects_kind_database_rejects_database_parameter() {
    let error = handler(false, false, database::Config::DEFAULT_PAGE_SIZE)
        .objects(ObjectsRequest {
            kind: ObjectKind::Database,
            database: Some("app".into()),
            ..Default::default()
        })
        .await
        .expect_err("kind database must refuse a database argument");
    assert!(error.to_string().contains("omit `database`"), "{error}");
}

#[tokio::test]
async fn test_objects_kind_database_treats_blank_search_as_unset() {
    let response = handler(false, false, database::Config::DEFAULT_PAGE_SIZE)
        .objects(ObjectsRequest {
            kind: ObjectKind::Database,
            search: Some("  ".into()),
            ..Default::default()
        })
        .await
        .expect("blank search lists every database");
    let dbs = response.objects.into_brief().expect("database names");
    assert!(dbs.iter().any(|db| db == "app"), "Expected 'app' in: {dbs:?}");
}
