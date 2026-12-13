//! Functional tests for `PostgreSQL`.
//!
//! Tests exercise the backend methods directly, which is the same code
//! path the per-tool ZSTs delegate to.
//!
//! ```bash
//! ./tests/run.sh --filter postgres
//! ```

mod probe;
mod rows;

use dbmcp_miniglob::{Segment, parse};
use dbmcp_policy::Privacy;
use dbmcp_postgres::types::{Detail, ObjectKind, PinnedObjectsRequest};
use dbmcp_postgres::{PostgresBackend, ToolError};
use dbmcp_server::Mode;
use dbmcp_server::types::{PinnedExplainRequest, PinnedReadRequest, PinnedWriteRequest};
use dbmcp_sql::SqlError;
use dbmcp_types::{database, privacy};
use indexmap::IndexMap;
use serde_json::Value;

/// Reads the server's `server_version_num`, for example `180001`.
async fn server_version_num() -> i64 {
    let response = backend(true, true, database::Config::DEFAULT_PAGE_SIZE)
        .read(
            PinnedReadRequest {
                query: "SELECT current_setting('server_version_num')::int AS v".into(),
                ..Default::default()
            },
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

/// Builds a backend; a pinned one serves `app` and refuses any other database.
fn backend(read_only: bool, pinned: bool, page_size: u16) -> PostgresBackend {
    backend_with(&database::Config {
        page_size,
        name: pinned.then(|| "app".into()),
        ..base_db_config(read_only)
    })
}

fn backend_with(database: &database::Config) -> PostgresBackend {
    PostgresBackend::new(
        database,
        Privacy::default(),
        Mode::new(database.read_only, database.name.is_some()),
    )
}

/// Returns a read that runs far longer than any test timeout, tagged by `marker`.
fn slow_sql(marker: &str) -> String {
    format!("SELECT '{marker}' AS m, pg_sleep(30)::text AS slept")
}

/// Polls a second connection until no statement tagged `marker` runs.
async fn assert_statement_gone(marker: &str) {
    let observer = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let sql = format!(
        "SELECT count(*) AS n FROM pg_stat_activity \
         WHERE query LIKE '%{marker}%' AND state = 'active' AND pid <> pg_backend_pid()"
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let response = observer
            .read(
                PinnedReadRequest {
                    query: sql.clone(),
                    ..Default::default()
                },
                None,
            )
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
async fn session_timeout(backend: &PostgresBackend) -> u64 {
    let response = backend
        .read(
            PinnedReadRequest {
                query: "SELECT setting FROM pg_settings WHERE name = 'statement_timeout'".into(),
                ..Default::default()
            },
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

/// Builds a size-1 pool backend with the given query timeout.
fn single_connection_backend(query_timeout: u64) -> PostgresBackend {
    backend_with(&single_connection_config(query_timeout))
}

/// Asserts that `result` is a timeout and the pool serves `SELECT 1` again.
async fn assert_timed_out<T>(backend: &PostgresBackend, result: Result<T, ToolError>, marker: &str) {
    let err = result.map(|_| ()).expect_err("statement times out");
    assert!(
        err.to_string().contains("timed out"),
        "Expected timeout message, got: {err}"
    );
    assert_statement_gone(marker).await;
    backend
        .read(
            PinnedReadRequest {
                query: "SELECT 1 AS one".into(),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("pool slot freed after timeout");
}

#[tokio::test]
async fn test_write_query_insert_and_verify() {
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);

    backend
        .write(
            PinnedWriteRequest {
                query: "INSERT INTO users (name, email) VALUES ('WriteTest', 'write@test.com')".into(),
            },
            Some("app".into()),
        )
        .await
        .unwrap();

    // Verify the row was inserted
    let rows = backend
        .read(
            PinnedReadRequest {
                query: "SELECT name FROM users WHERE email = 'write@test.com'".into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .unwrap();
    let arr = &rows.rows;
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["name"], "WriteTest");

    // Clean up
    backend
        .write(
            PinnedWriteRequest {
                query: "DELETE FROM users WHERE email = 'write@test.com'".into(),
            },
            Some("app".into()),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn test_write_query_update() {
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);

    backend
        .write(
            PinnedWriteRequest {
                query: "INSERT INTO users (name, email) VALUES ('Before', 'update@test.com')".into(),
            },
            Some("app".into()),
        )
        .await
        .unwrap();

    backend
        .write(
            PinnedWriteRequest {
                query: "UPDATE users SET name = 'After' WHERE email = 'update@test.com'".into(),
            },
            Some("app".into()),
        )
        .await
        .unwrap();

    let rows = backend
        .read(
            PinnedReadRequest {
                query: "SELECT name FROM users WHERE email = 'update@test.com'".into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .unwrap();
    let arr = &rows.rows;
    assert_eq!(arr[0]["name"], "After");

    // Clean up
    backend
        .write(
            PinnedWriteRequest {
                query: "DELETE FROM users WHERE email = 'update@test.com'".into(),
            },
            Some("app".into()),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn test_write_query_delete() {
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);

    backend
        .write(
            PinnedWriteRequest {
                query: "INSERT INTO users (name, email) VALUES ('Deletable', 'delete@test.com')".into(),
            },
            Some("app".into()),
        )
        .await
        .unwrap();

    backend
        .write(
            PinnedWriteRequest {
                query: "DELETE FROM users WHERE email = 'delete@test.com'".into(),
            },
            Some("app".into()),
        )
        .await
        .unwrap();

    let rows = backend
        .read(
            PinnedReadRequest {
                query: "SELECT * FROM users WHERE email = 'delete@test.com'".into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .unwrap();
    let arr = &rows.rows;
    assert!(arr.is_empty(), "Row should be deleted");
}

#[tokio::test]
async fn test_lists_databases() {
    let backend = backend(false, false, database::Config::DEFAULT_PAGE_SIZE);

    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Database,
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    let dbs = response.objects.into_brief().expect("database names");

    assert!(dbs.iter().any(|db| db == "app"), "Expected 'app' in: {dbs:?}");
}

#[tokio::test]
async fn test_lists_tables() {
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = backend
        .objects(PinnedObjectsRequest::default(), Some("app".into()))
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
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = backend
        .read(
            PinnedReadRequest {
                query: "SELECT * FROM users ORDER BY id".into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .unwrap();
    assert_eq!(response.rows.len(), 3, "Expected 3 users, got {}", response.rows.len());
}

/// Asserts that `read`, `explain`, and `write` refuse `query` as unreadable.
async fn assert_nul_refused(backend: &PostgresBackend, query: &str) {
    let refused = SqlError::UnreadableCharacter.to_string();
    let error = backend
        .read(
            PinnedReadRequest {
                query: query.into(),
                ..Default::default()
            },
            None,
        )
        .await
        .expect_err("read refuses a NUL");
    assert_eq!(error.to_string(), refused, "read {query:?}");
    let error = backend
        .explain(
            PinnedExplainRequest {
                query: query.into(),
                ..Default::default()
            },
            None,
        )
        .await
        .expect_err("explain refuses a NUL");
    assert_eq!(error.to_string(), refused, "explain {query:?}");
    let error = backend
        .write(PinnedWriteRequest { query: query.into() }, None)
        .await
        .expect_err("write refuses a NUL");
    assert_eq!(error.to_string(), refused, "write {query:?}");
}

#[tokio::test]
async fn nul_byte_is_refused_and_connection_stays_usable() {
    let backend = backend_with(&database::Config {
        query_timeout: 1,
        ..base_db_config(false)
    });
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        for query in [
            "SELECT 1 AS a \0",
            "SELECT 1 AS a -- x\0y",
            "SELECT 1 AS a /* \0 */",
            "SELECT 'a\0b' AS a",
            "SELECT 1 AS \"a\0b\"",
        ] {
            assert_nul_refused(&backend, query).await;
        }

        let rows = backend
            .read(
                PinnedReadRequest {
                    query: "SELECT 2 AS b".into(),
                    ..Default::default()
                },
                None,
            )
            .await
            .expect("connection is usable")
            .rows;
        assert_eq!(rows, [serde_json::json!({ "b": 2 })]);
    })
    .await
    .expect("a NUL must not leave the connection stuck");
}

#[tokio::test]
async fn read_and_explain_refuse_while_standard_conforming_strings_is_off() {
    // PostgreSQL 19 refuses `standard_conforming_strings = off`.
    if server_version_num().await >= 190_000 {
        return;
    }
    // A role default survives the session reset, unlike a session `SET`.
    let admin = single_connection_backend(0);
    let role = "scs_off_role";
    let password = "scs_off_pw";
    for sql in [
        format!("DROP ROLE IF EXISTS {role}"),
        format!("CREATE ROLE {role} LOGIN PASSWORD '{password}'"),
        format!("ALTER ROLE {role} SET standard_conforming_strings = off"),
    ] {
        admin
            .write(PinnedWriteRequest { query: sql.clone() }, None)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    let backend = backend_with(&database::Config {
        user: role.into(),
        password: Some(password.into()),
        ..base_db_config(true)
    });
    let refused = SqlError::ModeDependent("standard_conforming_strings is off".into()).to_string();

    // The parser reads one string; the server ends it at `\'` and runs the rest.
    let sql = r"SELECT '\''; SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE; --'";
    let err = backend
        .read(
            PinnedReadRequest {
                query: sql.into(),
                ..Default::default()
            },
            None,
        )
        .await
        .expect_err(sql);
    assert_eq!(err.to_string(), refused);

    let err = backend
        .explain(
            PinnedExplainRequest {
                query: "SELECT 1".into(),
                ..Default::default()
            },
            None,
        )
        .await
        .expect_err("explain refused");
    assert_eq!(err.to_string(), refused);

    drop(backend);
    admin
        .write(
            PinnedWriteRequest {
                query: format!("DROP ROLE {role}"),
            },
            None,
        )
        .await
        .expect("drop role");
}

#[tokio::test]
async fn read_refuses_unsafe_sql() {
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);
    for (sql, db, expected) in [
        (
            "INSERT INTO users (name, email) VALUES ('Hacker', 'hack@evil.com')",
            "app",
            SqlError::ReadOnlyViolation,
        ),
        (
            "INSERT INTO events (name) VALUES ('hack')",
            "analytics",
            SqlError::ReadOnlyViolation,
        ),
        ("", "app", SqlError::ReadOnlyViolation),
        ("   \t\n  ", "app", SqlError::ReadOnlyViolation),
        ("SELECT 1; DROP TABLE users", "app", SqlError::MultiStatement),
        (
            "SELECT * FROM users INTO OUTFILE '/tmp/out'",
            "app",
            SqlError::IntoOutfileBlocked,
        ),
    ] {
        let err = backend
            .read(
                PinnedReadRequest {
                    query: sql.into(),
                    ..Default::default()
                },
                Some(db.into()),
            )
            .await
            .expect_err(sql);
        assert_eq!(err.to_string(), expected.to_string(), "{sql:?}");
    }
}

#[tokio::test]
async fn test_lists_tables_cross_database() {
    let backend = backend(false, false, database::Config::DEFAULT_PAGE_SIZE);

    let response = backend
        .objects(PinnedObjectsRequest::default(), Some("analytics".into()))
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
    let backend = backend(false, false, database::Config::DEFAULT_PAGE_SIZE);

    let response = backend
        .read(
            PinnedReadRequest {
                query: "SELECT * FROM events ORDER BY id".into(),
                ..Default::default()
            },
            Some("analytics".into()),
        )
        .await
        .unwrap();
    assert_eq!(response.rows.len(), 2, "Expected 2 events, got {}", response.rows.len());
}

#[tokio::test]
async fn test_lists_databases_includes_cross_db() {
    let backend = backend(false, false, database::Config::DEFAULT_PAGE_SIZE);

    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Database,
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    let dbs = response.objects.into_brief().expect("database names");

    assert!(
        dbs.iter().any(|db| db == "analytics"),
        "Expected 'analytics' in databases: {dbs:?}"
    );
}

#[tokio::test]
async fn test_returns_error_for_nonexistent_database() {
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = backend
        .objects(PinnedObjectsRequest::default(), Some("nonexistent_db_xyz".into()))
        .await;

    assert!(response.is_err(), "Expected error for nonexistent database");
}

#[tokio::test]
async fn test_uses_default_pool_for_matching_database() {
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = backend
        .objects(PinnedObjectsRequest::default(), Some("app".into()))
        .await
        .unwrap();
    let tables = response.objects.as_brief().expect("brief mode").to_vec();

    assert!(
        tables.iter().any(|t| t == "users"),
        "Expected 'users' when explicitly passing default db: {tables:?}"
    );
}

#[tokio::test]
async fn test_server_timeout_mapped_under_zero_on_read() {
    // A role default survives the session reset, unlike a session `SET`.
    let admin = single_connection_backend(0);
    let role = "qt_read_timeout_role";
    let password = "qt_read_timeout_pw";
    admin
        .write(
            PinnedWriteRequest {
                query: format!("DROP ROLE IF EXISTS {role}"),
            },
            None,
        )
        .await
        .expect("drop role");
    admin
        .write(
            PinnedWriteRequest {
                query: format!("CREATE ROLE {role} LOGIN PASSWORD '{password}'"),
            },
            None,
        )
        .await
        .expect("create role");
    admin
        .write(
            PinnedWriteRequest {
                query: format!("ALTER ROLE {role} SET statement_timeout = '1s'"),
            },
            None,
        )
        .await
        .expect("set role timeout");
    let backend = backend_with(&database::Config {
        user: role.into(),
        password: Some(password.into()),
        ..single_connection_config(0)
    });

    let result = backend
        .read(
            PinnedReadRequest {
                query: slow_sql("qt_mapped_zero_read"),
                ..Default::default()
            },
            None,
        )
        .await;
    assert_timed_out(&backend, result, "qt_mapped_zero_read").await;
}

#[tokio::test]
async fn test_server_timeout_mapped_under_zero() {
    let backend = single_connection_backend(0);
    // One call: the session reset clears a `SET` before the next call.
    let sql = format!("SET statement_timeout = '1s'; {}", slow_sql("qt_mapped_zero"));

    let result = backend.write(PinnedWriteRequest { query: sql }, None).await;
    assert_timed_out(&backend, result, "qt_mapped_zero").await;
}

#[tokio::test]
async fn test_session_timeout_set_from_query_timeout() {
    let backend = backend_with(&database::Config {
        query_timeout: 3,
        ..base_db_config(true)
    });
    // The time left of the 3 s query timeout when the statement starts.
    let millis = session_timeout(&backend).await;
    assert!((2900..=3000).contains(&millis), "statement_timeout {millis} ms");
}

#[tokio::test]
async fn test_read_query_timeout_sets_session_timeout() {
    let backend = backend_with(&database::Config {
        query_timeout: 3,
        max_query_timeout: 10,
        ..base_db_config(true)
    });
    let response = backend
        .read(
            PinnedReadRequest {
                query: "SELECT setting FROM pg_settings WHERE name = 'statement_timeout'".into(),
                timeout: Some(7),
                ..Default::default()
            },
            None,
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
    let backend = backend_with(&database::Config {
        query_timeout: 3,
        max_query_timeout: 10,
        ..base_db_config(true)
    });
    let err = backend
        .read(
            PinnedReadRequest {
                query: "SELECT 1".into(),
                timeout: Some(11),
                ..Default::default()
            },
            None,
        )
        .await
        .expect_err("above the cap");
    assert_eq!(err.to_string(), "timeout 11s exceeds the maximum of 10s");
}

#[tokio::test]
async fn test_explain_query_timeout_raises_the_limit() {
    let backend = backend_with(&database::Config {
        query_timeout: 1,
        max_query_timeout: 10,
        ..base_db_config(true)
    });
    let marker = "explain_timeout_marker";
    let sql = format!("SELECT '{marker}' AS m, pg_sleep(1.2)");
    let result = backend
        .explain(
            PinnedExplainRequest {
                query: sql.clone(),
                analyze: true,
                ..Default::default()
            },
            None,
        )
        .await;
    assert_timed_out(&backend, result, marker).await;
    backend
        .explain(
            PinnedExplainRequest {
                query: sql,
                analyze: true,
                timeout: Some(5),
            },
            None,
        )
        .await
        .expect("5 s call timeout lets the analyze finish");
}

#[tokio::test]
async fn test_explain_query_timeout_above_cap_is_rejected() {
    let backend = backend_with(&database::Config {
        query_timeout: 3,
        max_query_timeout: 10,
        ..base_db_config(true)
    });
    let err = backend
        .explain(
            PinnedExplainRequest {
                query: "SELECT 1".into(),
                timeout: Some(11),
                ..Default::default()
            },
            None,
        )
        .await
        .expect_err("above the cap");
    assert_eq!(err.to_string(), "timeout 11s exceeds the maximum of 10s");
}

#[tokio::test]
async fn test_query_timeout_zero_leaves_server_defaults() {
    let backend = backend_with(&database::Config {
        query_timeout: 0,
        ..base_db_config(true)
    });
    assert_eq!(session_timeout(&backend).await, 0);

    let response = backend
        .read(
            PinnedReadRequest {
                query: "SELECT 1 AS value".into(),
                ..Default::default()
            },
            None,
        )
        .await;
    assert!(response.is_ok(), "Fast query should succeed without timeout");
}

#[tokio::test]
async fn test_server_timeout_stops_slow_read() {
    let backend = single_connection_backend(1);
    let start = std::time::Instant::now();
    let result = backend
        .read(
            PinnedReadRequest {
                query: slow_sql("qt_server_read"),
                ..Default::default()
            },
            None,
        )
        .await;
    let elapsed = start.elapsed();
    assert!(elapsed.as_secs_f64() < 6.0, "server timeout took {elapsed:?}");
    assert_timed_out(&backend, result, "qt_server_read").await;
}

#[tokio::test]
async fn test_server_timeout_stops_slow_write() {
    let backend = single_connection_backend(1);
    let sql = format!(
        "CREATE TEMPORARY TABLE qt_server_write AS {}",
        slow_sql("qt_server_write")
    );
    let start = std::time::Instant::now();
    let result = backend.write(PinnedWriteRequest { query: sql }, None).await;
    let elapsed = start.elapsed();
    assert!(elapsed.as_secs_f64() < 6.0, "server timeout took {elapsed:?}");
    assert_timed_out(&backend, result, "qt_server_write").await;
}

#[tokio::test]
async fn test_explain_query_select() {
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = backend
        .explain(
            PinnedExplainRequest {
                query: "SELECT * FROM users".into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .unwrap();
    let plan = &response.rows;
    assert!(!plan.is_empty(), "Expected non-empty execution plan");
}

#[tokio::test]
async fn test_explain_query_analyze() {
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = backend
        .explain(
            PinnedExplainRequest {
                query: "SELECT * FROM users".into(),
                analyze: true,
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .unwrap();
    let plan = &response.rows;
    assert!(!plan.is_empty(), "Expected non-empty execution plan with analyze");
}

#[tokio::test]
async fn test_explain_query_analyze_write_blocked() {
    for read_only in [true, false] {
        let response = backend(read_only, true, database::Config::DEFAULT_PAGE_SIZE)
            .explain(
                PinnedExplainRequest {
                    query: "INSERT INTO users (name, email) VALUES ('x', 'x@x.com')".into(),
                    analyze: true,
                    ..Default::default()
                },
                Some("app".into()),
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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = backend
        .explain(
            PinnedExplainRequest {
                query: "INSERT INTO users (name, email) VALUES ('x', 'x@x.com')".into(),
                ..Default::default()
            },
            Some("app".into()),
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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = backend
        .explain(
            PinnedExplainRequest {
                query: "SELECT 1; CREATE TABLE readonly_probe_explain(i int)".into(),
                ..Default::default()
            },
            Some("app".into()),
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

    let rows = backend
        .read(
            PinnedReadRequest {
                query: "SELECT to_regclass('readonly_probe_explain')::text AS t".into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .unwrap();
    assert!(rows.rows[0]["t"].is_null(), "Second statement must not have executed");
}

#[tokio::test]
async fn test_explain_query_invalid_query() {
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = backend
        .explain(
            PinnedExplainRequest {
                query: "NOT VALID SQL AT ALL".into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await;
    assert!(response.is_err(), "Expected error for invalid SQL");
}

#[tokio::test]
async fn test_list_tables_omitted_database_falls_back_to_default() {
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = backend
        .objects(PinnedObjectsRequest::default(), None)
        .await
        .expect("omitted db should default to --db-name");
    let names = response.objects.as_brief().expect("brief mode");
    assert!(
        names.iter().any(|t| t == "users"),
        "expected default-database tables, got {names:?}"
    );
}

#[tokio::test]
async fn test_read_query_explain_analyze_write_blocked() {
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);
    for sql in [
        "EXPLAIN ANALYZE DELETE FROM users WHERE id < 0",
        "EXPLAIN (ANALYZE) UPDATE users SET name = name WHERE id < 0",
        "EXPLAIN ANALYZE WITH x AS (DELETE FROM users WHERE id < 0 RETURNING *) SELECT * FROM x",
        "WITH x AS (DELETE FROM users WHERE id < 0 RETURNING *) SELECT * FROM x",
    ] {
        let response = backend
            .read(
                PinnedReadRequest {
                    query: sql.into(),
                    ..Default::default()
                },
                Some("app".into()),
            )
            .await;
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
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = backend
        .read(
            PinnedReadRequest {
                query: "EXPLAIN SELECT * FROM users".into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .unwrap();
    assert!(!response.rows.is_empty(), "Expected a query plan");
}

#[tokio::test]
async fn test_read_query_dangerous_functions_blocked() {
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);
    for sql in [
        "SELECT pg_read_file('/etc/passwd')",
        "SELECT * FROM pg_ls_dir('/')",
        "SELECT lo_import('/etc/passwd')",
        "SELECT query_to_xml('SELECT pg_advisory_lock(1)', true, true, '')",
    ] {
        let response = backend
            .read(
                PinnedReadRequest {
                    query: sql.into(),
                    ..Default::default()
                },
                Some("app".into()),
            )
            .await;
        let err_msg = format!("{}", response.expect_err("Expected dangerous function to be blocked"));
        assert!(
            err_msg.contains("is not allowed"),
            "Unexpected error for {sql:?}: {err_msg}"
        );
    }
}

#[tokio::test]
async fn test_write_query_cross_database() {
    let backend = backend(false, false, database::Config::DEFAULT_PAGE_SIZE);

    backend
        .write(
            PinnedWriteRequest {
                query: "INSERT INTO events (name, payload) VALUES ('cross_test', '{\"test\":true}')".into(),
            },
            Some("analytics".into()),
        )
        .await
        .unwrap();

    let rows = backend
        .read(
            PinnedReadRequest {
                query: "SELECT name FROM events WHERE name = 'cross_test'".into(),
                ..Default::default()
            },
            Some("analytics".into()),
        )
        .await
        .unwrap();
    let arr = &rows.rows;
    assert!(!arr.is_empty(), "Cross-database write should persist");

    // Clean up
    backend
        .write(
            PinnedWriteRequest {
                query: "DELETE FROM events WHERE name = 'cross_test'".into(),
            },
            Some("analytics".into()),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn test_explain_query_cross_database() {
    let backend = backend(false, false, database::Config::DEFAULT_PAGE_SIZE);

    let response = backend
        .explain(
            PinnedExplainRequest {
                query: "SELECT * FROM events".into(),
                ..Default::default()
            },
            Some("analytics".into()),
        )
        .await
        .unwrap();
    let plan = &response.rows;
    assert!(!plan.is_empty(), "EXPLAIN should work cross-database");
}

#[tokio::test]
async fn test_read_query_with_comments() {
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = backend
        .read(
            PinnedReadRequest {
                query: "/* fetch users */ SELECT * FROM users ORDER BY id".into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .unwrap();
    let rows = &response.rows;
    assert_eq!(rows.len(), 3, "Comment-prefixed SELECT should work");
}

#[tokio::test]
async fn test_explain_query_analyze_select_allowed_in_read_only() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = backend
        .explain(
            PinnedExplainRequest {
                query: "SELECT * FROM users".into(),
                analyze: true,
                ..Default::default()
            },
            Some("app".into()),
        )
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
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = backend
        .write(
            PinnedWriteRequest {
                query: "NOT VALID SQL AT ALL".into(),
            },
            Some("app".into()),
        )
        .await;
    assert!(response.is_err(), "Expected error for invalid SQL in write_query");
}

#[tokio::test]
async fn test_read_query_with_line_comment() {
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = backend
        .read(
            PinnedReadRequest {
                query: "-- get users\nSELECT * FROM users ORDER BY id".into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .unwrap();
    let rows = &response.rows;
    assert_eq!(rows.len(), 3, "Line-comment prefixed SELECT should work");
}

#[tokio::test]
async fn test_read_query_control_char_database_name_rejected() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let result = backend
        .read(
            PinnedReadRequest {
                query: "SELECT 1".into(),
                ..Default::default()
            },
            Some("test\x01db".into()),
        )
        .await;
    assert!(result.is_err(), "control char in database name should be rejected");
}

#[tokio::test]
async fn test_list_tables_control_char_database_rejected() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let result = backend
        .objects(PinnedObjectsRequest::default(), Some("test\x00db".into()))
        .await;
    assert!(result.is_err(), "control char in database name should be rejected");
}

const PG_DB: &str = "app";

async fn collect_all_paged(backend: &PostgresBackend) -> Vec<String> {
    let mut all = Vec::new();
    let mut cursor: Option<dbmcp_server::listing::Cursor> = None;
    loop {
        let response = backend
            .objects(
                PinnedObjectsRequest {
                    cursor: cursor.take(),
                    ..Default::default()
                },
                Some(PG_DB.into()),
            )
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
    let backend_paged = backend(false, true, 2);
    let backend_full = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);

    let collected = collect_all_paged(&backend_paged).await;

    let single_page = backend_full
        .objects(PinnedObjectsRequest::default(), Some(PG_DB.into()))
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
async fn test_list_tables_respects_configured_page_size() {
    let backend = backend(false, true, 2);
    let first = backend
        .objects(PinnedObjectsRequest::default(), Some(PG_DB.into()))
        .await
        .expect("first page");
    assert_eq!(first.objects.len(), 2, "configured page_size=2 must cap page 1");
    assert!(
        first.next_cursor.is_some(),
        "page 1 must emit nextCursor when total > page_size"
    );
}

async fn collect_all_paged_databases(backend: &PostgresBackend) -> Vec<String> {
    let mut all = Vec::new();
    let mut cursor: Option<dbmcp_server::listing::Cursor> = None;
    loop {
        let request = PinnedObjectsRequest {
            kind: ObjectKind::Database,
            cursor,
            ..Default::default()
        };
        let response = backend.objects(request, None).await.expect("list page");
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
    let backend_paged = backend(false, false, 1);
    let backend_full = backend(false, false, database::Config::DEFAULT_PAGE_SIZE);

    let collected = collect_all_paged_databases(&backend_paged).await;

    let single_page = backend_full
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Database,
                ..Default::default()
            },
            None,
        )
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
async fn test_list_databases_respects_configured_page_size() {
    let backend = backend(false, false, 1);
    let first = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Database,
                ..Default::default()
            },
            None,
        )
        .await
        .expect("first page");
    assert_eq!(first.objects.len(), 1, "page_size=1 must return one database per page");
    assert!(
        first.next_cursor.is_some(),
        "page 1 must emit nextCursor when total > page_size"
    );
}

async fn collect_all_paged_read_query(backend: &PostgresBackend, query: &str) -> Vec<Value> {
    let mut all = Vec::new();
    let mut cursor: Option<dbmcp_server::listing::Cursor> = None;
    loop {
        let response = backend
            .read(
                PinnedReadRequest {
                    query: query.into(),
                    cursor: cursor.take(),
                    ..Default::default()
                },
                Some("app".into()),
            )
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
    let backend_paged = backend(false, true, 2);
    let backend_full = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let query = "SELECT id FROM users ORDER BY id";

    let collected = collect_all_paged_read_query(&backend_paged, query).await;

    let single = backend_full
        .read(
            PinnedReadRequest {
                query: query.into(),
                ..Default::default()
            },
            Some("app".into()),
        )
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
async fn test_read_query_pagination_empty_result_no_next_cursor() {
    let backend = backend(false, true, 2);
    let response = backend
        .read(
            PinnedReadRequest {
                query: "SELECT id FROM users WHERE id = -1".into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .unwrap();
    assert!(&response.rows.is_empty());
    assert!(response.next_cursor.is_none());
}

#[tokio::test]
async fn test_read_query_pagination_preserves_inner_limit() {
    let backend = backend(false, true, 2);
    let response = backend
        .read(
            PinnedReadRequest {
                query: "SELECT id FROM users ORDER BY id LIMIT 1 OFFSET 1".into(),
                ..Default::default()
            },
            Some("app".into()),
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
async fn test_read_query_non_select_show_server_version_single_page() {
    // SHOW is classified as NonSelect; cursor must be ignored.
    use dbmcp_server::listing::Cursor;
    let backend = backend(false, true, 2);

    let without_cursor = backend
        .read(
            PinnedReadRequest {
                query: "SHOW server_version".into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("SHOW server_version should succeed");

    let with_cursor = backend
        .read(
            PinnedReadRequest {
                query: "SHOW server_version".into(),
                cursor: Some(Cursor { offset: 100 }),
                ..Default::default()
            },
            Some("app".into()),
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
    let backend = backend(false, true, 2);

    let response = backend
        .read(
            PinnedReadRequest {
                query: "EXPLAIN SELECT 1".into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("EXPLAIN should succeed");

    assert!(response.next_cursor.is_none(), "EXPLAIN must not paginate");
    assert!(!&response.rows.is_empty(), "EXPLAIN must return plan rows");
}

#[tokio::test]
async fn test_read_query_returns_non_null_temporal_columns() {
    // Feature 038: PG temporal columns must round-trip as RFC 3339 strings,
    // with TIMESTAMPTZ normalized to UTC and emitted with a trailing Z.
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = backend
        .read(
            PinnedReadRequest {
                query: r#"SELECT "date", "time", "timestamp", "timestamptz" FROM temporal WHERE id = 1"#.into(),
                ..Default::default()
            },
            Some("app".into()),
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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::View,
                ..Default::default()
            },
            Some("app".into()),
        )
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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::View,
                ..Default::default()
            },
            Some("app".into()),
        )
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
    let backend = backend(true, false, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::View,
                ..Default::default()
            },
            Some("analytics".into()),
        )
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
    let backend_paged = backend(false, true, 1);
    let backend_full = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);

    let mut all = Vec::new();
    let mut cursor: Option<dbmcp_server::listing::Cursor> = None;
    loop {
        let response = backend_paged
            .objects(
                PinnedObjectsRequest {
                    kind: ObjectKind::View,
                    cursor: cursor.take(),
                    ..Default::default()
                },
                Some("app".into()),
            )
            .await
            .expect("paged list_views");
        all.extend(response.objects.as_brief().expect("brief").iter().cloned());
        match response.next_cursor {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }

    let single = backend_full
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::View,
                cursor: cursor.take(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("single-page list_views");

    let single_names = single.objects.as_brief().expect("brief").to_vec();
    assert_eq!(all, single_names, "paginated traversal should equal single page");
}

// === spec 063: search + detailed mode tests ===

async fn list_views_brief(backend: &PostgresBackend, search: Option<&str>) -> Vec<String> {
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::View,
                search: search.map(str::to_owned),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("list_views");
    response.objects.as_brief().expect("brief mode").to_vec()
}

async fn list_views_detailed(backend: &PostgresBackend, search: Option<&str>) -> IndexMap<String, Value> {
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::View,
                search: search.map(str::to_owned),
                detail: Detail::Full,
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("list_views detailed");
    response.objects.as_detailed().expect("detailed mode").clone()
}

#[tokio::test]
async fn test_list_views_search_filter_returns_only_matches() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let names = list_views_brief(&backend, Some("active")).await;
    assert_eq!(
        names,
        vec!["active_orders".to_string(), "active_users".to_string()],
        "search=active must return only the two active_* views, got {names:?}"
    );
}

#[tokio::test]
async fn test_list_views_search_is_case_insensitive() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let lower = list_views_brief(&backend, Some("active")).await;
    let upper = list_views_brief(&backend, Some("ACTIVE")).await;
    assert_eq!(lower, upper, "ILIKE must be case-insensitive");
}

#[tokio::test]
async fn test_list_views_search_no_match_returns_empty() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let names = list_views_brief(&backend, Some("nonexistent_view_xyz")).await;
    assert!(names.is_empty(), "no match must return empty array, got {names:?}");
}

#[tokio::test]
async fn test_list_views_search_supports_wildcard_semantics() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    // `%` matches any sequence — `active%users` matches `active_users` only.
    let percent = list_views_brief(&backend, Some("active%users")).await;
    assert_eq!(
        percent,
        vec!["active_users".to_string()],
        "% wildcard must match active_users only"
    );
    // `_` matches a single character — `a_chived` matches `archived_orders`.
    let underscore = list_views_brief(&backend, Some("a_chived")).await;
    assert!(
        underscore.contains(&"archived_orders".to_string()),
        "_ wildcard must match archived_orders, got {underscore:?}"
    );
}

#[tokio::test]
async fn test_list_views_search_sql_meta_payloads_are_safe() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    for payload in ["'", ";", "--", "\\"] {
        let response = backend
            .objects(
                PinnedObjectsRequest {
                    kind: ObjectKind::View,
                    search: Some(payload.into()),
                    ..Default::default()
                },
                Some("app".into()),
            )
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
    let paged = backend(false, true, 1);
    let full = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);

    let mut all = Vec::new();
    let mut cursor: Option<dbmcp_server::listing::Cursor> = None;
    loop {
        let response = paged
            .objects(
                PinnedObjectsRequest {
                    kind: ObjectKind::View,
                    cursor: cursor.take(),
                    search: Some("active".into()),
                    ..Default::default()
                },
                Some("app".into()),
            )
            .await
            .expect("paged list_views");
        all.extend(response.objects.as_brief().expect("brief").to_vec());
        match response.next_cursor {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }

    let single = full
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::View,
                cursor: cursor.take(),
                search: Some("active".into()),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("single-page list_views");
    let single_names = single.objects.as_brief().expect("brief").to_vec();
    assert_eq!(all, single_names, "paginated filter must equal single page");
}

#[tokio::test]
async fn test_list_views_excludes_materialized_views_and_system_schemas() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let all = list_views_brief(&backend, None).await;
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
    let sys = list_views_brief(&backend, Some("pg_indexes")).await;
    assert!(
        sys.is_empty(),
        "pg_catalog views must never appear in listViews, got {sys:?}"
    );
}

#[tokio::test]
async fn test_list_views_detailed_returns_full_metadata_for_active_users() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let map = list_views_detailed(&backend, Some("active_users")).await;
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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let map = list_views_detailed(&backend, Some("active_orders")).await;
    let entry = map.get("active_orders").expect("active_orders entry");
    assert_eq!(
        entry["description"],
        Value::Null,
        "no COMMENT ON VIEW → JSON null, not empty string. entry: {entry}"
    );
}

#[tokio::test]
async fn test_list_views_detailed_owner_reflects_alter_view_owner() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let map = list_views_detailed(&backend, Some("archived_orders")).await;
    let entry = map.get("archived_orders").expect("archived_orders entry");
    assert_eq!(
        entry["owner"],
        Value::String("reporting_role".into()),
        "owner must reflect ALTER VIEW OWNER TO reporting_role"
    );
}

#[tokio::test]
async fn test_list_views_detailed_definition_round_trip_multiline() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let map = list_views_detailed(&backend, Some("user_order_summary")).await;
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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let map = list_views_detailed(&backend, Some("audit_log")).await;
    let entry = map.get("audit_log").expect("audit_log entry");
    let definition = entry["definition"].as_str().expect("definition string");
    assert!(
        definition.contains("'admin'"),
        "single-quote literal must round-trip in definition, got: {definition}"
    );
}

#[tokio::test]
async fn test_list_views_detailed_with_search_only_includes_filtered() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let map = list_views_detailed(&backend, Some("active")).await;
    let keys: Vec<&str> = map.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        vec!["active_orders", "active_users"],
        "detailed+search must include only matching views"
    );
}

#[tokio::test]
async fn test_list_views_detailed_paginates() {
    let paged = backend(false, true, 2);
    let mut all = Vec::new();
    let mut cursor: Option<dbmcp_server::listing::Cursor> = None;
    loop {
        let response = paged
            .objects(
                PinnedObjectsRequest {
                    kind: ObjectKind::View,
                    cursor: cursor.take(),
                    detail: Detail::Full,
                    ..Default::default()
                },
                Some("app".into()),
            )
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
    let full = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let brief = list_views_brief(&full, None).await;
    assert_eq!(all, brief, "detailed pagination must match brief order/keys");
}

#[tokio::test]
async fn test_list_views_detailed_omits_value_fields() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let map = list_views_detailed(&backend, Some("active_users")).await;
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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let map = list_views_detailed(&backend, None).await;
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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Trigger,
                ..Default::default()
            },
            Some("app".into()),
        )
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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Trigger,
                ..Default::default()
            },
            Some("app".into()),
        )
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
    let backend = backend(true, false, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Trigger,
                ..Default::default()
            },
            Some("analytics".into()),
        )
        .await
        .expect("list_triggers");

    let names = response.objects.as_brief().expect("brief mode");
    assert!(names.is_empty(), "analytics has no user triggers, got {names:?}");
}

#[tokio::test]
async fn test_list_triggers_search_filter_returns_only_matches() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Trigger,
                search: Some("audit".into()),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("list_triggers");

    let names = response.objects.as_brief().expect("brief mode");
    assert_eq!(names, &["orders_audit_trigger".to_string()], "got {names:?}");
}

#[tokio::test]
async fn test_list_triggers_search_is_case_insensitive() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let upper = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Trigger,
                search: Some("AUDIT".into()),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("upper");
    let lower = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Trigger,
                search: Some("audit".into()),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("lower");
    assert_eq!(upper.objects.as_brief(), lower.objects.as_brief());
}

#[tokio::test]
async fn test_list_triggers_search_no_match_returns_empty() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Trigger,
                search: Some("nonexistent_trigger_xyz".into()),
                ..Default::default()
            },
            Some("app".into()),
        )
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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let plain = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Trigger,
                search: Some("audit".into()),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("plain");
    let with_wildcard = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Trigger,
                search: Some("%audit%".into()),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("wildcard");
    assert_eq!(plain.objects.as_brief(), with_wildcard.objects.as_brief());
}

#[tokio::test]
async fn test_list_triggers_search_sql_meta_payloads_are_safe() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    for payload in ["'", ";", "--", "\\", "%", "_"] {
        let response = backend
            .objects(
                PinnedObjectsRequest {
                    kind: ObjectKind::Trigger,
                    search: Some(payload.into()),
                    ..Default::default()
                },
                Some("app".into()),
            )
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
    let paged = backend(false, true, 1);
    let mut all = Vec::new();
    let mut cursor = None;
    loop {
        let response = paged
            .objects(
                PinnedObjectsRequest {
                    kind: ObjectKind::Trigger,
                    cursor: cursor.take(),
                    search: Some("before".into()),
                    ..Default::default()
                },
                Some("app".into()),
            )
            .await
            .expect("list_triggers paginated");
        let names = response.objects.as_brief().expect("brief").to_vec();
        all.extend(names);
        cursor = response.next_cursor;
        if cursor.is_none() {
            break;
        }
    }

    let single = backend(true, true, database::Config::DEFAULT_PAGE_SIZE)
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Trigger,
                search: Some("before".into()),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("single-page list_triggers");
    assert_eq!(
        all,
        single.objects.as_brief().expect("brief"),
        "paginated traversal should equal single-page result"
    );
}

#[tokio::test]
async fn test_list_triggers_detailed_returns_full_metadata_for_orders_audit() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Trigger,
                search: Some("orders_audit_trigger".into()),
                detail: Detail::Full,
                ..Default::default()
            },
            Some("app".into()),
        )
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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Trigger,
                search: Some("block_inventory_delete".into()),
                detail: Detail::Full,
                ..Default::default()
            },
            Some("app".into()),
        )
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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Trigger,
                search: Some("logs_redact_before_insert".into()),
                detail: Detail::Full,
                ..Default::default()
            },
            Some("app".into()),
        )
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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Trigger,
                search: Some("audit".into()),
                detail: Detail::Full,
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("list_triggers");

    let map = response.objects.as_detailed().expect("detailed");
    assert!(map.contains_key("orders_audit_trigger"));
    assert!(!map.contains_key("block_inventory_delete"));
    assert!(!map.contains_key("logs_redact_before_insert"));
}

#[tokio::test]
async fn test_list_triggers_detailed_paginates() {
    let paged = backend(false, true, 1);
    let mut all = Vec::new();
    let mut cursor = None;
    loop {
        let response = paged
            .objects(
                PinnedObjectsRequest {
                    kind: ObjectKind::Trigger,
                    cursor: cursor.take(),
                    detail: Detail::Full,
                    ..Default::default()
                },
                Some("app".into()),
            )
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

    let single = backend(true, true, database::Config::DEFAULT_PAGE_SIZE)
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Trigger,
                ..Default::default()
            },
            Some("app".into()),
        )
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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Trigger,
                detail: Detail::Full,
                ..Default::default()
            },
            Some("app".into()),
        )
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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Function,
                ..Default::default()
            },
            Some("app".into()),
        )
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

// -----------------------------------------------------------------------
// listFunctions search + detailed mode (spec 057)
// -----------------------------------------------------------------------

async fn list_functions_brief(backend: &PostgresBackend, search: Option<&str>) -> Vec<String> {
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Function,
                search: search.map(str::to_string),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("list_functions");
    response.objects.as_brief().expect("brief mode").to_vec()
}

async fn list_functions_detailed(
    backend: &PostgresBackend,
    search: &str,
) -> indexmap::IndexMap<String, serde_json::Value> {
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Function,
                search: Some(search.into()),
                detail: Detail::Full,
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("list_functions detailed");
    response.objects.as_detailed().expect("detailed mode").clone()
}

#[tokio::test]
async fn test_list_functions_search_filter_returns_only_matches() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let names = list_functions_brief(&backend, Some("calc_order")).await;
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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let lower = list_functions_brief(&backend, Some("calc_order")).await;
    let upper = list_functions_brief(&backend, Some("CALC_ORDER")).await;
    assert_eq!(lower, upper);
}

#[tokio::test]
async fn test_list_functions_search_no_match_returns_empty() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Function,
                search: Some("nonexistent_function_xyz".into()),
                ..Default::default()
            },
            Some("app".into()),
        )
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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let names = list_functions_brief(&backend, Some("c_lc")).await;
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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    for payload in ["'", ";", "--", "\\", "%", "_"] {
        let response = backend
            .objects(
                PinnedObjectsRequest {
                    kind: ObjectKind::Function,
                    search: Some(payload.into()),
                    ..Default::default()
                },
                Some("app".into()),
            )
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
    let paged = backend(false, true, 1);
    let mut all = Vec::new();
    let mut cursor = None;
    loop {
        let response = paged
            .objects(
                PinnedObjectsRequest {
                    kind: ObjectKind::Function,
                    cursor: cursor.take(),
                    search: Some("calc_order".into()),
                    ..Default::default()
                },
                Some("app".into()),
            )
            .await
            .expect("list_functions paged");
        all.extend(response.objects.as_brief().expect("brief").to_vec());
        cursor = response.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    let single = list_functions_brief(
        &backend(true, true, database::Config::DEFAULT_PAGE_SIZE),
        Some("calc_order"),
    )
    .await;
    assert_eq!(all, single, "paginated traversal should equal single-page result");
}

#[tokio::test]
async fn test_list_functions_excludes_aggregates_and_window_and_procedures() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    // Aggregate sum_demo (prokind='a') and the procedures (prokind='p') must not appear.
    for name in ["sum_demo", "noop_proc", "archive_user", "touch_post"] {
        let hits = list_functions_brief(&backend, Some(name)).await;
        assert!(hits.is_empty(), "`{name}` search leaked into listFunctions: {hits:?}");
    }
}

#[tokio::test]
async fn test_list_functions_detailed_returns_full_metadata_for_calc_order_subtotal() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let detailed = list_functions_detailed(&backend, "calc_order_subtotal").await;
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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let detailed = list_functions_detailed(&backend, "audit_user_login").await;
    let entry = detailed.values().next().expect("audit_user_login entry");
    assert_eq!(entry["language"], "plpgsql");
    assert_eq!(entry["volatility"], "VOLATILE");
    assert_eq!(entry["strict"], false);
}

#[tokio::test]
async fn test_list_functions_detailed_security_definer() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let detailed = list_functions_detailed(&backend, "elevate_user").await;
    let entry = detailed.values().next().expect("elevate_user entry");
    assert_eq!(entry["security"], "DEFINER");
    assert_eq!(entry["description"], "Privileged helper - runs as definer.");
}

#[tokio::test]
async fn test_list_functions_detailed_parallel_safety_safe() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let detailed = list_functions_detailed(&backend, "ratelimit_check").await;
    let entry = detailed.values().next().expect("ratelimit_check entry");
    assert_eq!(entry["parallelSafety"], "SAFE");
    assert_eq!(entry["volatility"], "STABLE");
}

#[tokio::test]
async fn test_list_functions_detailed_no_comment_yields_null_description() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let detailed = list_functions_detailed(&backend, "tmp_helper").await;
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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let detailed = list_functions_detailed(&backend, "multi_arg_demo").await;
    let entry = detailed.values().next().expect("multi_arg_demo entry");
    let args = entry["arguments"].as_str().expect("arguments string");
    for substring in ["a integer", "b integer", "OUT total integer", "VARIADIC tags"] {
        assert!(args.contains(substring), "arguments missing {substring:?}: {args}");
    }
}

#[tokio::test]
async fn test_list_functions_detailed_overload_disambiguation() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let detailed = list_functions_detailed(&backend, "calc_order_total").await;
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
async fn test_list_functions_detailed_with_search_only_includes_filtered() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let detailed = list_functions_detailed(&backend, "calc_order").await;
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
    let paged = backend(false, true, 1);
    let mut all_keys = Vec::new();
    let mut cursor = None;
    loop {
        let response = paged
            .objects(
                PinnedObjectsRequest {
                    kind: ObjectKind::Function,
                    cursor: cursor.take(),
                    search: Some("calc_order".into()),
                    detail: Detail::Full,
                },
                Some("app".into()),
            )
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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Procedure,
                ..Default::default()
            },
            Some("app".into()),
        )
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

// -----------------------------------------------------------------------
// listProcedures search + detailed mode (spec 061)
// -----------------------------------------------------------------------

async fn list_procedures_brief(backend: &PostgresBackend, search: Option<&str>) -> Vec<String> {
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Procedure,
                search: search.map(str::to_string),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("list_procedures");
    response.objects.as_brief().expect("brief mode").to_vec()
}

async fn list_procedures_detailed(
    backend: &PostgresBackend,
    search: &str,
) -> indexmap::IndexMap<String, serde_json::Value> {
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Procedure,
                search: Some(search.into()),
                detail: Detail::Full,
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("list_procedures detailed");
    response.objects.as_detailed().expect("detailed mode").clone()
}

#[tokio::test]
async fn test_list_procedures_search_filter_returns_only_matches() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let names = list_procedures_brief(&backend, Some("archive_order")).await;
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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let lower = list_procedures_brief(&backend, Some("archive_order")).await;
    let upper = list_procedures_brief(&backend, Some("ARCHIVE_ORDER")).await;
    assert_eq!(lower, upper);
}

#[tokio::test]
async fn test_list_procedures_search_no_match_returns_empty() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Procedure,
                search: Some("nonexistent_procedure_xyz".into()),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("list_procedures");
    assert!(response.objects.as_brief().expect("brief").is_empty());
    assert!(response.next_cursor.is_none());
}

#[tokio::test]
async fn test_list_procedures_search_supports_wildcard_semantics() {
    // `_` is the ILIKE single-char wildcard. `a_chive` matches `archive` —
    // a literal-substring contract would not.
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let names = list_procedures_brief(&backend, Some("a_chive")).await;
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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    for payload in ["'", ";", "--", "\\"] {
        let response = backend
            .objects(
                PinnedObjectsRequest {
                    kind: ObjectKind::Procedure,
                    search: Some(payload.into()),
                    ..Default::default()
                },
                Some("app".into()),
            )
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
    let paged = backend(false, true, 1);
    let mut all = Vec::new();
    let mut cursor = None;
    loop {
        let response = paged
            .objects(
                PinnedObjectsRequest {
                    kind: ObjectKind::Procedure,
                    cursor: cursor.take(),
                    search: Some("archive_order".into()),
                    ..Default::default()
                },
                Some("app".into()),
            )
            .await
            .expect("list_procedures paged");
        all.extend(response.objects.as_brief().expect("brief").to_vec());
        cursor = response.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    let single = list_procedures_brief(
        &backend(true, true, database::Config::DEFAULT_PAGE_SIZE),
        Some("archive_order"),
    )
    .await;
    assert_eq!(all, single, "paginated traversal should equal single-page result");
}

#[tokio::test]
async fn test_list_procedures_excludes_functions_aggregates_and_window() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    // The functions (prokind='f') and aggregate sum_demo (prokind='a') must not appear.
    for name in ["calc_total", "double_it", "sum_demo"] {
        let hits = list_procedures_brief(&backend, Some(name)).await;
        assert!(hits.is_empty(), "`{name}` search leaked into listProcedures: {hits:?}");
    }
}

#[tokio::test]
async fn test_list_procedures_detailed_returns_full_metadata_for_archive_order() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let detailed = list_procedures_detailed(&backend, "archive_order").await;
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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let detailed = list_procedures_detailed(&backend, "elevate_user_proc").await;
    let entry = detailed.values().next().expect("elevate_user_proc entry");
    assert_eq!(entry["security"], "DEFINER");
    assert_eq!(entry["description"], "Privileged helper - runs as definer.");
}

#[tokio::test]
async fn test_list_procedures_detailed_no_comment_yields_null_description() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let detailed = list_procedures_detailed(&backend, "tmp_cleanup").await;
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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let detailed = list_procedures_detailed(&backend, "tmp_cleanup").await;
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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let detailed = list_procedures_detailed(&backend, "summarise_orders").await;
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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let detailed = list_procedures_detailed(&backend, "archive_order_history").await;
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
async fn test_list_procedures_detailed_with_search_only_includes_filtered() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let detailed = list_procedures_detailed(&backend, "archive_order_history").await;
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
    let paged = backend(false, true, 1);
    let mut all_keys = Vec::new();
    let mut cursor = None;
    loop {
        let response = paged
            .objects(
                PinnedObjectsRequest {
                    kind: ObjectKind::Procedure,
                    cursor: cursor.take(),
                    search: Some("archive_order".into()),
                    detail: Detail::Full,
                },
                Some("app".into()),
            )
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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let detailed = list_procedures_detailed(&backend, "archive_order").await;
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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::MaterializedView,
                ..Default::default()
            },
            Some("app".into()),
        )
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
async fn test_list_materialized_views_empty_for_empty_database() {
    let backend = backend(true, false, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::MaterializedView,
                ..Default::default()
            },
            Some("analytics".into()),
        )
        .await
        .expect("list_materialized_views");

    assert!(
        response.objects.is_empty(),
        "analytics has no matviews, got len={}",
        response.objects.len()
    );
}

// === spec 067: search + detailed mode tests for listMaterializedViews ===

async fn list_matviews_brief(backend: &PostgresBackend, search: Option<&str>) -> Vec<String> {
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::MaterializedView,
                search: search.map(str::to_owned),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("list_materialized_views");
    response.objects.as_brief().expect("brief mode").to_vec()
}

async fn list_matviews_detailed(backend: &PostgresBackend, search: Option<&str>) -> IndexMap<String, Value> {
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::MaterializedView,
                search: search.map(str::to_owned),
                detail: Detail::Full,
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("list_materialized_views detailed");
    response.objects.as_detailed().expect("detailed mode").clone()
}

#[tokio::test]
async fn test_list_materialized_views_search_filter_returns_only_matches() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let names = list_matviews_brief(&backend, Some("orders")).await;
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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let lower = list_matviews_brief(&backend, Some("orders")).await;
    let upper = list_matviews_brief(&backend, Some("ORDERS")).await;
    assert_eq!(lower, upper, "ILIKE must be case-insensitive");
}

#[tokio::test]
async fn test_list_materialized_views_search_no_match_returns_empty() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let names = list_matviews_brief(&backend, Some("zzznomatchxyz")).await;
    assert!(names.is_empty(), "no match must return empty array, got {names:?}");
}

#[tokio::test]
async fn test_list_materialized_views_search_supports_wildcard_semantics() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    // `%` wildcard — `mv_orders%region` matches only `mv_orders_by_region`.
    let percent = list_matviews_brief(&backend, Some("mv_orders%region")).await;
    assert_eq!(
        percent,
        vec!["mv_orders_by_region".to_string()],
        "% wildcard must match mv_orders_by_region only"
    );
    // `_` matches a single character — `mv_or_ers_by_region` matches `mv_orders_by_region`.
    let underscore = list_matviews_brief(&backend, Some("mv_or_ers_by_region")).await;
    assert!(
        underscore.contains(&"mv_orders_by_region".to_string()),
        "_ wildcard must match mv_orders_by_region, got {underscore:?}"
    );
}

#[tokio::test]
async fn test_list_materialized_views_search_sql_meta_payloads_are_safe() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    for payload in ["'", ";", "--", "\\"] {
        let response = backend
            .objects(
                PinnedObjectsRequest {
                    kind: ObjectKind::MaterializedView,
                    search: Some(payload.into()),
                    ..Default::default()
                },
                Some("app".into()),
            )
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
    let paged = backend(false, true, 1);
    let full = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);

    let mut all = Vec::new();
    let mut cursor: Option<dbmcp_server::listing::Cursor> = None;
    loop {
        let response = paged
            .objects(
                PinnedObjectsRequest {
                    kind: ObjectKind::MaterializedView,
                    cursor: cursor.take(),
                    search: Some("orders".into()),
                    ..Default::default()
                },
                Some("app".into()),
            )
            .await
            .expect("paged list_materialized_views");
        all.extend(response.objects.as_brief().expect("brief").to_vec());
        match response.next_cursor {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }

    let single = full
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::MaterializedView,
                cursor: cursor.take(),
                search: Some("orders".into()),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("single-page list_materialized_views");
    let single_names = single.objects.as_brief().expect("brief").to_vec();
    assert_eq!(all, single_names, "paginated filter must equal single page");
}

#[tokio::test]
async fn test_list_materialized_views_excludes_regular_views_and_system_schemas() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let all = list_matviews_brief(&backend, None).await;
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
    let sys = list_matviews_brief(&backend, Some("pg_stat")).await;
    assert!(
        sys.is_empty(),
        "pg_catalog matviews must never appear in listMaterializedViews, got {sys:?}"
    );
}

#[tokio::test]
async fn test_list_materialized_views_detailed_returns_full_metadata_for_orders_by_region() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let map = list_matviews_detailed(&backend, Some("mv_orders_by_region")).await;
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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let map = list_matviews_detailed(&backend, Some("mv_archived_orders")).await;
    let entry = map.get("mv_archived_orders").expect("mv_archived_orders entry");
    assert_eq!(
        entry["description"],
        Value::Null,
        "no COMMENT ON MATERIALIZED VIEW → JSON null, not empty string. entry: {entry}"
    );
}

#[tokio::test]
async fn test_list_materialized_views_detailed_owner_reflects_alter_owner() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let map = list_matviews_detailed(&backend, Some("mv_archived_orders")).await;
    let entry = map.get("mv_archived_orders").expect("mv_archived_orders entry");
    assert_eq!(
        entry["owner"],
        Value::String("reporting_role".into()),
        "owner must reflect ALTER MATERIALIZED VIEW OWNER TO reporting_role"
    );
}

#[tokio::test]
async fn test_list_materialized_views_detailed_definition_round_trip_multiline() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let map = list_matviews_detailed(&backend, Some("mv_orders_by_region")).await;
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
    let reader = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);

    let map = list_matviews_detailed(&reader, Some("mv_pending_data")).await;
    let entry = map.get("mv_pending_data").expect("mv_pending_data entry");
    assert_eq!(
        entry["populated"],
        Value::Bool(false),
        "WITH NO DATA matview must report populated=false until refreshed"
    );

    // Refresh and re-check — populated flips to true. Use a non-read-only backend
    // so writeQuery is allowed.
    let writer = backend(false, true, 50);
    writer
        .write(
            PinnedWriteRequest {
                query: "REFRESH MATERIALIZED VIEW mv_pending_data".into(),
            },
            Some("app".into()),
        )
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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let map = list_matviews_detailed(&backend, None).await;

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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let map = list_matviews_detailed(&backend, Some("orders")).await;
    let keys: Vec<&str> = map.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        vec!["mv_archived_orders", "mv_orders_by_region", "mv_recent_orders"],
        "detailed+search must include only matching matviews"
    );
}

#[tokio::test]
async fn test_list_materialized_views_detailed_paginates() {
    let paged = backend(false, true, 2);
    let mut all = Vec::new();
    let mut cursor: Option<dbmcp_server::listing::Cursor> = None;
    loop {
        let response = paged
            .objects(
                PinnedObjectsRequest {
                    kind: ObjectKind::MaterializedView,
                    cursor: cursor.take(),
                    detail: Detail::Full,
                    ..Default::default()
                },
                Some("app".into()),
            )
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
    let full = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let brief = list_matviews_brief(&full, None).await;
    assert_eq!(all, brief, "detailed pagination must match brief order/keys");
}

#[tokio::test]
async fn test_list_materialized_views_detailed_value_has_exactly_six_fields() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let map = list_matviews_detailed(&backend, Some("mv_orders_by_region")).await;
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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let map = list_matviews_detailed(&backend, None).await;
    for view in ["active_users", "active_orders", "archived_orders", "audit_log"] {
        assert!(
            !map.contains_key(view),
            "regular view `{view}` must not appear in detailed listMaterializedViews, got keys: {:?}",
            map.keys().collect::<Vec<_>>()
        );
    }
}

/// Returns a cloned Vec<String> of matched table names for a given search term.
async fn search_names(backend: &PostgresBackend, search: &str) -> Vec<String> {
    let response = backend
        .objects(
            PinnedObjectsRequest {
                search: Some(search.into()),
                ..Default::default()
            },
            Some(PG_DB.into()),
        )
        .await
        .expect("listTables ok");
    response.objects.as_brief().expect("brief mode").to_vec()
}

#[tokio::test]
async fn test_list_tables_search_filter_returns_only_matches() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let names = search_names(&backend, "order").await;
    assert_eq!(
        names,
        vec!["erp_orders", "order_items", "orders"],
        "search 'order' must return only matching tables, alphabetically"
    );
}

#[tokio::test]
async fn test_list_tables_search_is_case_insensitive() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    assert_eq!(
        search_names(&backend, "order").await,
        search_names(&backend, "ORDER").await,
        "ILIKE must be case-insensitive"
    );
}

#[tokio::test]
async fn test_list_tables_search_no_match_returns_empty() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let names = search_names(&backend, "nonexistent_concept_xyz").await;
    assert!(names.is_empty(), "no match must return empty, got {names:?}");
}

#[tokio::test]
async fn test_list_tables_search_supports_like_wildcards() {
    // `_` is the LIKE single-char wildcard — `_rder` must match any name
    // with one char + `rder` (e.g. `orders`, `order_items`, `erp_orders`).
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let names = search_names(&backend, "_rder").await;
    assert_eq!(names, vec!["erp_orders", "order_items", "orders"]);
}

#[tokio::test]
async fn test_list_tables_search_sql_meta_payloads_are_safe() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    for payload in ["'", ";", "--", "\\", "%", "_"] {
        let result = backend
            .objects(
                PinnedObjectsRequest {
                    search: Some(payload.into()),
                    ..Default::default()
                },
                Some(PG_DB.into()),
            )
            .await;
        assert!(
            result.is_ok(),
            "adversarial search payload {payload:?} must not raise a SQL error: {result:?}"
        );
    }
}

#[tokio::test]
async fn test_list_tables_search_paginates_filtered_results() {
    let backend = backend(false, true, 2);
    // Collect every page with the filter held constant.
    let mut collected: Vec<String> = Vec::new();
    let mut cursor: Option<dbmcp_server::listing::Cursor> = None;
    loop {
        let response = backend
            .objects(
                PinnedObjectsRequest {
                    cursor: cursor.take(),
                    search: Some("order".into()),
                    ..Default::default()
                },
                Some(PG_DB.into()),
            )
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
async fn detailed_objects(backend: &PostgresBackend, search: &str) -> IndexMap<String, Value> {
    let response = backend
        .objects(
            PinnedObjectsRequest {
                search: Some(search.into()),
                detail: Detail::Full,
                ..Default::default()
            },
            Some(PG_DB.into()),
        )
        .await
        .expect("listTables detailed ok");
    response.objects.as_detailed().expect("detailed mode").clone()
}

#[tokio::test]
async fn test_list_tables_detailed_returns_full_metadata_for_orders() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let objects = detailed_objects(&backend, "orders").await;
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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let objects = detailed_objects(&backend, "logs").await;
    let logs = objects.get("logs").expect("logs entry present");
    assert_eq!(logs["kind"], "PARTITIONED_TABLE");
}

#[tokio::test]
async fn test_list_tables_detailed_empty_arrays_when_no_metadata() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    // `erp_orders` has a PK and an external_ref column but no trigger, no non-PK constraints,
    // and no secondary indexes — exercises the empty-array `COALESCE` paths in the CTE.
    let objects = detailed_objects(&backend, "erp_orders").await;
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
async fn test_list_tables_detailed_with_search_only_fetches_filtered_subset() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    // "order" matches three tables: erp_orders, order_items, orders.
    let objects = detailed_objects(&backend, "order").await;
    let names: Vec<_> = objects.keys().cloned().collect();
    assert_eq!(
        names,
        vec!["erp_orders", "order_items", "orders"],
        "detailed search must return only filtered subset"
    );
}

#[tokio::test]
async fn test_list_tables_detailed_values_have_no_redundant_name_field() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let objects = detailed_objects(&backend, "order").await;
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
    let backend = backend(false, true, 1);
    let mut collected_names: Vec<String> = Vec::new();
    let mut cursor: Option<dbmcp_server::listing::Cursor> = None;
    loop {
        let response = backend
            .objects(
                PinnedObjectsRequest {
                    cursor: cursor.take(),
                    search: Some("order".into()),
                    detail: Detail::Full,
                    ..Default::default()
                },
                Some(PG_DB.into()),
            )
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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let brief = backend
        .objects(
            PinnedObjectsRequest {
                search: Some("order".into()),
                ..Default::default()
            },
            Some(PG_DB.into()),
        )
        .await
        .expect("listTables brief ok");
    let detailed = detailed_objects(&backend, "order").await;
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

fn backend_with_redaction(redact_privacy: bool) -> PostgresBackend {
    let config = base_db_config(false);
    PostgresBackend::new(
        &config,
        Privacy::from_config(replace_privacy(redact_privacy).as_ref()).expect("privacy builds"),
        Mode::new(config.read_only, config.name.is_some()),
    )
}

/// HMAC key for the `hash` operator: the 32-byte keyed-token spec test key.
const PRIVACY_TEST_KEY: &str = "0123456789abcdef0123456789abcdef";

fn backend_with_operator(operator: privacy::Operator) -> PostgresBackend {
    let config = base_db_config(false);
    PostgresBackend::new(
        &config,
        Privacy::from_config(Some(&privacy::Config {
            operator,
            key: (operator == privacy::Operator::Hash).then(|| PRIVACY_TEST_KEY.into()),
            ..privacy::Config::default()
        }))
        .expect("privacy builds"),
        Mode::new(config.read_only, config.name.is_some()),
    )
}

#[tokio::test]
async fn read_query_redacts_email_when_enabled() {
    let backend = backend_with_redaction(true);
    let rows = backend
        .read(
            PinnedReadRequest {
                query: "SELECT 'ping me at jane.doe@example.com' AS msg".into(),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(rows.rows.len(), 1);
    assert_eq!(rows.rows[0]["msg"], "ping me at <EMAIL_ADDRESS>");
}

#[tokio::test]
async fn read_query_unchanged_when_disabled() {
    let backend = backend_with_redaction(false);
    let rows = backend
        .read(
            PinnedReadRequest {
                query: "SELECT 'ping me at jane.doe@example.com' AS msg".into(),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(rows.rows[0]["msg"], "ping me at jane.doe@example.com");
}

#[tokio::test]
async fn write_query_redacts_returning_clause() {
    let backend = backend_with_redaction(true);
    let rows = backend
        .write(
            PinnedWriteRequest {
                query: "INSERT INTO users (name, email) VALUES ('PIIRet', 'piiret@example.com') RETURNING email".into(),
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(rows.rows.len(), 1);
    assert_eq!(rows.rows[0]["email"], "<EMAIL_ADDRESS>");

    backend_with_redaction(false)
        .write(
            PinnedWriteRequest {
                query: "DELETE FROM users WHERE name = 'PIIRet'".into(),
            },
            None,
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn explain_analyze_redacts_plan_text() {
    let backend = backend_with_redaction(true);
    let rows = backend
        .explain(
            PinnedExplainRequest {
                query: "SELECT 'ping me at jane.doe@example.com' AS msg".into(),
                analyze: true,
                ..Default::default()
            },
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
    let rows = backend_with_operator(privacy::Operator::Hash)
        .read(
            PinnedReadRequest {
                query: r#"SELECT '{"x@y.com": 1}'::json AS j, '{"x@y.com": 1}'::jsonb AS jb"#.into(),
                ..Default::default()
            },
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
    let rows = backend_with_operator(privacy::Operator::Replace)
        .read(
            PinnedReadRequest {
                query:
                    r#"SELECT '{"a@b.com": 1, "c@d.com": 2}'::json AS j, '{"a@b.com": 1, "c@d.com": 2}'::jsonb AS jb"#
                        .into(),
                ..Default::default()
            },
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
async fn read_query_applies_each_operator() {
    const EMAIL: &str = "jane.doe@example.com";
    for (operator, expected) in [
        (privacy::Operator::Mask, "*".repeat(EMAIL.len())),
        (privacy::Operator::Redact, String::new()),
        (privacy::Operator::Hash, "<EMAIL_ADDRESS_4e1f0dd69c51e84c>".into()),
    ] {
        let backend = backend_with_operator(operator);
        let rows = backend
            .read(
                PinnedReadRequest {
                    query: format!("SELECT '{EMAIL}' AS a, '{EMAIL}' AS b"),
                    ..Default::default()
                },
                None,
            )
            .await
            .expect("read");
        assert_eq!(rows.rows[0]["a"], expected.as_str(), "{operator:?}");
        assert_eq!(
            rows.rows[0]["b"], rows.rows[0]["a"],
            "{operator:?}: same text, same output"
        );
    }
}

#[tokio::test]
async fn test_read_types_without_rust_decode_keep_text() {
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);
    let rows = backend
        .read(
            PinnedReadRequest {
                query: "SELECT '6f1c2a4e-3b9d-4c1a-9e2f-1a2b3c4d5e6f'::uuid AS uuid, '10.0.0.1/24'::inet AS inet, \
                interval '1 day 2 hours' AS span, '12:00:00+02'::timetz AS timetz, B'101'::bit(3) AS bits, \
                ARRAY[1, 2] AS ints, int4range(1, 5) AS range, ROW(1, 'a') AS record, \
                'infinity'::timestamp AS ts_inf, '-infinity'::timestamptz AS tstz_neg_inf, \
                '0044-03-15 BC'::date AS bc, '24:00:00'::time AS midnight, \
                26::oid AS small_oid, 4294967295::oid AS max_oid"
                    .into(),
                ..Default::default()
            },
            Some("app".into()),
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
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);
    let rows = backend
        .read(PinnedReadRequest { query: "SELECT label, n_small, n_int, n_overflow, f4, f8, m_small, m_overflow FROM numeric_samples ORDER BY id"
                .into(), ..Default::default() }, Some("app".into()))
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
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);
    let rows = backend
        .read(PinnedReadRequest { query: "SELECT SUM(n_small) AS total FROM numeric_samples WHERE label IN ('basic', 'trailing_zero', 'overflow')"
                .into(), ..Default::default() }, Some("app".into()))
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
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);
    let rows = backend
        .read(
            PinnedReadRequest {
                query: "SELECT AVG(n_int)::numeric(20, 6) AS avg_int FROM numeric_samples \
                WHERE label IN ('basic', 'trailing_zero')"
                    .into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .unwrap();
    // (42 + 10) / 2 = 26 — integer-valued AVG normalises back to integer.
    assert_eq!(rows.rows[0]["avg_int"], serde_json::json!(26));
}

// NUMERIC 'NaN' and ±Infinity don't fit BigDecimal.
#[tokio::test]
async fn test_read_numeric_special_values_keep_text() {
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);
    let rows = backend
        .read(
            PinnedReadRequest {
                query: "SELECT 'NaN'::numeric AS n_nan, \
                       'Infinity'::numeric AS n_inf, \
                       '-Infinity'::numeric AS n_neg_inf"
                    .into(),
                ..Default::default()
            },
            Some("app".into()),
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
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);
    let rows = backend
        .read(
            PinnedReadRequest {
                query: "SELECT 'NaN'::float8 AS f_nan, \
                       'Infinity'::float8 AS f_inf, \
                       '-Infinity'::float8 AS f_neg_inf, \
                       'NaN'::float4 AS f4_nan, \
                       'Infinity'::float4 AS f4_inf"
                    .into(),
                ..Default::default()
            },
            Some("app".into()),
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
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);
    let rows = backend
        .read(
            PinnedReadRequest {
                query: "SELECT 1e30::numeric AS huge, (-1e30)::numeric AS huge_neg".into(),
                ..Default::default()
            },
            Some("app".into()),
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
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);
    let rows = backend
        .read(
            PinnedReadRequest {
                query: "SELECT 1e-500::numeric AS tiny, (-1e-500)::numeric AS tiny_neg".into(),
                ..Default::default()
            },
            Some("app".into()),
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
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);
    let rows = backend
        .read(
            PinnedReadRequest {
                query: "SELECT 1e308::float8 AS big, (-1e308)::float8 AS big_neg, \
                       'Infinity'::float8 / 1e308::float8 AS overflows"
                    .into(),
                ..Default::default()
            },
            Some("app".into()),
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
    let backend = backend_with_redaction(true);
    let rows = backend
        .read(
            PinnedReadRequest {
                query: "SELECT n_overflow FROM numeric_samples WHERE label = 'overflow'".into(),
                ..Default::default()
            },
            Some("app".into()),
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
    let writer = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);
    for query in [
        "DROP TABLE IF EXISTS ro_probe",
        "CREATE TABLE ro_probe (id int)",
        "CREATE OR REPLACE FUNCTION ro_probe_writer() RETURNS int LANGUAGE sql VOLATILE \
         AS $$ INSERT INTO ro_probe VALUES (1) RETURNING 1 $$",
        // A wrapper hides `set_config` from validation.
        "CREATE OR REPLACE FUNCTION ro_probe_unlock() RETURNS text LANGUAGE sql VOLATILE \
         AS $$ SELECT set_config('transaction_read_only', 'off', true) $$",
        "DROP SEQUENCE IF EXISTS ro_probe_seq",
        "CREATE SEQUENCE ro_probe_seq",
        "CREATE OR REPLACE FUNCTION ro_probe_immutable() RETURNS bigint LANGUAGE plpgsql IMMUTABLE \
         AS $$ BEGIN RETURN nextval('ro_probe_seq'); END $$",
    ] {
        writer
            .write(PinnedWriteRequest { query: query.into() }, Some("app".into()))
            .await
            .unwrap_or_else(|e| panic!("{query}: {e:?}"));
    }

    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    for query in [
        "SELECT ro_probe_writer()",
        "SELECT ro_probe_unlock(), ro_probe_writer()",
        "SELECT nextval('ro_probe_seq')",
        "SELECT lo_from_bytea(0, 'x'::bytea)",
    ] {
        let response = backend
            .read(
                PinnedReadRequest {
                    query: query.into(),
                    ..Default::default()
                },
                Some("app".into()),
            )
            .await;
        assert!(response.is_err(), "readQuery must reject {query:?}");
        let response = backend
            .explain(
                PinnedExplainRequest {
                    query: query.into(),
                    analyze: true,
                    ..Default::default()
                },
                Some("app".into()),
            )
            .await;
        assert!(response.is_err(), "explainQuery(analyze) must reject {query:?}");
    }
    // The planner constant-folds IMMUTABLE calls, so plain EXPLAIN runs them too.
    let response = backend
        .explain(
            PinnedExplainRequest {
                query: "SELECT ro_probe_immutable()".into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await;
    assert!(response.is_err(), "explainQuery must reject a folded writing function");

    let rows = backend
        .read(
            PinnedReadRequest {
                query: "SELECT count(*) AS n FROM ro_probe".into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("count ro_probe");
    assert_eq!(rows.rows[0]["n"], 0, "no row may be written");

    let rows = backend
        .read(
            PinnedReadRequest {
                query: "SELECT is_called FROM ro_probe_seq".into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("read sequence");
    assert_eq!(rows.rows[0]["is_called"], false, "sequence must not advance");

    for query in [
        "DROP FUNCTION ro_probe_writer()",
        "DROP FUNCTION ro_probe_unlock()",
        "DROP FUNCTION ro_probe_immutable()",
        "DROP TABLE ro_probe",
        "DROP SEQUENCE ro_probe_seq",
    ] {
        writer
            .write(PinnedWriteRequest { query: query.into() }, Some("app".into()))
            .await
            .unwrap_or_else(|e| panic!("{query}: {e:?}"));
    }
}

#[tokio::test]
async fn test_read_only_discards_session_settings() {
    // A wrapper hides `set_config` from validation, so the rollback must undo it.
    let writer = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);
    writer
        .write(
            PinnedWriteRequest {
                query: "CREATE OR REPLACE FUNCTION ro_probe_set_path() RETURNS text LANGUAGE sql VOLATILE \
             AS $$ SELECT set_config('search_path', 'ro_probe_evil', false) $$"
                    .into(),
            },
            Some("app".into()),
        )
        .await
        .expect("create ro_probe_set_path");

    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    backend
        .read(
            PinnedReadRequest {
                query: "SELECT ro_probe_set_path()".into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("ro_probe_set_path is a read");

    for _ in 0..10 {
        let rows = backend
            .read(
                PinnedReadRequest {
                    query: "SELECT current_setting('search_path') AS sp".into(),
                    ..Default::default()
                },
                Some("app".into()),
            )
            .await
            .expect("read search_path");
        assert_ne!(rows.rows[0]["sp"], "ro_probe_evil", "session setting leaked onto pool");
    }

    writer
        .write(
            PinnedWriteRequest {
                query: "DROP FUNCTION ro_probe_set_path()".into(),
            },
            Some("app".into()),
        )
        .await
        .expect("drop ro_probe_set_path");
}

#[tokio::test]
async fn test_read_only_session_per_connection() {
    for (read_only, expected) in [(true, "on"), (false, "off")] {
        let backend = backend(read_only, false, database::Config::DEFAULT_PAGE_SIZE);
        for database in ["app", "analytics"] {
            let rows = backend
                .read(
                    PinnedReadRequest {
                        query: "SELECT current_setting('default_transaction_read_only') AS ro".into(),
                        ..Default::default()
                    },
                    Some(database.into()),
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
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);
    let db = Some("app".to_string());

    let insert = backend
        .write(PinnedWriteRequest { query: "INSERT INTO users (name, email) VALUES ('Counter', 'counter1@test.com'), ('Counter', 'counter2@test.com')"
                .into() }, db.clone())
        .await
        .unwrap();
    assert!(insert.rows.is_empty());
    assert_eq!(insert.rows_affected, 2);
    assert_eq!(
        insert.last_insert_id, None,
        "PostgreSQL reports generated keys via RETURNING"
    );

    let returning = backend
        .write(
            PinnedWriteRequest {
                query: "UPDATE users SET name = 'Counted' WHERE email LIKE 'counter_@test.com' RETURNING id".into(),
            },
            db.clone(),
        )
        .await
        .unwrap();
    assert_eq!(returning.rows.len(), 2);
    assert_eq!(returning.rows_affected, 2);

    let create = backend
        .write(
            PinnedWriteRequest {
                query: "CREATE TABLE counter_ddl (id INT PRIMARY KEY)".into(),
            },
            db.clone(),
        )
        .await
        .unwrap();
    assert_eq!(create.rows_affected, 0);
    backend
        .write(
            PinnedWriteRequest {
                query: "DROP TABLE counter_ddl".into(),
            },
            db.clone(),
        )
        .await
        .unwrap();

    let delete = backend
        .write(
            PinnedWriteRequest {
                query: "DELETE FROM users WHERE email LIKE 'counter_@test.com'".into(),
            },
            db,
        )
        .await
        .unwrap();
    assert_eq!(delete.rows_affected, 2);
}

fn backend_with_caps(max_cell_chars: usize, max_response_chars: usize, redact_privacy: bool) -> PostgresBackend {
    let config = database::Config {
        max_cell_chars,
        max_response_chars,
        ..base_db_config(false)
    };
    PostgresBackend::new(
        &config,
        Privacy::from_config(replace_privacy(redact_privacy).as_ref()).expect("privacy builds"),
        Mode::new(config.read_only, config.name.is_some()),
    )
}

#[tokio::test]
async fn read_query_cuts_long_cells_and_reports_truncation() {
    let backend = backend_with_caps(4, 0, false);
    let response = backend
        .read(
            PinnedReadRequest {
                query: "SELECT 'abcdefghij' AS s".into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("read_query");
    assert_eq!(response.rows[0]["s"], "abcd…[truncated, 10 chars total]");
    assert!(response.truncation.truncated);
    assert_eq!(response.truncation.hint, Some(dbmcp_server::truncate::HINT));
}

#[tokio::test]
async fn read_query_response_cap_defers_dropped_rows_to_the_next_page() {
    // `{"id":N}` is 8 chars, so a 12-char budget fits one row per page.
    let backend = backend_with_caps(0, 12, false);
    let query = "SELECT id FROM users ORDER BY id";

    let first = backend
        .read(
            PinnedReadRequest {
                query: query.into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("read_query");
    assert_eq!(first.rows.len(), 1);
    assert!(first.truncation.truncated);
    assert!(first.next_cursor.is_some());

    let collected = collect_all_paged_read_query(&backend, query).await;
    let ids: Vec<i64> = collected.iter().map(|row| row["id"].as_i64().expect("id")).collect();
    assert_eq!(ids, vec![1, 2, 3], "capped pages must not lose rows");
}

#[tokio::test]
async fn read_query_response_cap_counts_unpaged_rows_it_drops() {
    // A non-`SELECT` cannot resume, so dropped rows are counted instead.
    let backend = backend_with_caps(0, 12, false);
    let response = backend
        .read(
            PinnedReadRequest {
                query: "SHOW ALL".into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("read_query");
    assert_eq!(response.rows.len(), 1);
    assert!(response.truncation.truncated);
    assert!(response.next_cursor.is_none());
    assert!(response.truncation.rows_omitted.is_some_and(|omitted| omitted > 0));
}

#[tokio::test]
async fn write_query_response_cap_counts_returned_rows_it_drops() {
    let backend = backend_with_caps(0, 12, false);
    let response = backend
        .write(
            PinnedWriteRequest {
                query: "UPDATE users SET name = name WHERE id IN (1, 2, 3) RETURNING id".into(),
            },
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
    let backend = backend_with_caps(14, 0, true);
    let response = backend
        .read(
            PinnedReadRequest {
                query: "SELECT 'contact jane.doe@example.com now' AS msg".into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("read_query");
    let msg = response.rows[0]["msg"].as_str().expect("msg is text");
    assert_eq!(msg, "contact <EMAIL…[truncated, 27 chars total]");
}

#[tokio::test]
async fn read_query_default_caps_leave_small_results_unchanged() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .read(
            PinnedReadRequest {
                query: "SELECT 'abc' AS s".into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("read_query");
    assert_eq!(response.rows[0]["s"], "abc");
    assert!(!response.truncation.truncated);
    assert!(response.truncation.hint.is_none());
}

/// Collected ids of `query` paged two rows at a time.
async fn collect_paged_ids(query: &str) -> Vec<i64> {
    let backend = backend(false, true, 2);
    collect_all_paged_read_query(&backend, query)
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
    let backend = backend(false, true, 2);
    let rows = collect_all_paged_read_query(&backend, query).await;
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
    let backend = backend(false, true, 2);
    let result = backend
        .read(
            PinnedReadRequest {
                query: format!("{LATE_ERROR} FETCH FIRST 100 ROWS ONLY"),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await;
    assert!(result.is_err(), "a skipped page reads the whole result: {result:?}");
}

#[tokio::test]
async fn test_read_query_pagination_late_error_spares_merged_first_page() {
    let backend = backend(false, true, 2);
    let response = backend
        .read(
            PinnedReadRequest {
                query: format!("{LATE_ERROR} LIMIT 100"),
                ..Default::default()
            },
            Some("app".into()),
        )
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
        key: ["app", schema, table, column].map(Segment::exact),
        entity: entity.parse().expect("known entity"),
        operator,
    }
}

/// Parses a `catalog.schema.table.column` key that may hold `*`.
fn glob_key(text: &str) -> [Segment; 4] {
    parse(text, '.')
        .expect("valid key")
        .remove(0)
        .try_into()
        .expect("four segments")
}

/// The rules [`backend_with_rules`] uses: hash e-mails (`users`, `invoices`,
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

/// A backend connected as `user` (the default user when `None`) under `rules`.
fn ruled_backend(user: Option<&str>, page_size: u16, rules: Vec<privacy::ColumnRule>) -> PostgresBackend {
    let base = base_db_config(false);
    let config = database::Config {
        page_size,
        user: user.map_or(base.user.clone(), Into::into),
        ..base
    };
    PostgresBackend::new(
        &config,
        Privacy::from_config(Some(&privacy::Config {
            key: Some(PRIVACY_TEST_KEY.into()),
            rules: privacy::Rules::new(rules),
            ..privacy::Config::default()
        }))
        .expect("privacy builds"),
        Mode::new(config.read_only, config.name.is_some()),
    )
}

fn backend_with_rules(page_size: u16) -> PostgresBackend {
    ruled_backend(None, page_size, standard_rules())
}

async fn ruled_read(backend: &PostgresBackend, query: &str) -> Result<Vec<Value>, ToolError> {
    backend
        .read(
            PinnedReadRequest {
                query: query.into(),
                ..Default::default()
            },
            None,
        )
        .await
        .map(|response| response.rows)
}

async fn ruled_refusal(backend: &PostgresBackend, query: &str) -> String {
    ruled_read(backend, query).await.expect_err(query).to_string()
}

fn is_email_token(value: &Value) -> bool {
    value.as_str().is_some_and(|v| v.starts_with("<EMAIL_ADDRESS_"))
}

#[tokio::test]
async fn column_rules_rewrite_each_operator_whole() {
    let backend = backend_with_rules(100);
    let rows = ruled_read(
        &backend,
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
    let backend = backend_with_rules(100);
    let rows = ruled_read(&backend, "SELECT phone, name, email FROM users WHERE id = 1")
        .await
        .expect("read");
    assert_eq!(keys(&rows[0]), ["phone", "name", "email"]);
}

#[tokio::test]
async fn column_rules_apply_to_star_and_keep_nulls() {
    let backend = backend_with_rules(100);
    let rows = ruled_read(&backend, "SELECT * FROM users WHERE id = 2")
        .await
        .expect("read");
    assert!(is_email_token(&rows[0]["email"]), "{}", rows[0]);
    assert_eq!(rows[0]["ssn"], Value::Null);
}

#[tokio::test]
async fn column_rules_follow_star_order_over_natural_joins() {
    // PostgreSQL puts the NATURAL keys first, in the left side's order.
    let backend = backend_with_rules(100);
    let query = "SELECT NULL AS a, NULL AS b, NULL AS c WHERE false UNION ALL \
                 SELECT * FROM (SELECT credit_card, name, id FROM users WHERE id = 1) l \
                 NATURAL JOIN (SELECT id, name FROM users WHERE id = 1) r";
    let rows = ruled_read(&backend, query).await.expect(query);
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
    let backend = backend_with_rules(100);
    let users = ruled_read(&backend, "SELECT email FROM users WHERE id = 1")
        .await
        .expect("users");
    let invoices = ruled_read(&backend, "SELECT billing_email FROM invoices WHERE user_id = 1")
        .await
        .expect("invoices");
    assert!(is_email_token(&users[0]["email"]));
    assert_eq!(users[0]["email"], invoices[0]["billing_email"]);
}

#[tokio::test]
async fn column_rules_hash_one_json_document_to_one_token_in_any_key_order() {
    let backend = backend_with_rules(100);
    let rows = ruled_read(&backend, "SELECT doc FROM policy_json ORDER BY id")
        .await
        .expect("policy_json");
    rows::assert_json_doc_tokens(&rows);
}

#[tokio::test]
async fn column_rules_hash_token_differs_from_a_literal_hashed_by_global_detection() {
    let backend = backend_with_rules(100);
    let stored = ruled_read(&backend, "SELECT email FROM users WHERE id = 1")
        .await
        .expect("stored")[0]["email"]
        .clone();
    let guess = ruled_read(&backend, "SELECT 'alice@example.com' AS g")
        .await
        .expect("guess")[0]["g"]
        .clone();
    assert!(is_email_token(&stored), "{stored}");
    assert!(is_email_token(&guess), "{guess}");
    assert_ne!(stored, guess, "a chosen literal must not reproduce a rule token");
}

#[tokio::test]
async fn column_rules_read_values_a_query_computes_as_the_placeholder() {
    let backend = backend_with_rules(100);
    let stored = ruled_read(&backend, "SELECT email FROM users WHERE id = 1")
        .await
        .expect("stored")[0]["email"]
        .clone();
    assert!(is_email_token(&stored), "{stored}");
    for guess in ["CASE WHEN email IS NULL THEN 'alice@example.com' ELSE 'alice@example.com' END"] {
        let query = format!("SELECT {guess} AS e FROM users WHERE id = 1");
        let rows = ruled_read(&backend, &query).await.expect(&query);
        assert_eq!(rows[0]["e"], "<EMAIL_ADDRESS>", "{query}");
        assert_ne!(rows[0]["e"], stored, "{query}");
    }
}

#[tokio::test]
async fn column_rules_read_min_and_max_as_the_placeholder() {
    let backend = backend_with_rules(100);
    let rows = ruled_read(&backend, "SELECT MIN(email) AS lo, MAX(email) AS hi FROM users")
        .await
        .expect("aggregates");
    assert_eq!(rows[0]["lo"], "<EMAIL_ADDRESS>", "{}", rows[0]);
    assert_eq!(rows[0]["hi"], "<EMAIL_ADDRESS>", "{}", rows[0]);
}

#[tokio::test]
async fn column_rules_read_select_list_conditions_as_the_placeholder() {
    let backend = backend_with_rules(100);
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
        let rows = ruled_read(&backend, &query).await.expect(&query);
        assert!(!rows.is_empty(), "{query}");
        for row in &rows {
            assert_eq!(row["p"], placeholder, "{query}: {row}");
        }
    }
}

#[tokio::test]
async fn column_rules_refuse_row_counts_that_compare_or_multiply_ruled_values() {
    let backend = backend_with_rules(100);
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
        let refusal = ruled_refusal(&backend, query).await;
        assert!(
            refusal.contains(&format!("(ruled) used in {role}")),
            "{query}: {refusal}"
        );
    }
    let query = "SELECT DISTINCT name FROM users WHERE id = 1 UNION SELECT 'x'";
    assert_eq!(ruled_read(&backend, query).await.expect(query).len(), 2);
}

#[tokio::test]
async fn column_rules_keep_hash_on_bare_columns_through_views_ctes_and_unions() {
    let backend = backend_with_rules(100);
    let stored = ruled_read(&backend, "SELECT email FROM users WHERE id = 1")
        .await
        .expect("stored")[0]["email"]
        .clone();
    assert!(is_email_token(&stored), "{stored}");
    for query in [
        "SELECT email FROM user_emails WHERE id = 1",
        "WITH c AS (SELECT id, email FROM users) SELECT email FROM c WHERE id = 1",
    ] {
        let rows = ruled_read(&backend, query).await.expect(query);
        assert_eq!(rows[0]["email"], stored, "{query}");
    }
    let query = "SELECT email FROM users WHERE id = 1 UNION ALL SELECT NULL";
    let rows = ruled_read(&backend, query).await.expect(query);
    let mut emails: Vec<&Value> = rows.iter().map(|row| &row["email"]).collect();
    emails.sort_by_key(|email| email.is_null());
    assert_eq!(emails, [&stored, &Value::Null], "{query}");
}

#[tokio::test]
async fn column_rules_follow_views_and_refuse_ruled_view_bodies() {
    let backend = backend_with_rules(100);
    let rows = ruled_read(&backend, "SELECT email FROM user_emails WHERE id = 1")
        .await
        .expect("view");
    assert!(is_email_token(&rows[0]["email"]), "{}", rows[0]);
    let refusal = ruled_refusal(&backend, "SELECT id FROM users_with_ssn").await;
    assert!(refusal.contains("users_with_ssn"), "{refusal}");
}

#[tokio::test]
async fn column_rules_refuse_ruled_columns_outside_the_output() {
    let backend = backend_with_rules(100);
    for query in [
        "SELECT id FROM users WHERE email = 'alice@example.com'",
        "SELECT u.id FROM users u JOIN invoices i ON i.billing_email = u.email",
        "SELECT count(*) FROM users GROUP BY email",
        "SELECT id FROM users ORDER BY ssn",
    ] {
        let refusal = ruled_refusal(&backend, query).await;
        assert!(refusal.contains("(ruled) used in"), "{query}: {refusal}");
    }
}

#[tokio::test]
async fn column_rules_refuse_conflicting_rules_in_one_column() {
    let backend = backend_with_rules(100);
    let refusal = ruled_refusal(&backend, "SELECT email || phone AS contact FROM users").await;
    assert!(refusal.contains("conflicting"), "{refusal}");
}

#[tokio::test]
async fn column_rules_name_withheld_built_ins() {
    let backend = backend_with_rules(100);
    for (query, name, reason) in [
        (
            "SELECT current_setting('server_version') AS v",
            "current_setting",
            "it reports state outside the statement",
        ),
        ("SELECT pg_sleep(0) AS v", "pg_sleep", "it delays the statement"),
    ] {
        let refusal = ruled_refusal(&backend, query).await;
        let expected = format!("column policy: function \"{name}\" is refused while column rules exist ({reason})");
        assert!(refusal.contains(&expected), "{query}: {refusal}");
    }
}

#[tokio::test]
async fn column_rules_allow_session_information_built_ins() {
    let backend = backend_with_rules(100);
    for call in [
        "version()",
        "current_database()",
        "current_catalog",
        "current_user",
        "current_role",
        "session_user",
        "user",
        "current_schema",
        "current_schema()",
        "current_schemas(true)",
        "pg_backend_pid()",
        "inet_client_addr()",
        "inet_client_port()",
        "inet_server_addr()",
        "inet_server_port()",
    ] {
        let query = format!("SELECT {call} AS v");
        let rows = ruled_read(&backend, &query).await.expect(&query);
        assert_eq!(rows.len(), 1, "{query}");
    }
}

#[tokio::test]
async fn column_rules_refuse_quoted_session_information_names() {
    let backend = backend_with_rules(100);
    for name in ["user", "current_role", "current_catalog"] {
        let query = format!(r#"SELECT "{name}"() AS v"#);
        let refusal = ruled_refusal(&backend, &query).await;
        let expected = format!(r#"column policy: function "{name}" is not a known built-in"#);
        assert!(refusal.contains(&expected), "{query}: {refusal}");
    }
}

#[tokio::test]
async fn column_rules_refuse_unknown_functions() {
    let backend = backend_with_rules(100);
    let refusal = ruled_refusal(&backend, "SELECT no_such_function(name) FROM users").await;
    assert!(refusal.contains("column policy"), "{refusal}");
}

#[tokio::test]
async fn column_rules_refuse_optimizer_hint_comments() {
    let backend = backend_with_rules(100);
    for query in [
        "SELECT /*+ IndexOnlyScan(users) */ id FROM users",
        "SELECT id /*+ IndexOnlyScan(users) */ FROM users",
        "SELECT id FROM users --+ SeqScan(users)",
    ] {
        let refusal = ruled_refusal(&backend, query).await;
        assert!(
            refusal.contains("column policy: statement could not be analyzed (unsupported SQL)"),
            "{query}: {refusal}"
        );
    }
}

#[tokio::test]
async fn column_rules_deny_relations_missing_from_the_server() {
    let backend = backend_with_rules(100);
    let refusal = ruled_refusal(&backend, "SELECT * FROM pg_stat_statements").await;
    assert!(
        refusal.contains(r#"column policy: relation "pg_stat_statements" is denied"#),
        "{refusal}"
    );
}

#[tokio::test]
async fn column_rules_explain_ruled_relations_returns_pruned_plan() {
    let backend = backend_with_rules(100);
    let response = backend
        .explain(
            PinnedExplainRequest {
                query: "SELECT email FROM users WHERE id = 1".into(),
                ..Default::default()
            },
            None,
        )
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
    let backend = backend_with_rules(100);
    let error = backend
        .explain(
            PinnedExplainRequest {
                query: "SELECT email FROM users WHERE id = 1".into(),
                analyze: true,
                ..Default::default()
            },
            None,
        )
        .await
        .expect_err("ruled analyze");
    assert!(error.to_string().contains("explain without ANALYZE"), "{error}");
}

#[tokio::test]
async fn column_rules_refuse_read_query_explain_of_ruled_relations_in_other_forms() {
    let backend = backend_with_rules(100);
    for query in [
        "EXPLAIN SELECT email FROM users",
        "EXPLAIN (VERBOSE, FORMAT JSON) SELECT email FROM users",
    ] {
        let error = ruled_refusal(&backend, query).await;
        assert!(error.contains("use the explain tool"), "{query}: {error}");
    }
    let error = ruled_refusal(&backend, "EXPLAIN (ANALYZE, FORMAT JSON) SELECT email FROM users").await;
    assert!(error.contains("explain without ANALYZE"), "{error}");
}

#[tokio::test]
async fn column_rules_read_query_json_explain_of_ruled_relations_returns_pruned_plan() {
    let backend = backend_with_rules(100);
    let rows = ruled_read(&backend, "EXPLAIN (FORMAT JSON) SELECT email FROM users WHERE id = 1")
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
    let backend = backend_with_rules(100);
    let error = backend
        .explain(
            PinnedExplainRequest {
                query: "SELECT id FROM users WHERE email = 'x'".into(),
                ..Default::default()
            },
            None,
        )
        .await
        .expect_err("ruled condition");
    assert!(error.to_string().contains("column policy"), "{error}");
    assert!(error.to_string().contains("WHERE"), "{error}");
}

#[tokio::test]
async fn column_rules_leave_unruled_explain_plans_whole() {
    let backend = backend_with_rules(100);
    let response = backend
        .explain(
            PinnedExplainRequest {
                query: "SELECT note FROM audit WHERE note = 'x'".into(),
                ..Default::default()
            },
            None,
        )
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
    let backend = backend_with_rules(100);
    let error = backend
        .write(
            PinnedWriteRequest {
                query: "INSERT INTO audit (note) SELECT email FROM users".into(),
            },
            None,
        )
        .await
        .expect_err("laundering");
    assert!(error.to_string().contains("column policy"), "{error}");
    let rows = ruled_read(&backend, "SELECT count(*) AS n FROM audit")
        .await
        .expect("count");
    assert_eq!(rows[0]["n"], 2);
}

#[tokio::test]
async fn column_rules_redact_returning_rows() {
    let backend = backend_with_rules(100);
    let response = backend
        .write(
            PinnedWriteRequest {
                query: "UPDATE policy_hashed SET email = email WHERE id = 2 RETURNING id, email".into(),
            },
            None,
        )
        .await
        .expect("update");
    assert_eq!(response.rows_affected, 1);
    assert!(is_email_token(&response.rows[0]["email"]), "{}", response.rows[0]);
}

async fn ruled_write(backend: &PostgresBackend, query: &str) -> Result<u64, ToolError> {
    backend
        .write(PinnedWriteRequest { query: query.into() }, None)
        .await
        .map(|response| response.rows_affected)
}

#[tokio::test]
async fn column_rules_wildcard_keys_match_across_schemas_and_refuse_writes() {
    let backend = ruled_backend(
        None,
        100,
        vec![privacy::ColumnRule {
            name: "ids".into(),
            item: 0,
            key: glob_key("*.*.*.*_id"),
            entity: "EMAIL_ADDRESS".parse().expect("known entity"),
            operator: privacy::Operator::Hash,
        }],
    );
    let rows = ruled_read(
        &backend,
        "SELECT p.user_id, s.id FROM posts p, shadow.users s WHERE p.id = 1 AND s.id = 1",
    )
    .await
    .expect("read");
    assert!(is_email_token(&rows[0]["user_id"]), "{}", rows[0]);
    assert_eq!(rows[0]["id"], 1, "{}", rows[0]);
    let error = ruled_write(&backend, "INSERT INTO posts (user_id, title) VALUES (1, 'wildcard')")
        .await
        .expect_err("refused");
    assert!(error.to_string().contains("wildcard"), "{error}");
}

#[tokio::test]
async fn column_rules_wildcard_keys_rule_tables_without_a_matching_column() {
    // A column added after the catalog read must not leave the table unruled.
    let backend = ruled_backend(
        None,
        100,
        vec![privacy::ColumnRule {
            name: "ssn".into(),
            item: 0,
            key: glob_key("*.*.audit.*_ssn"),
            entity: "US_SSN".parse().expect("known entity"),
            operator: privacy::Operator::Mask,
        }],
    );
    let refusal = ruled_refusal(&backend, "SELECT a FROM audit a WHERE id = 1").await;
    assert!(refusal.contains("column policy"), "{refusal}");
    let rows = ruled_read(&backend, "SELECT u FROM users u WHERE id = 1")
        .await
        .expect("unmatched table");
    assert_eq!(rows.len(), 1);
}

/// Counts the rows of `table` whose `id` is `id`.
async fn count_id(backend: &PostgresBackend, table: &str, id: i64) -> Value {
    let query = format!("SELECT count(*) AS n FROM {table} WHERE id = {id}");
    ruled_read(backend, &query).await.expect(&query)[0]["n"].clone()
}

/// The token `SELECT email FROM <table> WHERE id = <id>` reads.
async fn stored_token(backend: &PostgresBackend, table: &str, id: i64) -> Value {
    let query = format!("SELECT email FROM {table} WHERE id = {id}");
    ruled_read(backend, &query).await.expect(&query)[0]["email"].clone()
}

#[tokio::test]
async fn column_rules_refuse_chosen_values_in_hashed_columns() {
    let backend = backend_with_rules(100);
    let before = stored_token(&backend, "policy_hashed", 1).await;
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
        let error = ruled_write(&backend, query).await.expect_err(query);
        assert!(
            error.to_string().contains(
                r#"column "public.policy_hashed.email" is hashed and only takes copies of columns hashed the same way, or NULL"#
            ),
            "{query}: {error}"
        );
    }
    assert_eq!(count_id(&backend, "policy_hashed", 900).await, 0);
    assert_eq!(stored_token(&backend, "policy_hashed", 1).await, before);
}

#[tokio::test]
async fn column_rules_refuse_derived_copies_into_hashed_columns() {
    let backend = backend_with_rules(100);
    let query = "INSERT INTO policy_hashed_copy (id, email) SELECT 900, lower(email) FROM policy_hashed WHERE id = 1";
    let error = ruled_write(&backend, query).await.expect_err(query);
    assert!(
        error
            .to_string()
            .contains("would weaken the rules of its source columns"),
        "{error}"
    );
    assert_eq!(count_id(&backend, "policy_hashed_copy", 900).await, 0);
}

/// The values of `<table>.<column>`, ordered by `id`.
async fn masked_rows(backend: &PostgresBackend, table: &str, column: &str) -> Vec<Value> {
    let query = format!("SELECT {column} FROM {table} ORDER BY id");
    let rows = ruled_read(backend, &query).await.expect(&query);
    rows.into_iter().map(|row| row[column].clone()).collect()
}

#[tokio::test]
async fn column_rules_refuse_derived_writes_into_same_ruled_columns() {
    let backend = backend_with_rules(100);
    let notes = masked_rows(&backend, "policy_masked", "note").await;
    for query in [
        "INSERT INTO policy_masked_copy (id, phone) SELECT id + 900, CASE WHEN phone LIKE '+1%' THEN NULL ELSE '1' END FROM policy_masked",
        "UPDATE policy_masked SET note = CASE WHEN phone LIKE '+1%' THEN NULL ELSE 'x' END",
    ] {
        let error = ruled_write(&backend, query).await.expect_err(query);
        assert!(
            error
                .to_string()
                .contains("would weaken the rules of its source columns"),
            "{query}: {error}"
        );
    }
    assert_eq!(count_id(&backend, "policy_masked_copy", 901).await, 0);
    assert_eq!(count_id(&backend, "policy_masked_copy", 902).await, 0);
    assert_eq!(masked_rows(&backend, "policy_masked", "note").await, notes);

    let query = "INSERT INTO policy_masked_copy (id, phone) SELECT id + 910, phone FROM policy_masked";
    assert_eq!(ruled_write(&backend, query).await.expect(query), 2);
    assert_eq!(
        masked_rows(&backend, "policy_masked_copy", "phone").await,
        masked_rows(&backend, "policy_masked", "phone").await
    );
    let query = "DELETE FROM policy_masked_copy WHERE id > 900";
    assert_eq!(ruled_write(&backend, query).await.expect(query), 2);
}

#[tokio::test]
async fn column_rules_refuse_writes_the_database_fills_into_hashed_columns() {
    let backend = backend_with_rules(100);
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
        let error = ruled_write(&backend, query).await.expect_err(query);
        assert!(
            error.to_string().contains(&format!(
                r#"column "public.{table}.email" is hashed and filled by the database, so this write is refused"#
            )),
            "{query}: {error}"
        );
        assert_eq!(count_id(&backend, table, 900).await, 0, "{query}");
    }
}

/// Counts the rows of `policy_cascade_parent` whose `k` is `k`.
async fn count_parent(backend: &PostgresBackend, k: &str) -> Value {
    let query = format!("SELECT count(*) AS n FROM policy_cascade_parent WHERE k = '{k}'");
    ruled_read(backend, &query).await.expect(&query)[0]["n"].clone()
}

#[tokio::test]
async fn column_rules_refuse_writes_cascades_or_triggers_could_steer_into_hashed_columns() {
    let backend = backend_with_rules(100);
    let child = stored_k(&backend, "policy_cascade_child").await;
    let default = stored_k(&backend, "policy_cascade_default").await;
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
        let error = ruled_write(&backend, query).await.expect_err(query);
        assert!(error.to_string().contains(refusal), "{query}: {error}");
    }
    assert_eq!(count_parent(&backend, "alice@example.com").await, 1);
    assert_eq!(stored_k(&backend, "policy_cascade_child").await, child);
    assert_eq!(stored_k(&backend, "policy_cascade_default").await, default);
    assert_eq!(count_id(&backend, "policy_hashed_trigger", 900).await, 0);
}

/// The token `SELECT k FROM <table> WHERE id = 1` reads.
async fn stored_k(backend: &PostgresBackend, table: &str) -> Value {
    let query = format!("SELECT k FROM {table} WHERE id = 1");
    let token = ruled_read(backend, &query).await.expect(&query)[0]["k"].clone();
    assert!(is_email_token(&token), "{token}");
    token
}

#[tokio::test]
async fn column_rules_allow_same_hash_copies_nulls_and_omitted_hashed_columns() {
    let backend = backend_with_rules(100);
    for query in [
        "INSERT INTO policy_hashed_copy (id, email) SELECT 910, email FROM policy_hashed WHERE id = 1",
        "INSERT INTO policy_hashed (id, email) VALUES (911, NULL)",
        "INSERT INTO policy_hashed (id) VALUES (912)",
        "INSERT INTO policy_hashed (id, email) VALUES (913, DEFAULT)",
    ] {
        assert_eq!(ruled_write(&backend, query).await.expect(query), 1, "{query}");
    }
    let copied = stored_token(&backend, "policy_hashed_copy", 910).await;
    assert!(is_email_token(&copied), "{copied}");
    assert_eq!(copied, stored_token(&backend, "policy_hashed", 1).await);
    for id in [911, 912, 913] {
        assert_eq!(stored_token(&backend, "policy_hashed", id).await, Value::Null);
    }
    for query in [
        "DELETE FROM policy_hashed_generated WHERE id = 910",
        "DELETE FROM policy_hashed_copy WHERE id = 910",
        "DELETE FROM policy_hashed WHERE id IN (911, 912, 913)",
    ] {
        ruled_write(&backend, query).await.expect(query);
    }
}

#[tokio::test]
async fn column_rules_keep_positions_across_pages() {
    let backend = backend_with_rules(2);
    let query = "SELECT id, email FROM users ORDER BY id";
    let first = backend
        .read(
            PinnedReadRequest {
                query: query.into(),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("first page");
    assert_eq!(first.rows.len(), 2);
    assert!(first.rows.iter().all(|row| is_email_token(&row["email"])));
    let second = backend
        .read(
            PinnedReadRequest {
                query: query.into(),
                cursor: first.next_cursor,
                ..Default::default()
            },
            None,
        )
        .await
        .expect("second page");
    assert!(!second.rows.is_empty());
    assert!(second.rows.iter().all(|row| is_email_token(&row["email"])));
    assert_ne!(first.rows[0]["id"], second.rows[0]["id"]);
}

#[tokio::test]
async fn column_rules_withhold_value_echoing_errors() {
    let backend = backend_with_rules(100);
    for query in [
        "SELECT email::int AS x FROM users",
        "SELECT email::regclass AS x FROM users",
        // Three parts read as a cross-database reference: `0A000` quotes the value.
        "SELECT ('x.' || email)::regclass AS x FROM users",
        // `54000` is withheld whole: `tsvector` and `tsquery` input quote the whole input or its byte count.
        "SELECT repeat(email, 1000000000) AS x FROM users",
    ] {
        let refusal = ruled_refusal(&backend, query).await;
        assert!(refusal.contains("withheld"), "{query}: {refusal}");
        assert!(!refusal.contains("@example.com"), "{query}: {refusal}");
    }
}

#[tokio::test]
async fn column_rules_refuse_casts_to_value_echoing_types() {
    let backend = backend_with_rules(100);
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
        let refusal = ruled_refusal(&backend, query).await;
        assert!(
            refusal.contains(&format!("type \"{name}\" is not a known built-in")),
            "{query}: {refusal}"
        );
    }
}

#[tokio::test]
async fn column_rules_read_attribute_notation_as_a_call() {
    // `(x).name` calls `name(x)` unless `x` is a row with a column `name`.
    let backend = backend_with_rules(100);
    for (query, name) in [
        ("SELECT (1).double_it AS x", "double_it"),
        ("SELECT (u).double_it AS x FROM users u", "double_it"),
    ] {
        let refusal = ruled_refusal(&backend, query).await;
        assert!(
            refusal.contains(&format!("function \"{name}\" is not a known built-in")),
            "{query}: {refusal}"
        );
    }
    let query = "SELECT ('server_version').current_setting AS x";
    let refusal = ruled_refusal(&backend, query).await;
    assert!(
        refusal.contains(r#"function "current_setting" is refused while column rules exist"#),
        "{query}: {refusal}"
    );
    let rows = ruled_read(&backend, "SELECT (u).ssn FROM users u WHERE id = 1")
        .await
        .expect("read");
    assert_eq!(rows[0]["ssn"], "<US_SSN>", "{}", rows[0]);
}

#[tokio::test]
async fn column_rules_read_proven_composite_fields_as_fields() {
    let mut rules = standard_rules();
    rules.push(column_rule(
        "public",
        "policy_composite",
        "addr",
        "US_SSN",
        privacy::Operator::Redact,
    ));
    let backend = ruled_backend(None, 100, rules);
    // A field the catalog proves is read as the field and keeps its column's rule.
    for (query, expected) in [
        ("SELECT (addr).city AS x FROM policy_composite", "<US_SSN>"),
        ("SELECT (c.addr).zip AS x FROM policy_composite c", "<US_SSN>"),
        ("SELECT (c).addr.city AS x FROM policy_composite c", "<US_SSN>"),
        ("SELECT (items[1]).city AS x FROM policy_composite", "Graz"),
        ("SELECT items[1].zip AS x FROM policy_composite", "8010"),
        ("SELECT (jsonb_each('{\"k\": 1}')).key AS x", "k"),
        ("SELECT (ROW(1, 'two'::text)).f2 AS x", "two"),
    ] {
        let rows = ruled_read(&backend, query).await.expect(query);
        assert_eq!(rows[0]["x"], expected, "{query}: {}", rows[0]);
    }
    // Any other name is a call, refused unless it is a known built-in.
    for (query, name) in [
        ("SELECT (addr).nosuch AS x FROM policy_composite", "nosuch"),
        ("SELECT (items).city AS x FROM policy_composite", "city"),
        ("SELECT (items[1:1]).city AS x FROM policy_composite", "city"),
        (
            "SELECT (s.addr).city AS x FROM (SELECT addr FROM policy_composite) s",
            "city",
        ),
    ] {
        let refusal = ruled_refusal(&backend, query).await;
        assert!(
            refusal.contains(&format!("function \"{name}\" is not a known built-in")),
            "{query}: {refusal}"
        );
    }
}

#[tokio::test]
async fn column_rules_refuse_toast_relations() {
    let backend = backend_with_rules(100);
    let rows = ruled_read(
        &backend,
        "SELECT reltoastrelid::regclass::text AS toast FROM pg_class \
         WHERE relname = 'users' AND relnamespace = 'public'::regnamespace",
    )
    .await
    .expect("toast name");
    let toast = rows[0]["toast"].as_str().expect("users has a TOAST table");
    let refusal = ruled_refusal(&backend, &format!("SELECT chunk_data FROM {toast}")).await;
    assert!(refusal.contains("column policy"), "{refusal}");
}

#[tokio::test]
async fn column_rules_run_concurrent_index_statements() {
    let backend = backend_with_rules(100);
    for query in [
        "CREATE INDEX CONCURRENTLY policy_audit_note ON audit (note)",
        "DROP INDEX policy_audit_note",
    ] {
        backend
            .write(PinnedWriteRequest { query: query.into() }, None)
            .await
            .expect(query);
    }
}

#[tokio::test]
async fn column_rules_replace_and_drop_views() {
    let backend = backend_with_rules(100);
    for query in [
        "CREATE VIEW policy_audit_view AS SELECT id FROM audit",
        "CREATE OR REPLACE VIEW policy_audit_view AS SELECT id, note FROM audit",
        "DROP VIEW policy_audit_view",
    ] {
        backend
            .write(PinnedWriteRequest { query: query.into() }, None)
            .await
            .expect(query);
    }
}

#[tokio::test]
async fn column_rules_check_whole_row_references() {
    let backend = backend_with_rules(100);
    let rows = ruled_read(&backend, "SELECT a FROM audit a WHERE id = 1")
        .await
        .expect("unruled whole row");
    assert_eq!(rows.len(), 1);
    let refusal = ruled_refusal(&backend, "SELECT u FROM users u WHERE id = 1").await;
    assert!(refusal.contains("column policy"), "{refusal}");
    assert!(!refusal.contains("@example.com"), "{refusal}");
}

#[tokio::test]
async fn column_rules_refuse_multi_statement_writes() {
    let backend = backend_with_rules(100);
    let error = backend
        .write(
            PinnedWriteRequest {
                query: "UPDATE audit SET note = 'a' WHERE id = 1; UPDATE audit SET note = 'ok' WHERE id = 1".into(),
            },
            None,
        )
        .await
        .expect_err("multi-statement");
    assert!(error.to_string().contains("column policy"), "{error}");
}

#[tokio::test]
async fn column_rules_follow_renamed_columns() {
    let backend = backend_with_rules(100);
    for query in [
        "WITH c(a, b) AS (SELECT email, name FROM users WHERE id = 1) SELECT * FROM c",
        "SELECT * FROM (SELECT email, name FROM users WHERE id = 1) AS t(a, b)",
    ] {
        let rows = ruled_read(&backend, query).await.expect(query);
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
    ruled_read(&ruled_backend(None, 100, shadow_ssn()), query)
        .await
        .expect("public.users");
    let refusal = ruled_refusal(&ruled_backend(Some("policy_shadow"), 100, shadow_ssn()), query).await;
    assert!(refusal.contains("(ruled) used in"), "{refusal}");
}

#[tokio::test]
async fn column_rules_refuse_every_statement_when_strings_lex_differently() {
    if server_version_num().await >= 190_000 {
        let error = backend(false, true, database::Config::DEFAULT_PAGE_SIZE)
            .write(
                PinnedWriteRequest {
                    query: "SET standard_conforming_strings = off".into(),
                },
                None,
            )
            .await
            .expect_err("PostgreSQL 19 removed standard_conforming_strings = off");
        assert!(error.to_string().contains("non-standard string literals"), "{error}");
        eprintln!("skipped: PostgreSQL 19+ has no standard_conforming_strings = off");
        return;
    }
    let backend = ruled_backend(Some("policy_lexical"), 100, standard_rules());
    let refusal = ruled_refusal(&backend, "SELECT note FROM audit").await;
    assert!(refusal.contains("column policy"), "{refusal}");
}

#[tokio::test]
async fn column_rules_refuse_bare_creates_shadowed_further_along_the_search_path() {
    let query = "CREATE OR REPLACE VIEW user_emails AS SELECT id, email FROM users";
    // `policy_shadow` creates in `shadow`, but `user_emails` resolves to `public`.
    let error = ruled_backend(Some("policy_shadow"), 100, standard_rules())
        .write(PinnedWriteRequest { query: query.into() }, None)
        .await
        .expect_err("shadowed view");
    assert!(error.to_string().contains("column policy"), "{error}");
    // For `postgres` the same statement replaces `public.user_emails` itself.
    backend_with_rules(100)
        .write(PinnedWriteRequest { query: query.into() }, None)
        .await
        .expect("replace in the creation schema");
}

#[tokio::test]
async fn column_rules_refuse_bare_creates_when_pg_temp_leads_the_search_path() {
    let query = "CREATE TABLE policy_temp_copy AS SELECT note FROM audit";
    let error = ruled_backend(Some("policy_temp"), 100, standard_rules())
        .write(PinnedWriteRequest { query: query.into() }, None)
        .await
        .expect_err("pg_temp first");
    assert!(error.to_string().contains("column policy"), "{error}");
    // The same create lands in `public` for `postgres`.
    let backend = backend_with_rules(100);
    backend
        .write(PinnedWriteRequest { query: query.into() }, None)
        .await
        .expect("create");
    backend
        .write(
            PinnedWriteRequest {
                query: "DROP TABLE policy_temp_copy".into(),
            },
            None,
        )
        .await
        .expect("drop");
}

#[tokio::test]
async fn column_rules_apply_in_the_database_a_tool_selects() {
    // Without a pinned database, a rule applies only in the database its key names.
    let events_name_ruled_in = |catalog: &str| {
        let mut rule = column_rule("public", "events", "name", "PERSON", privacy::Operator::Replace);
        rule.key[0] = Segment::exact(catalog);
        let config = database::Config {
            name: None,
            ..base_db_config(false)
        };
        PostgresBackend::new(
            &config,
            Privacy::from_config(Some(&privacy::Config {
                key: Some(PRIVACY_TEST_KEY.into()),
                rules: privacy::Rules::new(vec![rule]),
                ..privacy::Config::default()
            }))
            .expect("privacy builds"),
            Mode::new(config.read_only, config.name.is_some()),
        )
    };
    let analytics = || Some("analytics".into());
    let query = "SELECT id, name FROM events ORDER BY id";
    let ruled = events_name_ruled_in("analytics");
    let events = ruled
        .read(
            PinnedReadRequest {
                query: query.into(),
                ..Default::default()
            },
            analytics(),
        )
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
            PinnedReadRequest {
                query: "SELECT id FROM events WHERE name = 'signup'".into(),
                ..Default::default()
            },
            analytics(),
        )
        .await
        .expect_err("ruled filter");
    assert!(error.to_string().contains("(ruled) used in"), "{error}");
    // The same rule keyed to `app` leaves `analytics.public.events` alone.
    let events = events_name_ruled_in("app")
        .read(
            PinnedReadRequest {
                query: query.into(),
                ..Default::default()
            },
            analytics(),
        )
        .await
        .expect("unruled read");
    assert_eq!(events.rows[0]["name"], "signup");
}

#[tokio::test]
async fn column_rules_withhold_errors_raised_at_commit() {
    let query = "INSERT INTO policy_deferred (email) VALUES ('alice@example.com')";
    // The trigger must stay deferred: only then does the error arise at COMMIT.
    let unruled = backend(false, true, database::Config::DEFAULT_PAGE_SIZE)
        .write(PinnedWriteRequest { query: query.into() }, None)
        .await
        .expect_err("unruled commit");
    assert!(unruled.to_string().contains("alice@example.com"), "{unruled}");
    // `replace`, not `hash`: a `hash`-ruled column takes no literal.
    let error = ruled_backend(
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
    .write(PinnedWriteRequest { query: query.into() }, None)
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
        &backend(true, true, database::Config::DEFAULT_PAGE_SIZE),
        "SELECT 3 AS c, 1 AS a, 2 AS b",
    )
    .await
    .expect("read");
    assert_eq!(keys(&rows[0]), ["c", "a", "b"]);
}

#[tokio::test]
async fn write_query_returning_keys_follow_returning_order() {
    let response = backend(false, true, database::Config::DEFAULT_PAGE_SIZE)
        .write(
            PinnedWriteRequest {
                query: "UPDATE users SET name = name WHERE id = 1 RETURNING name, id, email".into(),
            },
            Some(PG_DB.into()),
        )
        .await
        .expect("update");
    assert_eq!(keys(&response.rows[0]), ["name", "id", "email"]);
}

#[tokio::test]
async fn json_keeps_written_order_and_jsonb_canonical_order() {
    let rows = ruled_read(
        &backend(true, true, database::Config::DEFAULT_PAGE_SIZE),
        r#"SELECT '{"b":1,"a":2}'::json AS j, '{"bb":1,"a":2}'::jsonb AS jb"#,
    )
    .await
    .expect("read");
    assert_eq!(keys(&rows[0]["j"]), ["b", "a"]);
    assert_eq!(keys(&rows[0]["jb"]), ["a", "bb"]);
}

#[tokio::test]
async fn list_tables_detailed_values_have_sorted_keys() {
    let users = &detailed_objects(&backend(true, true, database::Config::DEFAULT_PAGE_SIZE), "users").await["users"];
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
    let backend = ruled_backend(None, 100, vec![email_rule("ptab_1"), email_rule("inh_child")]);
    for (query, count) in [
        ("SELECT email FROM ptab_1", 2),
        ("SELECT * FROM ptab", 3),
        ("SELECT email FROM inh_child", 2),
        ("SELECT email FROM inh_parent", 3),
    ] {
        let rows = ruled_read(&backend, query).await.expect(query);
        assert_email_tokens(&rows, count);
    }
}

#[tokio::test]
async fn column_rules_on_a_parent_cover_direct_reads_of_its_members() {
    let backend = ruled_backend(None, 100, vec![email_rule("ptab"), email_rule("inh_parent")]);
    for (query, count) in [
        ("SELECT email FROM ptab_1", 2),
        ("SELECT email FROM ptab_2", 1),
        ("SELECT email FROM inh_grandchild", 1),
        // `inh_other` scans `inh_child`'s rows, which `inh_parent`'s rule covers.
        ("SELECT email FROM inh_other", 3),
    ] {
        let rows = ruled_read(&backend, query).await.expect(query);
        assert_email_tokens(&rows, count);
    }
}

#[tokio::test]
async fn column_rules_on_a_members_other_parent_cover_reads_through_its_parent() {
    let backend = ruled_backend(None, 100, vec![email_rule("inh_other")]);
    let rows = ruled_read(&backend, "SELECT email FROM inh_parent")
        .await
        .expect("read");
    assert_email_tokens(&rows, 3);
}

#[tokio::test]
async fn column_rules_on_members_refuse_conditions_through_their_parent() {
    let backend = ruled_backend(None, 100, vec![email_rule("ptab_1")]);
    let refusal = ruled_refusal(&backend, "SELECT id FROM ptab WHERE email LIKE 'p%'").await;
    assert!(refusal.contains("(ruled) used in WHERE"), "{refusal}");
}

#[tokio::test]
async fn column_rules_on_members_prune_explain_of_their_parent() {
    let backend = ruled_backend(None, 100, vec![email_rule("ptab_1")]);
    let response = backend
        .explain(
            PinnedExplainRequest {
                query: "SELECT id FROM ptab WHERE id = 1".into(),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("pruned explain");
    let plan = &response.rows[0]["QUERY PLAN"];
    for key in ["Filter", "Index Cond", "Output"] {
        assert!(!has_key(plan, key), "{key} in {plan}");
    }
    let error = backend
        .explain(
            PinnedExplainRequest {
                query: "SELECT id FROM ptab WHERE id = 1".into(),
                analyze: true,
                ..Default::default()
            },
            None,
        )
        .await
        .expect_err("analyze");
    assert!(error.to_string().contains("explain without ANALYZE"), "{error}");
}

#[tokio::test]
async fn column_rules_on_members_check_whole_rows_of_their_parent() {
    let backend = ruled_backend(None, 100, vec![email_rule("ptab_1")]);
    for query in ["SELECT p FROM ptab p", "SELECT row_to_json(p) AS j FROM ptab p"] {
        match ruled_read(&backend, query).await {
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
    let backend = ruled_backend(None, 100, vec![email_rule("ptab_1")]);
    let error = backend
        .write(
            PinnedWriteRequest {
                query: "INSERT INTO audit (note) SELECT email FROM ptab".into(),
            },
            None,
        )
        .await
        .expect_err("laundering");
    assert!(error.to_string().contains("column policy"), "{error}");
}

#[tokio::test]
async fn column_rules_refuse_conflicting_rules_across_a_tree() {
    let mask = column_rule("public", "ptab_1", "email", "EMAIL_ADDRESS", privacy::Operator::Mask);
    let backend = ruled_backend(None, 100, vec![email_rule("ptab"), mask]);
    for query in ["SELECT email FROM ptab", "SELECT email FROM ptab_1"] {
        let refusal = ruled_refusal(&backend, query).await;
        assert!(refusal.contains("conflicting"), "{query}: {refusal}");
    }
    let rows = ruled_read(&backend, "SELECT email FROM ptab_2")
        .await
        .expect("a sibling sees the parent's rule only");
    assert_email_tokens(&rows, 1);
}

#[tokio::test]
async fn column_rules_on_members_cover_views_over_their_parent() {
    let backend = ruled_backend(None, 100, vec![email_rule("ptab_2"), email_rule("inh_grandchild")]);
    for (query, count) in [
        ("SELECT email FROM ptab_view", 3),
        ("SELECT email FROM inh_parent_view", 3),
    ] {
        let rows = ruled_read(&backend, query).await.expect(query);
        assert_email_tokens(&rows, count);
    }
}

#[tokio::test]
async fn column_rules_refuse_writes_routed_into_an_unruled_member() {
    let insert = "INSERT INTO ptab (id, email, note) SELECT id + 100, email, note FROM ptab_1 WHERE id < 0";
    let backend = ruled_backend(None, 100, vec![email_rule("ptab_1")]);
    let error = backend
        .write(PinnedWriteRequest { query: insert.into() }, None)
        .await
        .expect_err("ptab and ptab_2 are unruled");
    assert!(error.to_string().contains("would weaken the rules"), "{error}");
    let backend = ruled_backend(None, 100, vec![email_rule("ptab")]);
    for insert in [insert, &insert.replacen("INTO ptab ", "INTO ptab_1 ", 1)] {
        let response = backend
            .write(PinnedWriteRequest { query: insert.into() }, None)
            .await
            .expect("every member reads back under ptab's rule");
        assert_eq!(response.rows_affected, 0, "{insert}");
    }
}

#[tokio::test]
async fn column_rules_on_a_child_refuse_copying_through_the_parent() {
    let backend = ruled_backend(None, 100, vec![email_rule("inh_child")]);
    let error = backend
        .write(
            PinnedWriteRequest {
                query: "UPDATE inh_parent SET note = email WHERE id < 0".into(),
            },
            None,
        )
        .await
        .expect_err("note is unruled");
    assert!(error.to_string().contains("would weaken the rules"), "{error}");
}

#[tokio::test]
async fn column_rules_refuse_row_movement_between_differently_ruled_partitions() {
    let backend = ruled_backend(None, 100, vec![email_rule("ptab_1")]);
    let error = backend
        .write(
            PinnedWriteRequest {
                query: "UPDATE ptab SET id = 160 WHERE id = 1".into(),
            },
            None,
        )
        .await
        .expect_err("the row would move into unruled ptab_2");
    assert!(
        error
            .to_string()
            .contains("could move rows between differently ruled partitions"),
        "{error}"
    );
    let response = backend
        .write(
            PinnedWriteRequest {
                query: "UPDATE ptab_1 SET id = 60 WHERE id < 0".into(),
            },
            None,
        )
        .await
        .expect("a named partition keeps its rows");
    assert_eq!(response.rows_affected, 0);
}

#[tokio::test]
async fn test_objects_kind_database_lists_only_the_pinned_database() {
    let response = backend(true, true, database::Config::DEFAULT_PAGE_SIZE)
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Database,
                ..Default::default()
            },
            None,
        )
        .await
        .expect("pinned backend lists its database");
    assert_eq!(response.objects.into_brief().expect("database names"), ["app"]);
    assert!(response.next_cursor.is_none());
}

#[tokio::test]
async fn test_objects_kind_database_lists_a_pinned_template_database() {
    let response = backend_with(&database::Config {
        name: Some("template1".into()),
        ..base_db_config(true)
    })
    .objects(
        PinnedObjectsRequest {
            kind: ObjectKind::Database,
            ..Default::default()
        },
        None,
    )
    .await
    .expect("pinned backend lists its template database");
    assert_eq!(response.objects.into_brief().expect("database names"), ["template1"]);
}

#[tokio::test]
async fn test_objects_kind_database_rejects_database_parameter() {
    let error = backend(false, false, database::Config::DEFAULT_PAGE_SIZE)
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Database,
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect_err("kind database must refuse a database argument");
    assert!(error.to_string().contains("omit `database`"), "{error}");
}

/// Runs `sql` through `read` and returns the first row's `v` column.
async fn read_value(backend: &PostgresBackend, sql: &str) -> Value {
    let response = backend
        .read(
            PinnedReadRequest {
                query: sql.into(),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
    response.rows[0]["v"].clone()
}

#[tokio::test]
async fn session_reset_clears_search_path() {
    let backend = single_connection_backend(0);
    let pid = backend_pid(&backend).await;
    backend
        .write(
            PinnedWriteRequest {
                query: "SET search_path = pg_catalog".into(),
            },
            None,
        )
        .await
        .expect("set search_path");

    let path = read_value(&backend, "SELECT current_setting('search_path') AS v").await;
    assert_eq!(path, "\"$user\", public");
    assert_eq!(backend_pid(&backend).await, pid, "the reset must keep the connection");
}

/// Reads the server process id, which a successful reset keeps.
async fn backend_pid(backend: &PostgresBackend) -> Value {
    read_value(backend, "SELECT pg_backend_pid() AS v").await
}

/// Runs `sql` through `write` and panics on an error.
async fn write_ok(backend: &PostgresBackend, sql: &str) {
    backend
        .write(PinnedWriteRequest { query: sql.into() }, None)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

#[tokio::test]
async fn session_reset_drops_temporary_tables() {
    let backend = single_connection_backend(0);
    let pid = backend_pid(&backend).await;
    write_ok(&backend, "CREATE TEMPORARY TABLE session_reset_tmp (id int)").await;

    let count = read_value(
        &backend,
        "SELECT count(*) AS v FROM pg_class WHERE relname = 'session_reset_tmp' AND relpersistence = 't'",
    )
    .await;
    assert_eq!(count, 0);
    assert_eq!(backend_pid(&backend).await, pid, "the reset must keep the connection");
}

#[tokio::test]
async fn session_reset_drops_prepared_statements() {
    let backend = single_connection_backend(0);
    let pid = backend_pid(&backend).await;
    write_ok(&backend, "PREPARE session_reset_stmt AS SELECT 1").await;

    let count = read_value(
        &backend,
        "SELECT count(*) AS v FROM pg_prepared_statements WHERE name = 'session_reset_stmt'",
    )
    .await;
    assert_eq!(count, 0);
    assert_eq!(backend_pid(&backend).await, pid, "the reset must keep the connection");
}

#[tokio::test]
async fn session_reset_releases_advisory_locks() {
    let backend = single_connection_backend(0);
    let pid = backend_pid(&backend).await;
    write_ok(&backend, "SELECT pg_advisory_lock(57101)").await;

    let count = read_value(
        &backend,
        "SELECT count(*) AS v FROM pg_locks WHERE locktype = 'advisory' AND pid = pg_backend_pid()",
    )
    .await;
    assert_eq!(count, 0);
    assert_eq!(backend_pid(&backend).await, pid, "the reset must keep the connection");
}

#[tokio::test]
async fn session_reset_stops_listening() {
    let backend = single_connection_backend(0);
    let pid = backend_pid(&backend).await;
    write_ok(&backend, "LISTEN session_reset_channel").await;

    let count = read_value(
        &backend,
        "SELECT count(*) AS v FROM pg_listening_channels() AS c WHERE c = 'session_reset_channel'",
    )
    .await;
    assert_eq!(count, 0);
    assert_eq!(backend_pid(&backend).await, pid, "the reset must keep the connection");
}

#[tokio::test]
async fn session_reset_forgets_sequence_values() {
    let backend = single_connection_backend(0);
    let pid = backend_pid(&backend).await;
    write_ok(&backend, "CREATE SEQUENCE IF NOT EXISTS session_reset_seq").await;
    write_ok(&backend, "SELECT nextval('session_reset_seq')").await;

    let result = backend
        .read(
            PinnedReadRequest {
                query: "SELECT lastval() AS v".into(),
                ..Default::default()
            },
            None,
        )
        .await;
    write_ok(&backend, "DROP SEQUENCE session_reset_seq").await;
    let error = result.expect_err("lastval is undefined in a new session");
    assert!(error.to_string().contains("not yet defined"), "{error}");
    assert_eq!(backend_pid(&backend).await, pid, "the reset must keep the connection");
}

#[tokio::test]
async fn session_reset_restores_the_role() {
    let backend = single_connection_backend(0);
    let pid = backend_pid(&backend).await;
    write_ok(&backend, "DROP ROLE IF EXISTS session_reset_role").await;
    write_ok(&backend, "CREATE ROLE session_reset_role").await;
    write_ok(&backend, "SET ROLE session_reset_role").await;

    let user = read_value(&backend, "SELECT current_user::text AS v").await;
    write_ok(&backend, "DROP ROLE session_reset_role").await;
    assert_eq!(user, single_connection_config(0).user.as_str());
    assert_eq!(backend_pid(&backend).await, pid, "the reset must keep the connection");
}

#[tokio::test]
async fn session_reset_keeps_read_only_mode() {
    let backend = backend_with(&database::Config {
        read_only: true,
        ..single_connection_config(0)
    });
    let pid = backend_pid(&backend).await;
    read_value(&backend, "SELECT 1 AS v").await;

    let setting = read_value(&backend, "SELECT current_setting('default_transaction_read_only') AS v").await;
    assert_eq!(setting, "on");
    assert_eq!(backend_pid(&backend).await, pid, "the reset must keep the connection");
}

#[tokio::test]
async fn session_reset_keeps_the_statement_timeout() {
    let backend = single_connection_backend(3);
    let pid = backend_pid(&backend).await;
    session_timeout(&backend).await;

    let millis = session_timeout(&backend).await;
    assert!((2900..=3000).contains(&millis), "statement_timeout {millis} ms");
    assert_eq!(backend_pid(&backend).await, pid, "the reset must keep the connection");
}

#[tokio::test]
async fn session_reset_restores_time_zone_and_date_style() {
    let backend = single_connection_backend(0);
    let pid = backend_pid(&backend).await;
    write_ok(
        &backend,
        "SELECT set_config('TimeZone', 'Europe/Vienna', false), set_config('DateStyle', 'German', false)",
    )
    .await;

    let settings = read_value(
        &backend,
        "SELECT current_setting('TimeZone') || '|' || current_setting('DateStyle') AS v",
    )
    .await;
    assert_eq!(settings, "UTC|ISO, MDY");
    assert_eq!(backend_pid(&backend).await, pid, "the reset must keep the connection");
}

/// Captures log output written by `tracing_subscriber::fmt`.
#[derive(Clone, Default)]
struct Capture(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("capture lock").extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn failed_session_reset_closes_the_connection() {
    // The pool's release task runs on this current-thread runtime, so it
    // logs to this thread's subscriber.
    let capture = Capture::default();
    let writer = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let backend = single_connection_backend(0);

    // sqlx does not roll back a transaction it did not start, so `DISCARD ALL` fails.
    let response = backend
        .write(
            PinnedWriteRequest {
                query: "BEGIN; SELECT pg_backend_pid() AS pid".into(),
            },
            None,
        )
        .await
        .expect("begin");
    let pid = response.rows[0]["pid"].clone();

    let response = backend
        .write(
            PinnedWriteRequest {
                query: "SELECT pg_backend_pid() AS pid, now() = statement_timestamp() AS fresh".into(),
            },
            None,
        )
        .await
        .expect("second call");
    assert_ne!(response.rows[0]["pid"], pid, "the connection must close");
    assert_eq!(response.rows[0]["fresh"], true, "no transaction may carry over");

    let logs = String::from_utf8(capture.0.lock().expect("capture lock").clone()).expect("utf8");
    assert!(logs.contains("WARN"), "{logs}");
    assert!(logs.contains("code=25001"), "{logs}");
    assert!(!logs.contains("transaction block"), "{logs}");
}
