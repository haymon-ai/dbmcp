//! Functional tests for `MySQL`/`MariaDB`.
//!
//! Tests exercise the backend methods directly, which is the same code
//! path the per-tool ZSTs delegate to.
//!
//! ```bash
//! ./tests/run.sh --filter mariadb    # MariaDB
//! ./tests/run.sh --filter mysql      # MySQL
//! ```

mod probe;
mod rows;

use dbmcp_miniglob::{Segment, parse};
use dbmcp_mysql::types::{Detail, ObjectKind, Objects, PinnedObjectsRequest};
use dbmcp_mysql::{MysqlBackend, ToolError};
use dbmcp_policy::Privacy;
use dbmcp_server::Mode;
use dbmcp_server::types::{PinnedExplainRequest, PinnedReadRequest, PinnedWriteRequest};
use dbmcp_sql::SqlError;
use dbmcp_sql::support::Line;
use dbmcp_types::{database, privacy};
use rmcp::model::ErrorData;
use serde_json::Value;
use std::assert_matches;

/// Returns the backend under test from `DBMCP_DB_BACKEND` (default `Mysql`).
fn database_backend() -> database::Backend {
    match std::env::var("DBMCP_DB_BACKEND").as_deref() {
        Ok("mariadb") => database::Backend::Mariadb,
        _ => database::Backend::Mysql,
    }
}

/// Reads the server's release line from `VERSION()`.
async fn server_version() -> Line {
    let response = backend(true, true, database::Config::DEFAULT_PAGE_SIZE)
        .read(
            PinnedReadRequest {
                query: "SELECT VERSION() AS v".into(),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("read VERSION()");
    let version = response.rows[0]["v"].as_str().expect("VERSION() is text");
    Line::parse(version).unwrap_or_else(|| panic!("unparsable VERSION(): {version}"))
}

fn base_db_config(read_only: bool) -> database::Config {
    database::Config {
        backend: database_backend(),
        host: std::env::var("DBMCP_DB_HOST").unwrap_or_else(|_| "127.0.0.1".into()),
        port: std::env::var("DBMCP_DB_PORT")
            .ok()
            .and_then(|p| p.parse().ok())
            .unwrap_or(3306),
        user: std::env::var("DBMCP_DB_USER").unwrap_or_else(|_| "root".into()),
        password: std::env::var("DBMCP_DB_PASSWORD").ok().map(Into::into),
        name: Some("app".into()),
        read_only,
        ..database::Config::default()
    }
}

/// Builds a backend; a pinned one serves `app` and refuses any other database.
fn backend(read_only: bool, pinned: bool, page_size: u16) -> MysqlBackend {
    backend_with(&database::Config {
        page_size,
        name: pinned.then(|| "app".into()),
        ..base_db_config(read_only)
    })
}

fn backend_with(database: &database::Config) -> MysqlBackend {
    MysqlBackend::new(
        database,
        Privacy::default(),
        Mode::new(database.read_only, database.name.is_some()),
    )
}

/// Returns a read that runs far longer than any test timeout, tagged by `marker`.
fn slow_sql(marker: &str) -> String {
    format!(
        "SELECT '{marker}' AS m, COUNT(*) AS n FROM information_schema.columns a, \
         information_schema.columns b, information_schema.columns c"
    )
}

/// Polls a second connection until no statement tagged `marker` runs.
async fn assert_statement_gone(marker: &str) {
    let observer = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let sql = format!(
        "SELECT COUNT(*) AS n FROM information_schema.PROCESSLIST \
         WHERE INFO LIKE '%{marker}%' AND ID <> CONNECTION_ID()"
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
            .expect("processlist query");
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

/// Reads the session statement timeout variable for the backend under test.
async fn session_timeout(backend: &MysqlBackend) -> f64 {
    let variable = match database_backend() {
        database::Backend::Mariadb => "max_statement_time",
        _ => "max_execution_time",
    };
    let response = backend
        .read(
            PinnedReadRequest {
                query: format!("SELECT @@SESSION.{variable} AS v"),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("session variable query");
    let value = &response.rows[0]["v"];
    value
        .as_f64()
        .or_else(|| value.as_str().and_then(|v| v.parse().ok()))
        .unwrap_or_else(|| panic!("unexpected {variable} value: {value}"))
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
fn single_connection_backend(query_timeout: u64) -> MysqlBackend {
    backend_with(&single_connection_config(query_timeout))
}

/// Asserts that `result` is a timeout and the pool serves `SELECT 1` again.
async fn assert_timed_out<T>(backend: &MysqlBackend, result: Result<T, ToolError>, marker: &str) {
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

    // Insert a row
    backend
        .write(
            PinnedWriteRequest {
                query: "INSERT INTO users (name, email) VALUES ('Before', 'update@test.com')".into(),
            },
            Some("app".into()),
        )
        .await
        .unwrap();

    // Update it
    backend
        .write(
            PinnedWriteRequest {
                query: "UPDATE users SET name = 'After' WHERE email = 'update@test.com'".into(),
            },
            Some("app".into()),
        )
        .await
        .unwrap();

    // Verify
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
    let Objects::Brief(tables) = response.objects else {
        panic!("expected brief-mode tables");
    };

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
async fn assert_nul_refused(backend: &MysqlBackend, query: &str) {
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
async fn nul_byte_never_leaves_the_connection_stuck() {
    let backend = backend_with(&database::Config {
        query_timeout: 1,
        ..base_db_config(false)
    });
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        for query in [
            "SELECT 1 AS a \0, 2 AS b",
            "SELECT 1 AS a -- x\0y\n, 2 AS b",
            "SELECT 1 AS a # x\0y\n, 2 AS b",
        ] {
            assert_nul_refused(&backend, query).await;
        }
        // The server reads the whole text, so it runs what the validator checked.
        for query in ["SELECT 1 AS a /* \0 */, 2 AS b", "SELECT 'a\0b' AS a, 2 AS b"] {
            let rows = backend
                .read(
                    PinnedReadRequest {
                        query: query.into(),
                        ..Default::default()
                    },
                    None,
                )
                .await
                .expect("NUL outside a line comment runs")
                .rows;
            assert_eq!(rows[0]["b"], 2, "{query:?}");
        }

        let rows = backend
            .read(
                PinnedReadRequest {
                    query: "SELECT 7 AS ok".into(),
                    ..Default::default()
                },
                None,
            )
            .await
            .expect("connection is usable")
            .rows;
        assert_eq!(rows, [serde_json::json!({ "ok": 7 })]);
    })
    .await
    .expect("a NUL must not leave the connection stuck");
}

/// Asserts that `read` and `explain` refuse `sql` under `sql_mode` flag `mode` and run none of it.
async fn assert_mode_refused(mode: &str, sql: &str, table: &str) {
    // A `write` session ends with its call, so the mode comes from the global
    // default; database tests run one at a time, and it is restored before asserting.
    let admin = single_connection_backend(0);
    admin
        .write(
            PinnedWriteRequest {
                query: format!("DROP TABLE IF EXISTS {table}"),
            },
            None,
        )
        .await
        .expect("drop table");
    let global = admin
        .read(
            PinnedReadRequest {
                query: "SELECT @@GLOBAL.sql_mode AS m".into(),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("read global sql_mode")
        .rows[0]["m"]
        .clone();
    let global = global.as_str().expect("sql_mode is a string");
    admin
        .write(
            PinnedWriteRequest {
                query: format!("SET GLOBAL sql_mode = CONCAT(@@GLOBAL.sql_mode, ',{mode}')"),
            },
            None,
        )
        .await
        .expect("set global sql_mode");

    let backend = single_connection_backend(0);
    let read = backend
        .read(
            PinnedReadRequest {
                query: sql.into(),
                ..Default::default()
            },
            None,
        )
        .await;
    let explain = backend
        .explain(
            PinnedExplainRequest {
                query: sql.into(),
                ..Default::default()
            },
            None,
        )
        .await;
    admin
        .write(
            PinnedWriteRequest {
                query: format!("SET GLOBAL sql_mode = '{global}'"),
            },
            None,
        )
        .await
        .expect("restore global sql_mode");

    let refused = SqlError::ModeDependent(format!("sql_mode {mode} is set")).to_string();
    assert_eq!(read.expect_err(sql).to_string(), refused, "{sql}");
    assert_eq!(explain.expect_err(sql).to_string(), refused, "explain {sql}");

    let tables = backend_with(&base_db_config(true))
        .read(PinnedReadRequest { query: format!("SELECT COUNT(*) AS n FROM information_schema.TABLES WHERE TABLE_SCHEMA = 'app' AND TABLE_NAME = '{table}'"), ..Default::default() }, None)
        .await
        .expect("count tables");
    assert_eq!(tables.rows[0]["n"], 0, "{table} was created");
}

#[tokio::test]
async fn read_and_explain_refuse_under_no_backslash_escapes() {
    // The parser reads one string; the server ends it at `\'` and runs the rest.
    assert_mode_refused(
        "NO_BACKSLASH_ESCAPES",
        r"SELECT '\'; CREATE TABLE lexical_nbe (id INT); -- ' AS x",
        "lexical_nbe",
    )
    .await;
}

#[tokio::test]
async fn read_and_explain_refuse_under_ansi_quotes() {
    // The parser reads one string; the server reads a name `\` and runs the rest.
    assert_mode_refused(
        "ANSI_QUOTES",
        r#"SELECT "\"; CREATE TABLE lexical_ansi (id INT); -- " AS x"#,
        "lexical_ansi",
    )
    .await;
}

#[tokio::test]
async fn read_refuses_under_a_multibyte_client_charset() {
    let backend = backend_with(&database::Config {
        charset: Some("gbk".into()),
        ..base_db_config(true)
    });

    let err = backend
        .read(
            PinnedReadRequest {
                query: "SELECT 1".into(),
                ..Default::default()
            },
            None,
        )
        .await
        .expect_err("read refused");
    assert_eq!(
        err.to_string(),
        SqlError::ModeDependent("client charset gbk".into()).to_string()
    );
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
        ("SELECT LOAD_FILE('/etc/passwd')", "app", SqlError::LoadFileBlocked),
        (
            "SELECT * FROM users INTO OUTFILE '/tmp/out'",
            "app",
            SqlError::IntoOutfileBlocked,
        ),
        (
            "SELECT * FROM users INTO DUMPFILE '/tmp/out'",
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
    let Objects::Brief(tables) = response.objects else {
        panic!("expected brief-mode tables");
    };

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
async fn test_uses_default_pool_for_matching_database() {
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = backend
        .objects(PinnedObjectsRequest::default(), Some("app".into()))
        .await
        .unwrap();
    let Objects::Brief(tables) = response.objects else {
        panic!("expected brief-mode tables");
    };

    assert!(
        tables.iter().any(|t| t == "users"),
        "Expected 'users' when explicitly passing default db: {tables:?}"
    );
}

#[tokio::test]
async fn test_server_timeout_mapped_under_zero() {
    if database_backend() != database::Backend::Mariadb {
        eprintln!("skip: needs DBMCP_DB_BACKEND=mariadb");
        return;
    }
    let backend = single_connection_backend(0);
    // A write's session ends with its call: set the timeout in the same call.
    let sql = format!("SET SESSION max_statement_time = 1; {}", slow_sql("qt_mapped_zero"));
    let result = backend.write(PinnedWriteRequest { query: sql }, None).await;
    assert_timed_out(&backend, result, "qt_mapped_zero").await;
}

#[tokio::test]
async fn test_session_timeout_set_from_query_timeout() {
    let backend = backend_with(&database::Config {
        query_timeout: 3,
        ..base_db_config(true)
    });
    let expected = match database_backend() {
        database::Backend::Mariadb => 3.0,
        _ => 3000.0,
    };
    // The time left of the 3 s query timeout when the statement starts.
    let value = session_timeout(&backend).await;
    assert!((expected * 0.97..=expected).contains(&value), "session timeout {value}");
}

#[tokio::test]
async fn test_read_query_timeout_sets_session_timeout() {
    let backend = backend_with(&database::Config {
        query_timeout: 3,
        max_query_timeout: 10,
        ..base_db_config(true)
    });
    let variable = match database_backend() {
        database::Backend::Mariadb => "max_statement_time",
        _ => "max_execution_time",
    };
    let response = backend
        .read(
            PinnedReadRequest {
                query: format!("SELECT @@SESSION.{variable} AS v"),
                timeout: Some(7),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("session variable query");
    let value = &response.rows[0]["v"];
    let value = value
        .as_f64()
        .or_else(|| value.as_str().and_then(|v| v.parse().ok()))
        .expect("numeric session timeout");
    let expected = match database_backend() {
        database::Backend::Mariadb => 7.0,
        _ => 7000.0,
    };
    // The time left of the 7 s call timeout when the statement starts.
    assert!((expected * 0.97..=expected).contains(&value), "{variable} = {value}");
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
    let err = backend
        .read(
            PinnedReadRequest {
                query: "SELECT 1".into(),
                timeout: Some(0),
                ..Default::default()
            },
            None,
        )
        .await
        .expect_err("zero");
    assert_eq!(err.to_string(), "timeout must be at least 1 second");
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
    assert!(session_timeout(&backend).await.abs() < f64::EPSILON);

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
    if database_backend() != database::Backend::Mariadb {
        eprintln!("skip: MySQL's server timeout covers SELECT only");
        return;
    }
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
async fn test_backstop_kills_statement_outside_server_timeout() {
    if database_backend() != database::Backend::Mysql {
        eprintln!("skip: needs DBMCP_DB_BACKEND=mysql");
        return;
    }
    let backend = single_connection_backend(1);
    // MySQL's server timeout covers SELECT only, so DO runs on to the backstop.
    let sql = "DO 'qt_backstop_do', (SELECT COUNT(*) FROM information_schema.columns a, \
               information_schema.columns b, information_schema.columns c)"
        .to_owned();
    let start = std::time::Instant::now();
    let result = backend.write(PinnedWriteRequest { query: sql }, None).await;
    let secs = start.elapsed().as_secs_f64();
    assert!((6.0..9.0).contains(&secs), "backstop fired after {secs:.1}s");
    assert_timed_out(&backend, result, "qt_backstop_do").await;
}

#[tokio::test]
async fn test_backstop_kills_statement_when_session_set_fails() {
    if database_backend() != database::Backend::Mariadb {
        eprintln!("skip: needs DBMCP_DB_BACKEND=mariadb");
        return;
    }
    // Backend mismatch: MariaDB rejects max_execution_time, so the SET only warns
    // and the backstop fires at the timeout, without grace.
    let backend = backend_with(&database::Config {
        backend: database::Backend::Mysql,
        ..single_connection_config(1)
    });
    let start = std::time::Instant::now();
    let result = backend
        .read(
            PinnedReadRequest {
                query: slow_sql("qt_backstop_mismatch"),
                ..Default::default()
            },
            None,
        )
        .await;
    let secs = start.elapsed().as_secs_f64();
    assert!((1.0..3.0).contains(&secs), "backstop fired after {secs:.1}s");
    assert_timed_out(&backend, result, "qt_backstop_mismatch").await;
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
async fn test_list_tables_nonexistent_database_returns_empty() {
    let backend = backend(false, false, database::Config::DEFAULT_PAGE_SIZE);

    // MySQL queries information_schema.TABLES — a nonexistent schema returns
    // zero rows rather than an error.
    let response = backend
        .objects(PinnedObjectsRequest::default(), Some("nonexistent_db_xyz".into()))
        .await
        .unwrap();
    assert!(
        response.objects.is_empty(),
        "Nonexistent database should return empty table list, got: {:?}",
        response.objects
    );
}

#[tokio::test]
async fn test_list_tables_omitted_database_falls_back_to_default() {
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = backend
        .objects(PinnedObjectsRequest::default(), None)
        .await
        .expect("omitted db should default to --db-name");
    let tables = response.objects.as_brief().expect("brief-mode tables");
    assert!(
        tables.iter().any(|t| t == "users"),
        "expected default-database tables, got {tables:?}",
    );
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
        .expect("analyze should return a plan");
    let [row] = response.rows.as_slice() else {
        panic!("expected one plan row, got {:?}", response.rows);
    };
    // MySQL returns a text tree under `EXPLAIN`, MariaDB a JSON document under `ANALYZE`.
    let (column, statistic) = match database_backend() {
        database::Backend::Mariadb => ("ANALYZE", "r_rows"),
        _ => ("EXPLAIN", "actual time"),
    };
    let plan = row[column].as_str().expect("plan column should be a string");
    assert!(plan.contains(statistic), "expected runtime statistics, got: {plan}");
}

#[tokio::test]
async fn test_explain_query_plain_write_blocked() {
    // Every EXPLAIN runs in a read-only transaction, which rejects write statements.
    for read_only in [true, false] {
        let response = backend(read_only, true, database::Config::DEFAULT_PAGE_SIZE)
            .explain(
                PinnedExplainRequest {
                    query: "INSERT INTO users (name, email) VALUES ('x', 'x@x.com')".into(),
                    ..Default::default()
                },
                Some("app".into()),
            )
            .await;
        assert!(
            response.is_err(),
            "Plain EXPLAIN of a write statement must be rejected (read_only={read_only})"
        );
    }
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
                query: "SELECT COUNT(*) AS n FROM information_schema.tables \
             WHERE table_schema = 'app' AND table_name = 'readonly_probe_explain'"
                    .into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .unwrap();
    assert_eq!(rows.rows[0]["n"], 0, "Second statement must not have executed");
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
async fn test_read_query_explain_analyze_write_blocked() {
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);
    for sql in [
        "EXPLAIN ANALYZE DELETE FROM users WHERE id < 0",
        "EXPLAIN DELETE FROM users WHERE id < 0",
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
async fn test_read_query_show_and_describe_return_rows() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);

    for sql in [
        "SHOW TABLES",
        "DESCRIBE users",
        "SHOW DATABASES",
        "SHOW CHARSET",
        "SHOW PROCESSLIST",
    ] {
        let response = backend
            .read(
                PinnedReadRequest {
                    query: sql.into(),
                    ..Default::default()
                },
                Some("app".into()),
            )
            .await
            .unwrap_or_else(|error| panic!("{sql} should pass readQuery: {error:?}"));
        assert!(!response.rows.is_empty(), "{sql} should return rows");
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
async fn test_read_query_null_values() {
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);
    // posts.body can be NULL, and published defaults to 0

    let response = backend
        .read(
            PinnedReadRequest {
                query: "SELECT title, body FROM posts WHERE title = 'My First Post'".into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .unwrap();
    let rows = &response.rows;
    assert_eq!(rows.len(), 1);
    // body should be present (even if not null in seed data, the column exists)
    assert!(rows[0].get("body").is_some(), "body column should be present");
}

#[tokio::test]
async fn test_read_query_use_statement_rejected() {
    // A size-1 pool: every call reuses the connection a leaked USE would taint.
    let backend = single_connection_backend(0);

    let error = backend
        .read(
            PinnedReadRequest {
                query: "USE analytics".into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect_err("USE must be rejected by readQuery");
    assert!(
        error.to_string().contains("USE is not allowed"),
        "expected USE rejection, got: {error}"
    );

    let response = backend
        .read(
            PinnedReadRequest {
                query: "SELECT DATABASE() AS db".into(),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("SELECT DATABASE() runs");
    assert_eq!(response.rows[0]["db"], "app", "default database must stay `app`");
}

#[tokio::test]
async fn test_read_query_show_warnings_rejected() {
    // A size-1 pool: `SHOW WARNINGS` would run on the connection that just warned.
    let backend = single_connection_backend(0);

    backend
        .read(
            PinnedReadRequest {
                query: "SELECT abs(ssn) AS a FROM users WHERE ssn IS NOT NULL LIMIT 1".into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("a query that raises a conversion warning runs");

    for sql in ["SHOW WARNINGS", "SHOW ERRORS", "SHOW COUNT(*) WARNINGS"] {
        let error = backend
            .read(
                PinnedReadRequest {
                    query: sql.into(),
                    ..Default::default()
                },
                Some("app".into()),
            )
            .await
            .expect_err("diagnostics must be rejected by readQuery");
        assert!(
            error
                .to_string()
                .contains("SHOW WARNINGS and SHOW ERRORS are not allowed"),
            "expected diagnostics rejection for {sql}, got: {error}"
        );
    }

    // The server starts a `--` comment at a control character but not at a
    // Unicode space, and ends a `#` comment at a NUL byte.
    for sql in [
        "SHOW --\x01\nWARNINGS",
        "SHOW --\u{a0}\nWARNINGS",
        "SHOW # \0\nWARNINGS",
    ] {
        let error = backend
            .read(
                PinnedReadRequest {
                    query: sql.into(),
                    ..Default::default()
                },
                Some("app".into()),
            )
            .await
            .expect_err("a comment the server reads otherwise must not hide diagnostics");
        assert!(
            error
                .to_string()
                .contains("characters the parser and the server read differently"),
            "expected unreadable-character rejection for {sql:?}, got: {error}"
        );
    }
}

#[tokio::test]
async fn test_executable_comments_rejected() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let smuggled = "SELECT 1 /*M!100000 ; CREATE TABLE readonly_probe_comment(i int) */";

    for sql in [smuggled, "SHOW /*!99999 TABLES */ WARNINGS"] {
        let error = backend
            .read(
                PinnedReadRequest {
                    query: sql.into(),
                    ..Default::default()
                },
                Some("app".into()),
            )
            .await
            .expect_err("readQuery must reject executable comments");
        assert!(
            error.to_string().contains("executable comments"),
            "expected executable-comment rejection for {sql}, got: {error}"
        );
    }
    for analyze in [false, true] {
        let error = backend
            .explain(
                PinnedExplainRequest {
                    query: smuggled.into(),
                    analyze,
                    ..Default::default()
                },
                Some("app".into()),
            )
            .await
            .expect_err("explainQuery must reject executable comments");
        assert!(
            error.to_string().contains("executable comments"),
            "expected executable-comment rejection (analyze: {analyze}), got: {error}"
        );
    }

    let rows = backend
        .read(
            PinnedReadRequest {
                query: "SELECT COUNT(*) AS n FROM information_schema.tables \
             WHERE table_schema = 'app' AND table_name = 'readonly_probe_comment'"
                    .into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("count probe tables");
    assert_eq!(rows.rows[0]["n"], 0, "smuggled statement must not have executed");
}

#[tokio::test]
async fn test_write_query_use_statement_rejected() {
    // A size-1 pool: every call reuses the connection a leaked USE would taint.
    let backend = single_connection_backend(0);

    let error = backend
        .write(
            PinnedWriteRequest {
                query: "USE analytics".into(),
            },
            Some("app".into()),
        )
        .await
        .expect_err("USE must be rejected by writeQuery");
    assert!(
        error.to_string().contains("USE is not allowed"),
        "expected USE rejection, got: {error}"
    );

    // A comment the server reads otherwise must not hide a USE.
    for sql in [
        "SELECT 1 --\u{a0}; USE analytics",
        "SELECT 1 /*!50000 # */ , 'x\n*/; USE analytics; -- '",
    ] {
        let error = backend
            .write(PinnedWriteRequest { query: sql.into() }, Some("app".into()))
            .await
            .expect_err("a hidden USE must be rejected by writeQuery");
        assert!(
            error
                .to_string()
                .contains("characters the parser and the server read differently"),
            "expected unreadable-character rejection for {sql:?}, got: {error}"
        );
    }

    // A statement the parser cannot read must not let a USE beside it through.
    for sql in ["DO 1; USE analytics", "DO 1; /*M! USE analytics */"] {
        let error = backend
            .write(PinnedWriteRequest { query: sql.into() }, Some("app".into()))
            .await
            .expect_err("a USE beside unparseable SQL must be rejected by writeQuery");
        assert!(
            error.to_string().contains("USE is not allowed"),
            "expected USE rejection for {sql:?}, got: {error}"
        );
    }

    let response = backend
        .read(
            PinnedReadRequest {
                query: "SELECT DATABASE() AS db".into(),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("SELECT DATABASE() runs");
    assert_eq!(response.rows[0]["db"], "app", "default database must stay `app`");
}

#[tokio::test]
async fn test_write_query_hidden_use_does_not_stick_to_the_connection() {
    // A size-1 pool: every call reuses the connection a leaked USE would taint.
    let backend = single_connection_backend(0);

    // The parser reads one string from `'a\'` to the final `'`; the server ends it at `\'` and runs the `USE`.
    backend
        .write(
            PinnedWriteRequest {
                query: r"SET SESSION sql_mode = 'NO_BACKSLASH_ESCAPES'; SELECT 'a\'; USE analytics; -- '".into(),
            },
            Some("app".into()),
        )
        .await
        .expect("the parser sees no USE");

    let response = backend
        .read(
            PinnedReadRequest {
                query: "SELECT DATABASE() AS db".into(),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("SELECT DATABASE() runs");
    assert_eq!(response.rows[0]["db"], "app", "default database must stay `app`");
}

#[tokio::test]
async fn test_write_session_variables_do_not_reach_later_calls() {
    let backend = single_connection_backend(0);
    backend
        .write(
            PinnedWriteRequest {
                query: "SET SESSION sql_mode = 'NO_BACKSLASH_ESCAPES', autocommit = 0".into(),
            },
            None,
        )
        .await
        .expect("SET runs");

    let response = backend
        .read(
            PinnedReadRequest {
                query: "SELECT @@SESSION.autocommit AS v".into(),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("a later read sees the default sql_mode");
    assert_eq!(response.rows[0]["v"], 1, "autocommit must be back on");
}

#[tokio::test]
async fn test_write_user_variables_do_not_reach_later_calls() {
    let backend = single_connection_backend(0);
    backend
        .write(
            PinnedWriteRequest {
                query: "SET @leak = 42".into(),
            },
            None,
        )
        .await
        .expect("SET runs");

    let response = backend
        .read(
            PinnedReadRequest {
                query: "SELECT @leak AS v".into(),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("SELECT @leak runs");
    assert_eq!(response.rows[0]["v"], Value::Null, "@leak must be unset");
}

#[tokio::test]
async fn test_write_temporary_tables_do_not_reach_later_calls() {
    let backend = single_connection_backend(0);
    backend
        .write(
            PinnedWriteRequest {
                query: "CREATE TEMPORARY TABLE leak_probe (id INT)".into(),
            },
            None,
        )
        .await
        .expect("CREATE TEMPORARY TABLE runs");

    let error = backend
        .write(
            PinnedWriteRequest {
                query: "DROP TEMPORARY TABLE leak_probe".into(),
            },
            None,
        )
        .await
        .expect_err("the temporary table must be gone");
    assert!(error.to_string().contains("leak_probe"), "{error}");
}

#[tokio::test]
async fn column_rules_writes_do_not_hand_their_session_to_later_calls() {
    let config = single_connection_config(0);
    let backend = MysqlBackend::new(
        &config,
        Privacy::from_config(Some(&privacy::Config {
            key: Some(PRIVACY_TEST_KEY.into()),
            rules: privacy::Rules::new(standard_rules()),
            ..privacy::Config::default()
        }))
        .expect("privacy builds"),
        Mode::new(config.read_only, config.name.is_some()),
    );
    let session = async || {
        ruled_read(&backend, "SELECT CONNECTION_ID() AS id")
            .await
            .expect("read")[0]["id"]
            .clone()
    };

    let before = session().await;
    backend
        .write(
            PinnedWriteRequest {
                query: "DELETE FROM audit WHERE 1 = 0".into(),
            },
            None,
        )
        .await
        .expect("ruled write runs");
    assert_ne!(session().await, before, "the write's session must not be reused");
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
    let response = backend(true, true, database::Config::DEFAULT_PAGE_SIZE)
        .explain(
            PinnedExplainRequest {
                query: "SELECT * FROM users".into(),
                analyze: true,
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("analyze of a SELECT should succeed in read-only mode");
    assert!(!response.rows.is_empty(), "expected a plan");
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

const MY_DB: &str = "app";

async fn collect_all_paged(backend: &MysqlBackend) -> Vec<String> {
    let mut all = Vec::new();
    let mut cursor: Option<dbmcp_server::listing::Cursor> = None;
    loop {
        let response = backend
            .objects(
                PinnedObjectsRequest {
                    cursor: cursor.take(),
                    ..Default::default()
                },
                Some(MY_DB.into()),
            )
            .await
            .expect("list page");
        all.extend(response.objects.into_brief().expect("brief-mode page"));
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
        .objects(PinnedObjectsRequest::default(), Some(MY_DB.into()))
        .await
        .expect("single page");

    let single_page_tables = single_page.objects.into_brief().expect("brief-mode page");
    assert_eq!(
        collected, single_page_tables,
        "paged traversal must yield identical results (and ordering) to a single full page"
    );
    let unique: std::collections::HashSet<&String> = collected.iter().collect();
    assert_eq!(unique.len(), collected.len(), "no duplicates across pages");
}

#[tokio::test]
async fn test_list_tables_respects_configured_page_size() {
    let backend = backend(false, true, 2);
    let first = backend
        .objects(PinnedObjectsRequest::default(), Some(MY_DB.into()))
        .await
        .expect("first page");
    assert_eq!(first.objects.len(), 2, "configured page_size=2 must cap page 1");
    assert!(
        first.next_cursor.is_some(),
        "page 1 must emit nextCursor when total > page_size"
    );
}

async fn collect_all_paged_databases(backend: &MysqlBackend) -> Vec<String> {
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

async fn collect_all_paged_read_query(backend: &MysqlBackend, query: &str) -> Vec<Value> {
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
async fn test_read_query_non_select_show_tables_single_page() {
    // SHOW TABLES is NonSelect; cursor must be ignored (no error, no nextCursor,
    // response identical to the no-cursor call) and all rows returned.
    use dbmcp_server::listing::Cursor;
    let backend = backend(false, true, 2);

    let without_cursor = backend
        .read(
            PinnedReadRequest {
                query: "SHOW TABLES".into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("SHOW TABLES without cursor should succeed");

    let with_cursor = backend
        .read(
            PinnedReadRequest {
                query: "SHOW TABLES".into(),
                cursor: Some(Cursor { offset: 100 }),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("SHOW TABLES with cursor should succeed — cursor must be ignored");

    assert!(without_cursor.next_cursor.is_none());
    assert!(with_cursor.next_cursor.is_none());
    assert_eq!(
        without_cursor.rows, with_cursor.rows,
        "cursor must be silently ignored for non-SELECT statements"
    );
    // SHOW TABLES in `app` returns 25 seeded base tables (users, posts, tags,
    // post_tags, temporal, binary_samples, posts_audit, events_by_year,
    // numeric_samples, audit, orders, policy_hashed, policy_hashed_copy,
    // policy_hashed_default, policy_hashed_generated, policy_hashed_on_update,
    // policy_cascade_parent, policy_cascade_child, policy_hashed_trigger,
    // policy_masked, policy_masked_copy, policy_json, policy_ruled_id,
    // policy_ruled_id_copy, policy_unruled_id) plus
    // 10 seeded views (active_users, active_users_v2, active_orders,
    // active_users_with_check_cascaded, active_users_with_check_local,
    // archived_users, archived_users_invoker, user_metrics_cte,
    // published_posts, users_with_ssn); MySQL's SHOW TABLES lists both. Must
    // not be paginated even with page_size=2.
    let rows = &without_cursor.rows;
    assert_eq!(
        rows.len(),
        35,
        "SHOW TABLES must not be paginated: expected all 35 seeded tables+views, got {}",
        rows.len()
    );
}

#[tokio::test]
async fn test_read_query_non_select_describe_users_single_page() {
    // DESCRIBE is classified as Statement::ExplainTable → NonSelect.
    let backend = backend(false, true, 2);

    let response = backend
        .read(
            PinnedReadRequest {
                query: "DESCRIBE users".into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("DESCRIBE users should succeed");

    assert!(response.next_cursor.is_none(), "DESCRIBE must not paginate");
    // users has 4 columns (id, name, email, created_at); DESCRIBE must not be
    // capped by page_size=2.
    let rows = &response.rows;
    assert!(
        rows.len() >= 4,
        "DESCRIBE users must return all columns, got {}",
        rows.len()
    );
}

#[tokio::test]
async fn test_read_query_returns_non_null_temporal_columns() {
    // Feature 038: MySQL temporal columns must round-trip as ISO 8601 strings.
    // TIMESTAMP is stored in UTC, so it carries a Z like PostgreSQL's
    // TIMESTAMPTZ; DATE, TIME, and DATETIME are naive (no offset).
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = backend
        .read(
            PinnedReadRequest {
                query: "SELECT `date`, `time`, `datetime`, `timestamp` FROM temporal WHERE id = 1".into(),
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
    assert_eq!(arr[0]["datetime"], "2026-04-20T14:30:00", "DATETIME → naive ISO 8601");
    assert_eq!(arr[0]["timestamp"], "2026-04-20T14:30:00Z", "TIMESTAMP → UTC ISO 8601");
}

#[tokio::test]
async fn test_read_query_temporal_values_out_of_range_keep_server_text() {
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = backend
        .read(
            PinnedReadRequest {
                query: "SELECT `date`, `time`, `datetime`, `timestamp`, SEC_TO_TIME(-3600) AS negative, \
                TIMEDIFF('2026-01-03 00:00:00', '2026-01-01 00:00:00') AS two_days \
                FROM temporal WHERE id = 2"
                    .into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("temporal SELECT should succeed");

    let row = &response.rows[0];
    assert_eq!(row["date"], "0000-00-00");
    assert_eq!(row["time"], "838:59:59");
    assert_eq!(row["datetime"], "0000-00-00 00:00:00");
    assert_eq!(row["timestamp"], "0000-00-00 00:00:00");
    assert_eq!(row["negative"], "-01:00:00");
    assert_eq!(row["two_days"], "48:00:00");
}

#[tokio::test]
async fn test_read_query_blob_is_base64_varbinary_is_text() {
    // BLOB is always base64, even when its bytes are valid UTF-8; VARBINARY
    // keeps the UTF-8-first decode for MySQL 9 information_schema columns.
    // A `_bin`-collated TEXT column carries the BINARY flag, so sqlx names it
    // BLOB, but it is text and must stay text.
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = backend
        .read(
            PinnedReadRequest {
                query: "SELECT `blob`, `varbinary`, `text_bin`, `point` FROM binary_samples WHERE id = 1".into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("binary SELECT should succeed");

    let arr = &response.rows;
    assert_eq!(arr.len(), 1, "binary_samples seeds exactly one row");
    assert_eq!(arr[0]["blob"], "aGVsbG8=", "BLOB → base64");
    assert_eq!(arr[0]["varbinary"], "hello", "VARBINARY → UTF-8 text");
    assert_eq!(arr[0]["text_bin"], "hello", "utf8mb4_bin TEXT → text");
    assert_eq!(arr[0]["point"], "AAAAAAEBAAAAAAAAAAAA8D8AAAAAAAAAQA==");
}

#[tokio::test]
async fn test_read_query_vector_is_number_array() {
    // MySQL 9 tags VECTOR on the wire (0xf2): a JSON array of numbers.
    // MariaDB sends VECTOR as plain VARBINARY, so it stays base64.
    // VECTOR arrived in MySQL 9.0 and MariaDB 11.7.
    let version = server_version().await;
    let (sql, expected, vector) = match database_backend() {
        database::Backend::Mariadb => (
            "SELECT VEC_FromText('[1.5,2,3]') AS v",
            Value::from("AADAPwAAAEAAAEBA"),
            version >= Line::new(11, 7),
        ),
        _ => (
            "SELECT STRING_TO_VECTOR('[1.5,2,3]') AS v",
            serde_json::json!([1.5, 2.0, 3.0]),
            version >= Line::new(9, 0),
        ),
    };

    let result = backend(true, true, database::Config::DEFAULT_PAGE_SIZE)
        .read(
            PinnedReadRequest {
                query: sql.into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await;

    if !vector {
        let error = result.expect_err("no VECTOR functions before MySQL 9.0 / MariaDB 11.7");
        assert!(error.to_string().contains("1305"), "{error}");
        return;
    }
    let response = result.expect("VECTOR SELECT should succeed");
    assert_eq!(response.rows[0]["v"], expected);
}

#[tokio::test]
async fn test_read_query_json_column_shape_per_flavour() {
    // MariaDB JSON is LONGTEXT; sqlx ignores its `format=json` marker (#330).
    // When that lands, the MariaDB arm becomes an object: update the docs too.
    let expected = serde_json::json!({
        "contact": {"name": "Alice Johnson", "email": "alice@example.com", "phone": "+14155552671"},
        "address": {"city": "San Francisco", "country": "USA"},
    });

    let response = backend(true, true, database::Config::DEFAULT_PAGE_SIZE)
        .read(
            PinnedReadRequest {
                query: "SELECT metadata FROM users WHERE name = 'Alice Johnson'".into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("JSON column SELECT should succeed");

    let metadata = &response.rows[0]["metadata"];
    match database_backend() {
        database::Backend::Mariadb => {
            let text = metadata.as_str().expect("MariaDB JSON should arrive as a string");
            let parsed: Value = serde_json::from_str(text).expect("MariaDB JSON string should parse");
            assert_eq!(parsed, expected);
        }
        _ => assert_eq!(metadata, &expected),
    }
}

#[tokio::test]
async fn test_read_query_describe_types_are_text() {
    // DESCRIBE's `Type` column is `_bin`-collated text that sqlx names BLOB.
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = backend
        .read(
            PinnedReadRequest {
                query: "DESCRIBE users".into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("DESCRIBE users should succeed");

    let id = response
        .rows
        .iter()
        .find(|row| row["Field"] == "id")
        .expect("users has an id column");
    // MySQL reports `int`, MariaDB keeps the display width: `int(11)`.
    assert!(
        id["Type"].as_str().is_some_and(|t| t.starts_with("int")),
        "DESCRIBE Type must be plain text: {id}"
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
        "expected seeded active_users view in {names:?}"
    );
    assert!(
        names.contains(&"published_posts".to_string()),
        "expected seeded published_posts view in {names:?}"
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
    assert!(
        !names.contains(&"users".to_string()),
        "base table `users` must not appear in listViews, got {names:?}"
    );
    assert!(
        !names.contains(&"posts".to_string()),
        "base table `posts` must not appear in listViews, got {names:?}"
    );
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
async fn test_list_views_omitted_database_falls_back_to_default() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::View,
                ..Default::default()
            },
            None,
        )
        .await
        .expect("omitted db should default to --db-name");
    assert!(
        !response.objects.as_brief().expect("brief").is_empty(),
        "default db has seeded views, got {:?}",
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
    assert!(names.is_empty(), "analytics has no triggers, got {names:?}");
}

#[tokio::test]
async fn test_list_triggers_omitted_database_falls_back_to_default() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Trigger,
                ..Default::default()
            },
            None,
        )
        .await
        .expect("omitted db should default to --db-name");
    assert!(
        !response.objects.is_empty(),
        "default db has seeded triggers, got {:?}",
        response.objects
    );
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
    let expected = [
        "posts_audit_after_delete".to_string(),
        "posts_audit_after_insert".to_string(),
        "posts_audit_after_update".to_string(),
        "users_audit_after_insert".to_string(),
    ];
    assert_eq!(names, &expected, "got {names:?}");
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
    // Mirrors the `listTables` contract: LIKE wildcards (`%`, `_`) are exposed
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
    for payload in ["'", ";", "--", "\\", "`", "/* */"] {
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
    let paged = backend(false, true, 2);
    let mut all = Vec::new();
    let mut cursor = None;
    loop {
        let response = paged
            .objects(
                PinnedObjectsRequest {
                    kind: ObjectKind::Trigger,
                    cursor: cursor.take(),
                    search: Some("audit".into()),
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
                search: Some("audit".into()),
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
async fn test_list_triggers_arbitrary_database_identifier_is_bound_as_literal() {
    // The database value is parameter-bound to `TRIGGER_SCHEMA = ?` and never
    // interpolated into SQL. SQL meta-characters (`;`, `'`, `"`, `` ` ``)
    // therefore reach the engine as literal schema names and produce empty
    // results. This test pins the parameter-binding path against injection.
    let backend = backend(true, false, database::Config::DEFAULT_PAGE_SIZE);
    for bound in ["shop;DROP", "shop'", "shop\"", "shop`"] {
        let result = backend
            .objects(
                PinnedObjectsRequest {
                    kind: ObjectKind::Trigger,
                    ..Default::default()
                },
                Some(bound.into()),
            )
            .await
            .unwrap_or_else(|e| panic!("expected bound-literal handling, got error: {e:?} for {bound:?}"));
        assert!(
            result.objects.as_brief().expect("brief").is_empty(),
            "non-existent schema {bound:?} should return empty list, got {:?}",
            result.objects
        );
    }
}

#[tokio::test]
async fn test_list_triggers_detailed_returns_keyed_object_with_all_fields() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Trigger,
                search: Some("posts_audit_after_insert".into()),
                detail: Detail::Full,
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("list_triggers");

    let objects = response.objects.as_detailed().expect("detailed mode");
    assert_eq!(objects.len(), 1, "expected one match, got {objects:?}");
    let entry = objects
        .get("posts_audit_after_insert")
        .expect("posts_audit_after_insert key present");

    let obj = entry.as_object().expect("entry is object");
    let expected_keys = [
        "schema",
        "table",
        "timing",
        "events",
        "activationLevel",
        "definition",
        "sqlMode",
        "characterSetClient",
        "collationConnection",
        "databaseCollation",
    ];
    for key in expected_keys {
        assert!(obj.contains_key(key), "missing key {key:?} in {obj:?}");
    }
    assert_eq!(obj.len(), expected_keys.len(), "unexpected extra keys: {obj:?}");
    for forbidden in ["status", "functionName", "created", "name"] {
        assert!(
            !obj.contains_key(forbidden),
            "forbidden key {forbidden:?} present in {obj:?}"
        );
    }

    assert_eq!(obj.get("schema").and_then(Value::as_str), Some("app"));
    assert_eq!(obj.get("table").and_then(Value::as_str), Some("posts"));
    assert_eq!(obj.get("timing").and_then(Value::as_str), Some("AFTER"));
    assert_eq!(
        obj.get("events").and_then(Value::as_array).map(Vec::len),
        Some(1),
        "events must be a single-element array, got {:?}",
        obj.get("events")
    );
    assert_eq!(
        obj.get("events")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_str),
        Some("INSERT")
    );
    assert_eq!(obj.get("activationLevel").and_then(Value::as_str), Some("ROW"));
}

#[tokio::test]
async fn test_list_triggers_detailed_definition_uses_canonical_definer_form() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Trigger,
                search: Some("posts_audit_after_insert".into()),
                detail: Detail::Full,
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("list_triggers");

    let objects = response.objects.as_detailed().expect("detailed mode");
    let entry = objects.get("posts_audit_after_insert").expect("entry present");
    let definition = entry
        .get("definition")
        .and_then(Value::as_str)
        .expect("definition string");

    // Canonical form: starts with `CREATE DEFINER=` followed by backtick-quoted user/host.
    assert!(
        definition.starts_with("CREATE DEFINER=`"),
        "expected canonical DEFINER form, got: {definition:?}"
    );
    assert!(
        definition.contains("`@`"),
        "expected `@` separator, got: {definition:?}"
    );
    assert!(
        definition.contains(" TRIGGER `posts_audit_after_insert`"),
        "expected backtick-quoted trigger name, got: {definition:?}"
    );
    // Must not be the legacy single-quoted form.
    assert!(
        !definition.starts_with("CREATE DEFINER='"),
        "legacy single-quoted DEFINER form leaked: {definition:?}"
    );
}

#[tokio::test]
async fn test_list_triggers_detailed_definition_matches_canonical_create_trigger() {
    // Asserts the structural shape of the reconstructed `definition` against
    // a known fixture — every component (DEFINER, TRIGGER name, timing/event,
    // ON table, FOR EACH ROW, body) is present in the expected order.
    //
    // Note: full byte-identity with `SHOW CREATE TRIGGER` is **not** asserted
    // here because MySQL 9 and MariaDB 12 disagree on the engine-emitted
    // form (MariaDB qualifies trigger and table names with the schema and
    // adds whitespace before `FOR EACH ROW`; MySQL emits the unqualified
    // single-line form). The reconstruction matches MySQL's canonical form;
    // both engines accept it as a valid `CREATE TRIGGER` body.
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Trigger,
                search: Some("posts_audit_after_insert".into()),
                detail: Detail::Full,
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("list_triggers");
    let objects = response.objects.as_detailed().expect("detailed mode");
    let definition = objects
        .get("posts_audit_after_insert")
        .and_then(|e| e.get("definition"))
        .and_then(Value::as_str)
        .expect("definition string");

    for needle in [
        "CREATE DEFINER=`",
        "`@`",
        " TRIGGER `posts_audit_after_insert`",
        " AFTER INSERT",
        " ON `posts`",
        " FOR EACH ROW ",
        "INSERT INTO",
    ] {
        assert!(
            definition.contains(needle),
            "definition missing {needle:?}: {definition:?}"
        );
    }
}

#[tokio::test]
async fn test_list_triggers_detailed_per_event_returns_single_element_events_array() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Trigger,
                search: Some("posts_audit_after".into()),
                detail: Detail::Full,
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("list_triggers");

    let objects = response.objects.as_detailed().expect("detailed mode");
    let cases = [
        ("posts_audit_after_delete", "DELETE"),
        ("posts_audit_after_insert", "INSERT"),
        ("posts_audit_after_update", "UPDATE"),
    ];
    for (name, expected_event) in cases {
        let entry = objects.get(name).unwrap_or_else(|| panic!("{name} missing"));
        let events = entry
            .get("events")
            .and_then(Value::as_array)
            .unwrap_or_else(|| panic!("{name} events not array"));
        assert_eq!(events.len(), 1, "{name} events must have exactly one element");
        assert_eq!(
            events[0].as_str(),
            Some(expected_event),
            "{name} expected events=[{expected_event:?}]"
        );
    }
}

#[tokio::test]
async fn test_list_triggers_detailed_session_context_fields_are_populated() {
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

    let objects = response.objects.as_detailed().expect("detailed mode");
    assert!(!objects.is_empty(), "expected at least one audit trigger");
    for (name, entry) in objects {
        for field in [
            "sqlMode",
            "characterSetClient",
            "collationConnection",
            "databaseCollation",
        ] {
            let value = entry.get(field).and_then(Value::as_str);
            assert!(
                value.is_some_and(|v| !v.is_empty()),
                "{name}.{field} must be a non-empty string, got {value:?}"
            );
        }
    }
}

#[tokio::test]
async fn test_list_triggers_detailed_definition_round_trips_multiline_body() {
    // The seeded `users_audit_after_insert` carries a multi-statement body
    // containing a literal newline and a single-quote — covers spec Edge Case
    // "trigger body contains literal newlines or quote characters".
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Trigger,
                search: Some("users_audit_after_insert".into()),
                detail: Detail::Full,
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("list_triggers");

    let objects = response.objects.as_detailed().expect("detailed mode");
    let definition = objects
        .get("users_audit_after_insert")
        .and_then(|e| e.get("definition"))
        .and_then(Value::as_str)
        .expect("definition string");

    // Engine divergence: MySQL 9 stores `ACTION_STATEMENT` with the literal
    // newline; MariaDB 12 stores it as the escape sequence `\n`. Both forms
    // are valid round-trips of the seeded body. Accept either presentation.
    let has_real_newline = definition.contains("a note\nspans two lines");
    let has_escape = definition.contains("a note\\nspans two lines");
    assert!(
        has_real_newline || has_escape,
        "expected literal newline (or `\\n` escape on MariaDB) preserved in body, got: {definition:?}"
    );
    assert!(
        definition.contains("'a note"),
        "expected single-quoted string literal in body, got: {definition:?}"
    );
}

#[tokio::test]
async fn test_list_triggers_detailed_search_narrows_payload() {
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

    let objects = response.objects.as_detailed().expect("detailed mode");
    for name in objects.keys() {
        assert!(
            name.contains("audit"),
            "non-matching trigger {name:?} appeared in audit-filtered detailed payload"
        );
    }
    // Non-audit triggers must NOT appear.
    for forbidden in ["users_before_insert", "posts_before_update", "posts_after_insert"] {
        assert!(
            !objects.contains_key(forbidden),
            "{forbidden} must be excluded from audit-filtered payload"
        );
    }
}

#[tokio::test]
async fn test_list_triggers_detailed_paginates() {
    let paged = backend(false, true, 2);
    let mut all = Vec::new();
    let mut cursor = None;
    loop {
        let response = paged
            .objects(
                PinnedObjectsRequest {
                    kind: ObjectKind::Trigger,
                    cursor: cursor.take(),
                    search: Some("audit".into()),
                    detail: Detail::Full,
                },
                Some("app".into()),
            )
            .await
            .expect("list_triggers paginated");
        let objects = response.objects.as_detailed().expect("detailed");
        assert!(objects.len() <= 2, "page exceeds page_size: {}", objects.len());
        all.extend(objects.keys().cloned());
        cursor = response.next_cursor;
        if cursor.is_none() {
            break;
        }
    }

    let single = backend(true, true, database::Config::DEFAULT_PAGE_SIZE)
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
        .expect("single-page list_triggers");
    let single_keys: Vec<String> = single
        .objects
        .as_detailed()
        .expect("detailed")
        .keys()
        .cloned()
        .collect();
    assert_eq!(
        all, single_keys,
        "paginated detailed traversal should equal single-page key order"
    );
}

#[tokio::test]
async fn test_list_triggers_detailed_sort_is_deterministic() {
    // MySQL/MariaDB enforce per-schema trigger-name uniqueness via the
    // `(TRIGGER_SCHEMA, TRIGGER_NAME)` primary key on
    // `information_schema.TRIGGERS`, so `ORDER BY TRIGGER_NAME` alone is a
    // total order for a single-schema listing. This test asserts
    // deterministic name-ordering across consecutive calls (cursor stability
    // depends on it).
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let mut calls = Vec::new();
    for _ in 0..3 {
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
        let keys: Vec<String> = response
            .objects
            .as_detailed()
            .expect("detailed")
            .keys()
            .cloned()
            .collect();
        calls.push(keys);
    }
    assert!(
        calls.windows(2).all(|w| w[0] == w[1]),
        "non-deterministic order: {calls:?}"
    );
}

#[tokio::test]
async fn test_list_tables_detailed_triggers_use_canonical_definer_form() {
    // Cross-tool regression: the list_tables `triggers_info` CTE was migrated
    // from `QUOTE(tr.DEFINER)` to canonical `DEFINER=`<user>`@`<host>`` form
    // as part of Clarification Q1. Verify here so a future revert is caught.
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .objects(
            PinnedObjectsRequest {
                search: Some("posts".into()),
                detail: Detail::Full,
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("list_tables");

    let objects = response.objects.as_detailed().expect("detailed mode");
    let posts = objects.get("posts").expect("posts table present");
    let triggers = posts.get("triggers").and_then(Value::as_array).expect("triggers array");
    assert!(!triggers.is_empty(), "posts has at least one seeded trigger");

    for trigger in triggers {
        let definition = trigger
            .get("definition")
            .and_then(Value::as_str)
            .expect("trigger definition");
        assert!(
            definition.starts_with("CREATE DEFINER=`"),
            "list_tables trigger definition not in canonical form: {definition:?}"
        );
        assert!(
            !definition.starts_with("CREATE DEFINER='"),
            "legacy single-quoted DEFINER leaked in list_tables: {definition:?}"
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

#[tokio::test]
async fn test_list_procedures_excludes_functions() {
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
    for func_name in ["calc_total", "double_it"] {
        assert!(
            !names.contains(&func_name.to_string()),
            "function `{func_name}` leaked into listProcedures output: {names:?}"
        );
    }
}

#[tokio::test]
async fn test_list_routines_empty_for_empty_database() {
    let backend = backend(true, false, database::Config::DEFAULT_PAGE_SIZE);
    let functions = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Function,
                ..Default::default()
            },
            Some("analytics".into()),
        )
        .await
        .expect("list_functions");
    assert!(
        functions.objects.is_empty(),
        "analytics has no functions, got {:?}",
        functions.objects
    );

    let procedures = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Procedure,
                ..Default::default()
            },
            Some("analytics".into()),
        )
        .await
        .expect("list_procedures");
    assert!(
        procedures.objects.is_empty(),
        "analytics has no procedures, got {:?}",
        procedures.objects
    );
}

// ----- listTables enrichment (spec 047) -----

async fn brief_tables(backend: &MysqlBackend, search: Option<&str>) -> Vec<String> {
    let response = backend
        .objects(
            PinnedObjectsRequest {
                search: search.map(str::to_owned),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("brief list_tables");
    response.objects.into_brief().expect("brief mode")
}

async fn detailed_objects(backend: &MysqlBackend, search: &str) -> indexmap::IndexMap<String, Value> {
    let response = backend
        .objects(
            PinnedObjectsRequest {
                search: Some(search.into()),
                detail: Detail::Full,
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("detailed list_tables");
    response.objects.as_detailed().expect("detailed mode").clone()
}

#[tokio::test]
async fn list_tables_brief_excludes_views() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let names = brief_tables(&backend, None).await;
    for view in ["active_users", "published_posts"] {
        assert!(
            !names.contains(&view.to_string()),
            "FR-014a violated: view `{view}` leaked into brief listTables: {names:?}",
        );
    }
    assert!(
        names.contains(&"posts".to_string()),
        "expected base table `posts` in {names:?}",
    );
}

#[tokio::test]
async fn list_tables_brief_search_is_case_insensitive() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let lower = brief_tables(&backend, Some("post")).await;
    let upper = brief_tables(&backend, Some("POST")).await;
    let mixed = brief_tables(&backend, Some("Post")).await;
    assert_eq!(lower, upper, "case-insensitive: lower vs upper");
    assert_eq!(lower, mixed, "case-insensitive: lower vs mixed");
    assert!(
        lower.iter().all(|n| n.to_lowercase().contains("post")),
        "every match must contain 'post' case-insensitively: {lower:?}",
    );
}

#[tokio::test]
async fn list_tables_brief_search_wildcards() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    // `_` matches any single char — `post_` would match "posts" (s) and "posts_audit" up to underscore? actually
    // LIKE 'post_' matches exactly 5 chars starting with "post". Use CONCAT('%', ?, '%') so 'post_' embeds.
    let underscore = brief_tables(&backend, Some("post_")).await;
    assert!(
        underscore.iter().any(|n| n == "post_tags" || n == "posts_audit"),
        "underscore wildcard should match `post_tags` or `posts_audit`: {underscore:?}",
    );

    // Literal `%` is *not* escaped — passing '%post%' is the same as 'post' wrapped in CONCAT.
    let pct = brief_tables(&backend, Some("%post%")).await;
    assert!(
        pct.iter().any(|n| n == "posts"),
        "percent wildcard should match `posts`: {pct:?}",
    );
}

#[tokio::test]
async fn list_tables_brief_pagination_under_search() {
    let backend = backend(false, true, 1);
    let mut collected = Vec::new();
    let mut cursor = None;
    loop {
        let response = backend
            .objects(
                PinnedObjectsRequest {
                    cursor: cursor.take(),
                    search: Some("post".into()),
                    ..Default::default()
                },
                Some("app".into()),
            )
            .await
            .expect("paged brief search");
        let page = response.objects.into_brief().expect("brief mode");
        assert!(page.len() <= 1, "page_size=1 caps to 1 per page");
        collected.extend(page);
        match response.next_cursor {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }
    assert!(
        collected.iter().all(|n| n.to_lowercase().contains("post")),
        "paged search must apply filter consistently: {collected:?}",
    );
    assert!(
        collected.contains(&"posts".to_string()) && collected.contains(&"post_tags".to_string()),
        "paged search must yield expected matches: {collected:?}",
    );
    // Order is server-determined (collation: utf8mb4_general_ci on MariaDB
    // sorts `_` after letters; binary collation sorts it before). Just check
    // the collected sequence has no duplicates and matches the engine's sort.
    let mut dedup = collected.clone();
    dedup.sort();
    dedup.dedup();
    assert_eq!(
        dedup.len(),
        collected.len(),
        "paged sequence has duplicates: {collected:?}"
    );
}

#[tokio::test]
async fn list_tables_detailed_returns_keyed_object() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let objects = detailed_objects(&backend, "posts").await;
    assert!(objects.contains_key("posts"), "expected `posts` key: {objects:?}");
    for (name, value) in &objects {
        assert!(value.is_object(), "value for `{name}` must be a JSON object: {value}");
    }
}

#[tokio::test]
async fn list_tables_detailed_includes_check_constraint() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let objects = detailed_objects(&backend, "posts").await;
    let posts = objects.get("posts").expect("posts entry");
    let constraints = posts["constraints"].as_array().expect("constraints array");
    let check = constraints
        .iter()
        .find(|c| c["type"] == "CHECK" && c["name"] == "posts_user_id_positive")
        .expect("seeded CHECK constraint must surface");
    assert_eq!(check["columns"], serde_json::json!([]));
    let definition = check["definition"].as_str().expect("CHECK definition is text");
    assert!(
        definition.contains("user_id"),
        "CHECK definition must reference user_id: {definition}",
    );
}

#[tokio::test]
async fn list_tables_detailed_marks_partitioned_table() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let objects = detailed_objects(&backend, "events_by_year").await;
    let events = objects.get("events_by_year").expect("events_by_year entry");
    assert_eq!(events["kind"], "PARTITIONED_TABLE");

    let plain = detailed_objects(&backend, "tags").await;
    let tags = plain.get("tags").expect("tags entry");
    assert_eq!(tags["kind"], "TABLE", "non-partitioned table stays kind=TABLE");
}

#[tokio::test]
async fn list_tables_detailed_synthesises_index_definitions() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let objects = detailed_objects(&backend, "posts").await;
    let posts = objects.get("posts").expect("posts entry");
    let indexes = posts["indexes"].as_array().expect("indexes array");

    let by_name = |n: &str| {
        indexes
            .iter()
            .find(|i| i["name"] == n)
            .unwrap_or_else(|| panic!("missing index `{n}` in {indexes:?}"))
    };

    let pk = by_name("PRIMARY");
    assert_eq!(pk["primary"], true);
    assert_eq!(pk["unique"], true);
    let pk_def = pk["definition"].as_str().expect("PK definition");
    assert!(pk_def.starts_with("PRIMARY KEY"), "PK definition shape: {pk_def}");
    assert!(pk_def.contains("USING BTREE"), "PK uses BTREE: {pk_def}");

    let unique = by_name("posts_user_title_uidx");
    assert_eq!(unique["unique"], true);
    assert_eq!(unique["primary"], false);
    let unique_def = unique["definition"].as_str().expect("UNIQUE definition");
    assert!(
        unique_def.starts_with("CREATE UNIQUE INDEX"),
        "composite UNIQUE definition shape: {unique_def}",
    );

    let fts = by_name("posts_body_fts");
    assert_eq!(fts["method"], "fulltext");
    let fts_def = fts["definition"].as_str().expect("FULLTEXT definition");
    assert!(
        fts_def.contains("FULLTEXT INDEX") && fts_def.contains("USING FULLTEXT"),
        "FULLTEXT index definition shape: {fts_def}",
    );

    let secondary = by_name("posts_published_idx");
    assert_eq!(secondary["unique"], false);
    let sec_def = secondary["definition"].as_str().expect("BTREE definition");
    assert!(
        sec_def.starts_with("CREATE INDEX") && sec_def.contains("USING BTREE"),
        "secondary BTREE definition shape: {sec_def}",
    );
}

#[tokio::test]
async fn list_tables_detailed_generated_column_expression_in_default() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let objects = detailed_objects(&backend, "users").await;
    let users = objects.get("users").expect("users entry");
    let columns = users["columns"].as_array().expect("columns array");
    let display = columns
        .iter()
        .find(|c| c["name"] == "display_name")
        .expect("display_name column present");
    let default = display["default"].as_str().expect("generated column default text");
    assert!(
        default.contains("name") && default.contains("email"),
        "generated column default must carry GENERATION_EXPRESSION: {default}",
    );
    assert!(
        display.get("generated").is_none(),
        "FR/Q3: no separate `generated` field — expression rides in `default`: {display}",
    );
}

#[tokio::test]
async fn list_tables_detailed_triggers_reconstruct_create_trigger() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let objects = detailed_objects(&backend, "posts").await;
    let posts = objects.get("posts").expect("posts entry");
    let triggers = posts["triggers"].as_array().expect("triggers array");
    let trigger = triggers
        .iter()
        .find(|t| t["name"] == "posts_after_insert")
        .expect("seeded posts_after_insert trigger");
    let definition = trigger["definition"].as_str().expect("trigger definition text");
    assert!(
        definition.starts_with("CREATE DEFINER="),
        "definition prefix: {definition}"
    );
    assert!(
        definition.contains("AFTER INSERT ON"),
        "timing+event in definition: {definition}"
    );
    assert!(
        definition.contains("FOR EACH ROW"),
        "row scope in definition: {definition}"
    );
    assert!(
        definition.contains("posts_audit"),
        "action statement preserved in definition: {definition}",
    );
    assert_eq!(trigger["enabled"], true, "MySQL/MariaDB triggers always enabled");
}

#[tokio::test]
async fn list_tables_detailed_comments_trimmed_to_null_when_empty() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);

    let objects = detailed_objects(&backend, "posts").await;
    let posts = objects.get("posts").expect("posts entry");
    assert_eq!(
        posts["comment"],
        Value::String("Blog post entries.".into()),
        "seeded TABLE COMMENT must surface verbatim",
    );
    let columns = posts["columns"].as_array().expect("columns");
    let body = columns.iter().find(|c| c["name"] == "body").expect("body column");
    assert_eq!(
        body["comment"],
        Value::String("Markdown-encoded post body.".into()),
        "seeded COLUMN COMMENT must surface verbatim",
    );

    let plain = detailed_objects(&backend, "tags").await;
    let tags = plain.get("tags").expect("tags entry");
    assert!(
        tags["comment"].is_null(),
        "absent TABLE COMMENT must be null, not empty string"
    );
    let tag_cols = tags["columns"].as_array().expect("tags columns");
    let id = tag_cols.iter().find(|c| c["name"] == "id").expect("id column");
    assert!(
        id["comment"].is_null(),
        "absent COLUMN COMMENT must be null, not empty string"
    );
}

#[tokio::test]
async fn list_tables_detailed_search_preserves_filter_across_pages() {
    let backend = backend(false, true, 1);
    let mut collected = Vec::new();
    let mut cursor = None;
    loop {
        let response = backend
            .objects(
                PinnedObjectsRequest {
                    cursor: cursor.take(),
                    search: Some("post".into()),
                    detail: Detail::Full,
                    ..Default::default()
                },
                Some("app".into()),
            )
            .await
            .expect("paged detailed search");
        let page = response.objects.as_detailed().expect("detailed mode");
        assert!(page.len() <= 1, "page_size=1 caps to 1 per page");
        collected.extend(page.keys().cloned());
        match response.next_cursor {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }
    assert!(
        collected.iter().all(|n| n.to_lowercase().contains("post")),
        "detailed pagination must apply the filter on every page: {collected:?}",
    );
    assert!(
        collected.contains(&"posts".to_string()) && collected.contains(&"post_tags".to_string()),
        "detailed paged search must yield expected matches: {collected:?}",
    );
}

#[tokio::test]
async fn list_tables_detailed_excludes_system_schemas_passes_through_validation() {
    // The active-database identifier reaches the SQL via per-backend quoting;
    // `information_schema` is a normal name and the call succeeds, returning
    // whatever metadata that schema's TABLE rows expose. Regression pin.
    let backend = backend(true, false, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .objects(
            PinnedObjectsRequest {
                detail: Detail::Full,
                ..Default::default()
            },
            Some("information_schema".into()),
        )
        .await
        .expect("information_schema is identifier-valid");
    let objects = response.objects.as_detailed().expect("detailed mode");
    for (name, value) in objects {
        assert_eq!(
            value["schema"], "information_schema",
            "every entry from information_schema must report that schema, got `{name}`: {value}",
        );
    }
}

#[tokio::test]
async fn list_tables_detailed_omits_inner_name_field() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let objects = detailed_objects(&backend, "post").await;
    assert!(!objects.is_empty(), "fixture must yield at least one match");
    for (key, value) in &objects {
        assert!(
            value.get("name").is_none(),
            "value for `{key}` must not carry redundant `name`: {value}",
        );
    }
}

#[tokio::test]
async fn list_tables_detailed_iteration_order_matches_brief_sort() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let brief = brief_tables(&backend, Some("post")).await;
    let detailed = detailed_objects(&backend, "post").await;
    let detailed_keys: Vec<String> = detailed.keys().cloned().collect();
    assert_eq!(
        brief, detailed_keys,
        "detailed key order must match brief alphabetical order — FR-010",
    );
}

#[tokio::test]
async fn list_tables_detailed_empty_page_is_empty_object() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let objects = detailed_objects(&backend, "zzznosuchprefix").await;
    assert!(
        objects.is_empty(),
        "no-match search must yield empty map (serialises as `{{}}`): {objects:?}",
    );
}

// ----- listFunctions enrichment (spec 058) -----

#[tokio::test]
async fn test_list_functions_search_filter_returns_only_matches() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Function,
                search: Some("order".into()),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("list_functions");

    let names = response.objects.as_brief().expect("brief mode");
    let expected = [
        "calc_order_subtotal".to_string(),
        "calc_order_total".to_string(),
        "recalc_order_total_v2".to_string(),
    ];
    assert_eq!(names, &expected, "got {names:?}");
}

#[tokio::test]
async fn test_list_functions_search_is_case_insensitive() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let upper = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Function,
                search: Some("ORDER".into()),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("upper");
    let lower = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Function,
                search: Some("order".into()),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("lower");
    assert_eq!(upper.objects.as_brief(), lower.objects.as_brief());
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
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let plain = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Function,
                search: Some("order".into()),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("plain");
    let with_wildcard = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Function,
                search: Some("%order%".into()),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("wildcard");
    assert_eq!(plain.objects.as_brief(), with_wildcard.objects.as_brief());
}

#[tokio::test]
async fn test_list_functions_search_sql_meta_payloads_are_safe() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    for payload in [
        "'",
        ";",
        "--",
        "\\",
        "`",
        "/* */",
        "'; DROP FUNCTION calc_order_total; --",
    ] {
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
    let paged = backend(false, true, 2);
    let mut all = Vec::new();
    let mut cursor = None;
    loop {
        let response = paged
            .objects(
                PinnedObjectsRequest {
                    kind: ObjectKind::Function,
                    cursor: cursor.take(),
                    search: Some("order".into()),
                    ..Default::default()
                },
                Some("app".into()),
            )
            .await
            .expect("list_functions paginated");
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
                kind: ObjectKind::Function,
                search: Some("order".into()),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("single-page list_functions");
    assert_eq!(
        all,
        single.objects.as_brief().expect("brief"),
        "paginated traversal should equal single-page result"
    );
}

#[tokio::test]
async fn test_list_functions_detailed_returns_keyed_object_with_all_fields() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Function,
                search: Some("calc_order_total".into()),
                detail: Detail::Full,
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("list_functions");

    let objects = response.objects.as_detailed().expect("detailed mode");
    // Search "calc_order_total" matches both `calc_order_total` and
    // `recalc_order_total_v2` because the latter contains the former as a
    // substring. Field-shape assertions only need the calc_order_total entry.
    let entry = objects.get("calc_order_total").expect("calc_order_total key present");

    let obj = entry.as_object().expect("entry is object");
    let expected_keys = [
        "schema",
        "language",
        "arguments",
        "returnType",
        "deterministic",
        "sqlDataAccess",
        "security",
        "definer",
        "description",
        "definition",
        "sqlMode",
        "characterSetClient",
        "collationConnection",
        "databaseCollation",
    ];
    for key in expected_keys {
        assert!(obj.contains_key(key), "missing key {key:?} in {obj:?}");
    }
    assert_eq!(obj.len(), expected_keys.len(), "unexpected extra keys: {obj:?}");
    for forbidden in ["volatility", "parallelSafety", "strict", "owner", "name"] {
        assert!(
            !obj.contains_key(forbidden),
            "forbidden key {forbidden:?} present in {obj:?}"
        );
    }

    assert_eq!(obj.get("schema").and_then(Value::as_str), Some("app"));
    assert_eq!(obj.get("deterministic").and_then(Value::as_bool), Some(true));
    assert_eq!(obj.get("sqlDataAccess").and_then(Value::as_str), Some("READS_SQL_DATA"));
    assert_eq!(obj.get("security").and_then(Value::as_str), Some("INVOKER"));
    assert_eq!(
        obj.get("description").and_then(Value::as_str),
        Some("Sums line items for an order")
    );
    let language = obj.get("language").and_then(Value::as_str).expect("language");
    assert!(
        language.eq_ignore_ascii_case("SQL"),
        "expected language `SQL` (any casing), got {language:?}"
    );
}

#[tokio::test]
async fn test_list_functions_detailed_definition_uses_canonical_definer_form() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Function,
                search: Some("calc_order_total".into()),
                detail: Detail::Full,
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("list_functions");

    let objects = response.objects.as_detailed().expect("detailed");
    let definition = objects
        .get("calc_order_total")
        .and_then(|e| e.get("definition"))
        .and_then(Value::as_str)
        .expect("definition string");

    assert!(
        definition.starts_with("CREATE DEFINER=`"),
        "expected canonical DEFINER form, got: {definition:?}"
    );
    assert!(
        definition.contains("`@`"),
        "expected `@` separator, got: {definition:?}"
    );
    assert!(
        definition.contains(" FUNCTION `calc_order_total`"),
        "expected backtick-quoted function name, got: {definition:?}"
    );
    assert!(
        !definition.starts_with("CREATE DEFINER='"),
        "legacy single-quoted DEFINER form leaked: {definition:?}"
    );
    // Reconstructed text must include the declared characteristics in keyword form.
    for needle in [
        " RETURNS decimal(12,2)",
        " DETERMINISTIC",
        " READS SQL DATA",
        " SQL SECURITY INVOKER",
        " COMMENT 'Sums line items for an order'",
    ] {
        assert!(
            definition.contains(needle),
            "expected `{needle}` in definition, got: {definition:?}"
        );
    }
}

#[tokio::test]
async fn test_list_functions_detailed_two_field_safety_split() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);

    // recalc_order_total_v2 — NOT DETERMINISTIC + MODIFIES SQL DATA + DEFINER security.
    let resp = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Function,
                search: Some("recalc_order_total_v2".into()),
                detail: Detail::Full,
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("list_functions");
    let entry = resp
        .objects
        .as_detailed()
        .expect("detailed")
        .get("recalc_order_total_v2")
        .expect("entry")
        .clone();
    assert_eq!(entry.get("deterministic").and_then(Value::as_bool), Some(false));
    assert_eq!(
        entry.get("sqlDataAccess").and_then(Value::as_str),
        Some("MODIFIES_SQL_DATA")
    );
    assert_eq!(entry.get("security").and_then(Value::as_str), Some("DEFINER"));

    // current_pricing_version — NO_SQL.
    let resp = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Function,
                search: Some("current_pricing_version".into()),
                detail: Detail::Full,
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("list_functions");
    let entry = resp
        .objects
        .as_detailed()
        .expect("detailed")
        .get("current_pricing_version")
        .expect("entry")
        .clone();
    assert_eq!(entry.get("deterministic").and_then(Value::as_bool), Some(true));
    assert_eq!(entry.get("sqlDataAccess").and_then(Value::as_str), Some("NO_SQL"));
    assert_eq!(entry.get("security").and_then(Value::as_str), Some("INVOKER"));

    // double_it — CONTAINS_SQL (default for declarations without an access clause).
    let resp = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Function,
                search: Some("double_it".into()),
                detail: Detail::Full,
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("list_functions");
    let entry = resp
        .objects
        .as_detailed()
        .expect("detailed")
        .get("double_it")
        .expect("entry")
        .clone();
    assert_eq!(entry.get("sqlDataAccess").and_then(Value::as_str), Some("CONTAINS_SQL"));
}

#[tokio::test]
async fn test_list_functions_detailed_arguments_field_round_trips_dtd() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);

    // Multi-parameter function — `arguments` follows ORDINAL_POSITION ASC.
    let resp = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Function,
                search: Some("calc_order_subtotal".into()),
                detail: Detail::Full,
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("list_functions");
    let entry = resp
        .objects
        .as_detailed()
        .expect("detailed")
        .get("calc_order_subtotal")
        .expect("entry")
        .clone();
    let arguments = entry
        .get("arguments")
        .and_then(Value::as_str)
        .expect("arguments string");
    // Engine casing of identifier names varies (MySQL preserves declaration case;
    // MariaDB lowercases). Compare case-insensitively.
    let lower = arguments.to_lowercase();
    assert!(
        lower.contains("order_id") && lower.contains("exclude_title"),
        "expected both parameter names in arguments, got {arguments:?}"
    );
    assert!(
        lower.contains("int") && lower.contains("varchar"),
        "expected both DTD types in arguments, got {arguments:?}"
    );
    // ORDINAL_POSITION ASC: order_id (pos 1) appears before exclude_title (pos 2).
    let order_id_pos = lower.find("order_id").expect("order_id present");
    let exclude_pos = lower.find("exclude_title").expect("exclude_title present");
    assert!(
        order_id_pos < exclude_pos,
        "arguments must be ordered by ORDINAL_POSITION; got {arguments:?}"
    );

    // Zero-parameter function — `arguments` is empty string, not null.
    let resp = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Function,
                search: Some("current_pricing_version".into()),
                detail: Detail::Full,
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("list_functions");
    let entry = resp
        .objects
        .as_detailed()
        .expect("detailed")
        .get("current_pricing_version")
        .expect("entry")
        .clone();
    assert_eq!(
        entry.get("arguments").and_then(Value::as_str),
        Some(""),
        "zero-parameter function must report empty-string arguments, got {:?}",
        entry.get("arguments")
    );
}

#[tokio::test]
async fn test_list_functions_detailed_description_null_coercion() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);

    // Function with no COMMENT — description must be JSON null (NOT empty string).
    let resp = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Function,
                search: Some("double_it".into()),
                detail: Detail::Full,
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("list_functions");
    let entry = resp
        .objects
        .as_detailed()
        .expect("detailed")
        .get("double_it")
        .expect("entry")
        .clone();
    assert!(
        entry.get("description").is_some_and(Value::is_null),
        "expected description=null for no-comment function, got {:?}",
        entry.get("description")
    );

    // Function with a COMMENT — description carries the text.
    let resp = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Function,
                search: Some("calc_order_total".into()),
                detail: Detail::Full,
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("list_functions");
    let entry = resp
        .objects
        .as_detailed()
        .expect("detailed")
        .get("calc_order_total")
        .expect("entry")
        .clone();
    assert_eq!(
        entry.get("description").and_then(Value::as_str),
        Some("Sums line items for an order")
    );
}

#[tokio::test]
async fn test_list_functions_detailed_session_context_fields_are_populated() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Function,
                search: Some("order".into()),
                detail: Detail::Full,
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("list_functions");

    let objects = response.objects.as_detailed().expect("detailed");
    assert!(!objects.is_empty(), "expected order matches");
    for (name, value) in objects {
        for key in [
            "sqlMode",
            "characterSetClient",
            "collationConnection",
            "databaseCollation",
        ] {
            let s = value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_else(|| panic!("{name}: {key} missing or non-string"));
            assert!(!s.is_empty(), "{name}: {key} must be non-empty");
        }
    }
}

#[tokio::test]
async fn test_list_functions_detailed_definition_round_trips_multiline_body() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Function,
                search: Some("format_audit_note".into()),
                detail: Detail::Full,
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("list_functions");

    let definition = response
        .objects
        .as_detailed()
        .expect("detailed")
        .get("format_audit_note")
        .and_then(|e| e.get("definition"))
        .and_then(Value::as_str)
        .expect("definition string")
        .to_string();

    // Body must contain the literal newline + escaped quote round-tripped.
    assert!(
        definition.contains("note: contains a quote"),
        "body content missing from definition: {definition:?}"
    );
}

#[tokio::test]
async fn test_list_functions_detailed_search_narrows_payload() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Function,
                search: Some("order".into()),
                detail: Detail::Full,
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("list_functions");

    let keys: Vec<String> = response
        .objects
        .as_detailed()
        .expect("detailed")
        .keys()
        .cloned()
        .collect();
    let expected = vec![
        "calc_order_subtotal".to_string(),
        "calc_order_total".to_string(),
        "recalc_order_total_v2".to_string(),
    ];
    assert_eq!(keys, expected, "got {keys:?}");
    for forbidden in [
        "current_pricing_version",
        "double_it",
        "format_audit_note",
        "calc_total",
    ] {
        assert!(!keys.contains(&forbidden.to_string()), "leaked: {forbidden}");
    }
}

#[tokio::test]
async fn test_list_functions_detailed_paginates() {
    let paged = backend(false, true, 2);
    let mut all_keys = Vec::new();
    let mut cursor = None;
    loop {
        let response = paged
            .objects(
                PinnedObjectsRequest {
                    kind: ObjectKind::Function,
                    cursor: cursor.take(),
                    detail: Detail::Full,
                    ..Default::default()
                },
                Some("app".into()),
            )
            .await
            .expect("list_functions paginated");
        let objects = response.objects.as_detailed().expect("detailed");
        assert!(objects.len() <= 2, "page exceeded page_size: {objects:?}");
        all_keys.extend(objects.keys().cloned());
        cursor = response.next_cursor;
        if cursor.is_none() {
            break;
        }
    }

    let single = backend(true, true, database::Config::DEFAULT_PAGE_SIZE)
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Function,
                detail: Detail::Full,
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("single-page list_functions");
    let single_keys: Vec<String> = single
        .objects
        .as_detailed()
        .expect("detailed")
        .keys()
        .cloned()
        .collect();
    assert_eq!(all_keys, single_keys, "paginated traversal mismatched single-page");
}

#[tokio::test]
async fn test_list_functions_excludes_loadable_udfs_and_procedures() {
    // Procedures (existing seed: `archive_user`, `touch_post`) must not surface
    // through listFunctions — ROUTINE_TYPE='FUNCTION' filter enforces this.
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

    let names = response.objects.as_brief().expect("brief").to_vec();
    for proc_name in ["archive_user", "touch_post"] {
        assert!(
            !names.contains(&proc_name.to_string()),
            "procedure `{proc_name}` leaked into listFunctions output: {names:?}"
        );
    }
}

#[tokio::test]
async fn test_list_triggers_and_tables_definer_form_unchanged_after_extraction() {
    // Cross-tool regression guard for the spec-053-canonical DEFINER fragment
    // extraction performed in spec 058. Both `listTriggers` detailed mode and
    // `listTables` (`triggers_info` CTE inside detailed mode) must continue to
    // emit the canonical `CREATE DEFINER=`<u>`@`<h>`` form byte-identically.
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);

    let triggers = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Trigger,
                search: Some("posts_audit_after_insert".into()),
                detail: Detail::Full,
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("list_triggers detailed");
    let trigger_def = triggers
        .objects
        .as_detailed()
        .expect("detailed")
        .get("posts_audit_after_insert")
        .and_then(|e| e.get("definition"))
        .and_then(Value::as_str)
        .expect("trigger definition");
    assert!(
        trigger_def.starts_with("CREATE DEFINER=`"),
        "triggers DEFINER regressed: {trigger_def:?}"
    );
    assert!(
        !trigger_def.starts_with("CREATE DEFINER='"),
        "legacy single-quoted DEFINER leaked in triggers: {trigger_def:?}"
    );

    let tables = backend
        .objects(
            PinnedObjectsRequest {
                search: Some("posts".into()),
                detail: Detail::Full,
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("list_tables detailed");
    let posts = tables
        .objects
        .as_detailed()
        .expect("detailed")
        .get("posts")
        .expect("posts entry")
        .clone();
    let trigger_objects = posts.get("triggers").and_then(Value::as_array).expect("triggers array");
    assert!(!trigger_objects.is_empty(), "expected at least one trigger on posts");
    for tr in trigger_objects {
        let def = tr.get("definition").and_then(Value::as_str).expect("definition");
        assert!(
            def.starts_with("CREATE DEFINER=`"),
            "list_tables triggers_info DEFINER regressed: {def:?}"
        );
        assert!(
            !def.starts_with("CREATE DEFINER='"),
            "legacy single-quoted DEFINER leaked in list_tables: {def:?}"
        );
    }
}

// ----- listProcedures enrichment (spec 062) -----

async fn brief_procedures(backend: &MysqlBackend, search: Option<&str>) -> Vec<String> {
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::Procedure,
                search: search.map(str::to_owned),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("brief list_procedures");
    response.objects.into_brief().expect("brief mode")
}

async fn detailed_procedure_objects(backend: &MysqlBackend, search: &str) -> indexmap::IndexMap<String, Value> {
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
        .expect("detailed list_procedures");
    response.objects.as_detailed().expect("detailed mode").clone()
}

#[tokio::test]
async fn test_list_procedures_search_filters_by_substring() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let names = brief_procedures(&backend, Some("archive")).await;
    let expected = [
        "archive_order".to_string(),
        "archive_order_history".to_string(),
        "archive_user".to_string(),
        "purge_order_archive".to_string(),
    ];
    assert_eq!(names, expected, "got {names:?}");
}

#[tokio::test]
async fn test_list_procedures_search_is_case_insensitive() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let lower = brief_procedures(&backend, Some("archive")).await;
    let upper = brief_procedures(&backend, Some("ArChIvE")).await;
    assert_eq!(lower, upper);
}

#[tokio::test]
async fn test_list_procedures_search_no_match_returns_empty() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let names = brief_procedures(&backend, Some("nonexistent_proc_xyz")).await;
    assert!(names.is_empty(), "expected empty list, got {names:?}");
}

#[tokio::test]
async fn test_list_procedures_search_keeps_like_wildcards() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    // `_` is a `LIKE` single-char wildcard — `archive_user` matches but so do
    // any other procedure with a single char between `archive` and `user`.
    // The seed only contains `archive_user`, so the match set is `[archive_user]`.
    let underscore = brief_procedures(&backend, Some("archive_user")).await;
    assert!(
        underscore.contains(&"archive_user".to_string()),
        "underscore wildcard should match archive_user: {underscore:?}"
    );
    // `%` matches everything — must be a superset of the unfiltered list size.
    let pct = brief_procedures(&backend, Some("%")).await;
    let unfiltered = brief_procedures(&backend, None).await;
    assert_eq!(pct, unfiltered, "% must match every procedure");
}

#[tokio::test]
async fn test_list_procedures_search_resists_sql_meta_chars() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    for payload in ["'", ";", "--", "`", "\\", "archive'; DROP PROCEDURE bad; --"] {
        let result = backend
            .objects(
                PinnedObjectsRequest {
                    kind: ObjectKind::Procedure,
                    search: Some(payload.into()),
                    ..Default::default()
                },
                Some("app".into()),
            )
            .await;
        assert!(
            result.is_ok(),
            "adversarial payload {payload:?} must not error: {:?}",
            result.err()
        );
    }
}

#[tokio::test]
async fn test_list_procedures_detailed_returns_keyed_object_with_all_fields() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let objects = detailed_procedure_objects(&backend, "archive_order").await;
    // search "archive_order" matches both `archive_order` and
    // `archive_order_history`. Field-shape assertions only need archive_order.
    let entry = objects.get("archive_order").expect("archive_order key present");

    let obj = entry.as_object().expect("entry is object");
    let expected_keys = [
        "schema",
        "language",
        "arguments",
        "deterministic",
        "sqlDataAccess",
        "security",
        "definer",
        "description",
        "definition",
        "sqlMode",
        "characterSetClient",
        "collationConnection",
        "databaseCollation",
    ];
    for key in expected_keys {
        assert!(obj.contains_key(key), "missing key {key:?} in {obj:?}");
    }
    assert_eq!(obj.len(), expected_keys.len(), "unexpected extra keys: {obj:?}");
    for forbidden in ["returnType", "volatility", "parallelSafety", "strict", "owner", "name"] {
        assert!(
            !obj.contains_key(forbidden),
            "forbidden key {forbidden:?} present in {obj:?}"
        );
    }

    assert_eq!(obj.get("schema").and_then(Value::as_str), Some("app"));
    assert_eq!(obj.get("deterministic").and_then(Value::as_bool), Some(true));
    assert_eq!(
        obj.get("sqlDataAccess").and_then(Value::as_str),
        Some("MODIFIES_SQL_DATA")
    );
    assert_eq!(obj.get("security").and_then(Value::as_str), Some("INVOKER"));
    assert_eq!(
        obj.get("description").and_then(Value::as_str),
        Some("Archives an order and returns the count")
    );
    let language = obj.get("language").and_then(Value::as_str).expect("language");
    assert!(
        language.eq_ignore_ascii_case("SQL"),
        "expected language `SQL` (any casing), got {language:?}"
    );
}

#[tokio::test]
async fn test_list_procedures_detailed_renders_in_out_inout_modes_in_arguments() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let objects = detailed_procedure_objects(&backend, "compute_user_metrics").await;
    let arguments = objects
        .get("compute_user_metrics")
        .and_then(|e| e.get("arguments"))
        .and_then(Value::as_str)
        .expect("arguments");

    let upper = arguments.to_uppercase();
    assert!(upper.contains("IN UID"), "expected `IN uid` in {arguments:?}");
    assert!(
        upper.contains("OUT METRIC_TOTAL"),
        "expected `OUT metric_total` in {arguments:?}"
    );
    assert!(
        upper.contains("INOUT METRIC_AVG"),
        "expected `INOUT metric_avg` in {arguments:?}"
    );
    let in_pos = upper.find("IN UID").unwrap();
    let out_pos = upper.find("OUT METRIC_TOTAL").unwrap();
    let inout_pos = upper.find("INOUT METRIC_AVG").unwrap();
    assert!(
        in_pos < out_pos && out_pos < inout_pos,
        "parameter order must follow ORDINAL_POSITION: {arguments:?}"
    );
}

#[tokio::test]
async fn test_list_procedures_detailed_omits_returntype_field() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let objects = detailed_procedure_objects(&backend, "archive_order").await;
    let entry = objects.get("archive_order").expect("archive_order");
    let obj = entry.as_object().expect("object");
    assert!(
        !obj.contains_key("returnType"),
        "procedures must NOT carry returnType: {obj:?}"
    );
}

#[tokio::test]
async fn test_list_procedures_detailed_definition_omits_returns_clause() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let objects = detailed_procedure_objects(&backend, "archive_order").await;
    let definition = objects
        .get("archive_order")
        .and_then(|e| e.get("definition"))
        .and_then(Value::as_str)
        .expect("definition");

    assert!(
        !definition.contains(" RETURNS "),
        "procedure `definition` must not contain ` RETURNS `: {definition:?}"
    );
    assert!(
        definition.starts_with("CREATE DEFINER=`"),
        "expected canonical CREATE DEFINER opener: {definition:?}"
    );
    assert!(
        definition.contains(" PROCEDURE `archive_order`"),
        "expected ` PROCEDURE `archive_order`` in: {definition:?}"
    );
}

#[tokio::test]
async fn test_list_procedures_detailed_zero_parameter_arguments_is_empty_string() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let objects = detailed_procedure_objects(&backend, "no_arg_proc").await;
    let entry = objects.get("no_arg_proc").expect("no_arg_proc");
    assert_eq!(
        entry.get("arguments").and_then(Value::as_str),
        Some(""),
        "zero-parameter procedure `arguments` must be empty string"
    );
    let definition = entry.get("definition").and_then(Value::as_str).expect("definition");
    assert!(
        definition.contains("PROCEDURE `no_arg_proc`()"),
        "expected `PROCEDURE `no_arg_proc`()` in: {definition:?}"
    );
}

#[tokio::test]
async fn test_list_procedures_detailed_security_definer_reports_definer() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let objects = detailed_procedure_objects(&backend, "compute_user_metrics").await;
    let security = objects
        .get("compute_user_metrics")
        .and_then(|e| e.get("security"))
        .and_then(Value::as_str)
        .expect("security");
    assert_eq!(security, "DEFINER", "got {security:?}");

    let objects_invoker = detailed_procedure_objects(&backend, "archive_order").await;
    let security_invoker = objects_invoker
        .get("archive_order")
        .and_then(|e| e.get("security"))
        .and_then(Value::as_str)
        .expect("security");
    assert_eq!(security_invoker, "INVOKER", "got {security_invoker:?}");
}

#[tokio::test]
async fn test_list_procedures_detailed_no_comment_yields_null_description() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let objects = detailed_procedure_objects(&backend, "purge_order_archive").await;
    let description = objects
        .get("purge_order_archive")
        .and_then(|e| e.get("description"))
        .expect("description field present");
    assert!(
        description.is_null(),
        "no-comment procedure must coerce empty ROUTINE_COMMENT to JSON null, got {description:?}"
    );
}

#[tokio::test]
async fn test_list_procedures_detailed_combined_with_search_filters_before_metadata() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let detailed = detailed_procedure_objects(&backend, "archive").await;
    let brief = brief_procedures(&backend, Some("archive")).await;

    let detailed_keys: Vec<String> = detailed.keys().cloned().collect();
    assert_eq!(detailed_keys, brief, "detailed key set must equal brief filtered set");
    for key in detailed.keys() {
        assert!(
            key.to_lowercase().contains("archive"),
            "non-matching procedure {key:?} leaked into detailed payload"
        );
    }
}

#[tokio::test]
async fn test_list_procedures_detailed_iteration_order_matches_brief_sort() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let brief = brief_procedures(&backend, Some("archive")).await;
    let detailed = detailed_procedure_objects(&backend, "archive").await;
    let detailed_keys: Vec<String> = detailed.keys().cloned().collect();
    assert_eq!(
        brief, detailed_keys,
        "detailed iteration order must match brief alphabetical sort"
    );
}

#[tokio::test]
async fn test_list_procedures_detailed_session_context_fields_populated() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let objects = detailed_procedure_objects(&backend, "archive_order").await;
    let entry = objects.get("archive_order").expect("archive_order");
    for key in [
        "sqlMode",
        "characterSetClient",
        "collationConnection",
        "databaseCollation",
    ] {
        let value = entry.get(key).and_then(Value::as_str);
        assert_matches!(
            value, Some(s) if !s.is_empty(),
            "session-context field {key:?} must be a non-empty string, got {value:?}"
        );
    }
}

#[tokio::test]
async fn test_list_procedures_detailed_round_trips_body_with_quotes_and_newlines() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let objects = detailed_procedure_objects(&backend, "no_arg_proc").await;
    let definition = objects
        .get("no_arg_proc")
        .and_then(|e| e.get("definition"))
        .and_then(Value::as_str)
        .expect("definition");

    // MySQL 9 interprets `\n` in the source as a literal newline char in
    // ROUTINE_DEFINITION; MariaDB 12 preserves the two-byte `\n` escape
    // sequence verbatim. Accept either form — the contract is "body content
    // round-trips without truncation".
    assert!(
        definition.contains('\n') || definition.contains("\\n"),
        "expected newline (literal or escape) in body round-trip: {definition:?}"
    );
    // MySQL 9 strips SQL-escape doubling on stored bodies (returns `'here'`);
    // MariaDB 12 preserves the doubled form (returns `''here''`). Both
    // contain `'here'` as a substring — assert that.
    assert!(
        definition.contains("'here'"),
        "expected `'here'` in body round-trip: {definition:?}"
    );
    assert!(
        definition.contains("first line"),
        "expected first-line marker in body round-trip: {definition:?}"
    );
    assert!(
        definition.contains("second line"),
        "expected second-line marker in body round-trip: {definition:?}"
    );
}

#[tokio::test]
async fn test_list_procedures_detailed_definition_uses_canonical_definer_form() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let objects = detailed_procedure_objects(&backend, "archive_order").await;
    let definition = objects
        .get("archive_order")
        .and_then(|e| e.get("definition"))
        .and_then(Value::as_str)
        .expect("definition");
    assert!(
        definition.starts_with("CREATE DEFINER=`"),
        "canonical DEFINER form regressed: {definition:?}"
    );
    assert!(
        !definition.starts_with("CREATE DEFINER='"),
        "legacy single-quoted DEFINER leaked: {definition:?}"
    );
}

// ---------------------------------------------------------------------------
// `listViews` — search + detailed (spec 064)
// ---------------------------------------------------------------------------

async fn brief_views(backend: &MysqlBackend, search: Option<&str>) -> Vec<String> {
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
        .expect("brief list_views");
    response.objects.into_brief().expect("brief mode")
}

async fn detailed_view_objects(backend: &MysqlBackend, search: &str) -> indexmap::IndexMap<String, Value> {
    let response = backend
        .objects(
            PinnedObjectsRequest {
                kind: ObjectKind::View,
                search: Some(search.into()),
                detail: Detail::Full,
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("detailed list_views");
    response.objects.as_detailed().expect("detailed mode").clone()
}

#[tokio::test]
async fn test_list_views_search_filters_by_substring() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let names = brief_views(&backend, Some("active")).await;
    let expected = [
        "active_orders".to_string(),
        "active_users".to_string(),
        "active_users_v2".to_string(),
        "active_users_with_check_cascaded".to_string(),
        "active_users_with_check_local".to_string(),
    ];
    assert_eq!(names, expected, "got {names:?}");
}

#[tokio::test]
async fn test_list_views_search_is_case_insensitive() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let lower = brief_views(&backend, Some("active")).await;
    let upper = brief_views(&backend, Some("ActIvE")).await;
    assert_eq!(lower, upper);
}

#[tokio::test]
async fn test_list_views_search_keeps_like_wildcards() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let pct = brief_views(&backend, Some("%users%")).await;
    assert!(
        pct.contains(&"active_users".to_string()),
        "wildcard `%users%` must match `active_users`, got {pct:?}"
    );
    assert!(
        pct.iter().all(|n| n.contains("users")),
        "wildcard `%users%` must only return `*users*`, got {pct:?}"
    );

    // `_` matches a single character; `active_` followed by `%` matches every
    // view whose name begins with `active_`.
    let underscore = brief_views(&backend, Some("active\\_%")).await;
    assert!(
        !underscore.is_empty(),
        "wildcard `active\\_%` must match seeded views, got {underscore:?}"
    );
    assert!(
        underscore.iter().all(|n| n.starts_with("active_")),
        "wildcard `active\\_%` must only return `active_*`, got {underscore:?}"
    );
}

#[tokio::test]
async fn test_list_views_search_no_match_returns_empty() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let names = brief_views(&backend, Some("nonexistent_view_xyz")).await;
    assert!(names.is_empty(), "expected empty list, got {names:?}");
}

#[tokio::test]
async fn test_list_views_search_resists_sql_meta_chars() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    for payload in ["'", ";", "--", "`", "\\", "active'; DROP VIEW bad; --"] {
        let result = backend
            .objects(
                PinnedObjectsRequest {
                    kind: ObjectKind::View,
                    search: Some(payload.into()),
                    ..Default::default()
                },
                Some("app".into()),
            )
            .await;
        assert!(
            result.is_ok(),
            "adversarial payload {payload:?} must not error: {:?}",
            result.err()
        );
    }
}

#[tokio::test]
async fn test_list_views_detailed_returns_keyed_object_with_all_fields() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let objects = detailed_view_objects(&backend, "active_users").await;
    let entry = objects.get("active_users").expect("active_users key present");

    for key in [
        "schema",
        "definer",
        "security",
        "checkOption",
        "updatable",
        "characterSetClient",
        "collationConnection",
        "definition",
    ] {
        assert!(entry.get(key).is_some(), "missing field {key}: {entry:?}");
    }

    // Forbidden fields — divergence from Postgres / MySQL list_procedures.
    for forbidden in [
        "description",
        "algorithm",
        "owner",
        "language",
        "arguments",
        "sqlMode",
        "databaseCollation",
    ] {
        assert!(
            entry.get(forbidden).is_none(),
            "forbidden field {forbidden} present: {entry:?}"
        );
    }

    assert_eq!(
        entry.get("schema").and_then(Value::as_str),
        Some("app"),
        "schema must equal active database"
    );
}

#[tokio::test]
async fn test_list_views_detailed_check_option_none_for_plain_view() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let objects = detailed_view_objects(&backend, "active_users").await;
    let entry = objects.get("active_users").expect("active_users present");
    assert_eq!(
        entry.get("checkOption").and_then(Value::as_str),
        Some("NONE"),
        "plain view must report checkOption=NONE"
    );
}

#[tokio::test]
async fn test_list_views_detailed_check_option_cascaded_and_local() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let cascaded_objects = detailed_view_objects(&backend, "active_users_with_check_cascaded").await;
    let cascaded = cascaded_objects
        .get("active_users_with_check_cascaded")
        .expect("cascaded view present");
    assert_eq!(cascaded.get("checkOption").and_then(Value::as_str), Some("CASCADED"));

    let local_objects = detailed_view_objects(&backend, "active_users_with_check_local").await;
    let local = local_objects
        .get("active_users_with_check_local")
        .expect("local view present");
    assert_eq!(local.get("checkOption").and_then(Value::as_str), Some("LOCAL"));
}

#[tokio::test]
async fn test_list_views_detailed_updatable_boolean() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let objects = detailed_view_objects(&backend, "active").await;

    assert_eq!(
        objects
            .get("active_users")
            .expect("active_users present")
            .get("updatable")
            .and_then(Value::as_bool),
        Some(true),
        "single-table view must be updatable"
    );

    assert_eq!(
        objects
            .get("active_orders")
            .expect("active_orders present")
            .get("updatable")
            .and_then(Value::as_bool),
        Some(false),
        "JOIN view must not be updatable"
    );
}

#[tokio::test]
async fn test_list_views_detailed_security_modes() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let objects = detailed_view_objects(&backend, "archived").await;

    let definer = objects.get("archived_users").expect("archived_users present");
    assert_eq!(definer.get("security").and_then(Value::as_str), Some("DEFINER"));
    let definer_string = definer.get("definer").and_then(Value::as_str).expect("definer string");
    assert!(
        definer_string.contains('@'),
        "definer must be user@host form, got {definer_string:?}"
    );

    let invoker = objects
        .get("archived_users_invoker")
        .expect("archived_users_invoker present");
    assert_eq!(invoker.get("security").and_then(Value::as_str), Some("INVOKER"));
}

#[tokio::test]
async fn test_list_views_detailed_definition_is_raw_select_body() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let objects = detailed_view_objects(&backend, "active_users").await;
    let entry = objects.get("active_users").expect("active_users present");
    let definition = entry
        .get("definition")
        .and_then(Value::as_str)
        .expect("definition string");

    let upper = definition.trim_start().to_uppercase();
    assert!(
        !upper.starts_with("CREATE"),
        "definition must be raw SELECT body, no CREATE wrapper: {definition:?}"
    );
    assert!(
        !upper.contains("WITH CASCADED CHECK OPTION") && !upper.contains("WITH LOCAL CHECK OPTION"),
        "plain view definition must not carry a WITH CHECK OPTION suffix: {definition:?}"
    );
    assert!(
        !definition.is_empty(),
        "definition must be non-empty for a privileged role"
    );
}

#[tokio::test]
async fn test_list_views_detailed_combined_with_search_filters_before_metadata() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let objects = detailed_view_objects(&backend, "active").await;
    assert!(!objects.is_empty(), "search=active must match seeded views");
    for (name, value) in &objects {
        assert!(
            name.to_lowercase().contains("active"),
            "non-matching key returned: {name}"
        );
        // Each entry is fully detailed.
        assert!(
            value.get("schema").is_some() && value.get("definition").is_some(),
            "entry must carry detailed fields, got {value:?}"
        );
    }
}

#[tokio::test]
async fn test_list_views_detailed_round_trips_body_with_subquery() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let objects = detailed_view_objects(&backend, "user_metrics_cte").await;
    let entry = objects.get("user_metrics_cte").expect("user_metrics_cte present");
    let definition = entry
        .get("definition")
        .and_then(Value::as_str)
        .expect("definition string");
    // Engine canonicalises CTE to subquery form; assert the subquery survives
    // round-trip without truncation or trimming.
    assert!(
        definition.to_lowercase().contains("select"),
        "subquery body must round-trip, got {definition:?}"
    );
    assert!(
        definition.to_lowercase().contains("post_count") || definition.to_lowercase().contains("count("),
        "subquery body must mention post_count or count(...), got {definition:?}"
    );
}

#[tokio::test]
async fn test_list_views_detailed_session_context_fields_populated() {
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let objects = detailed_view_objects(&backend, "active").await;
    assert!(!objects.is_empty(), "seeded views must be present");
    for (name, value) in &objects {
        let charset = value
            .get("characterSetClient")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("characterSetClient missing for {name}: {value:?}"));
        assert!(
            !charset.is_empty(),
            "characterSetClient must be non-empty for {name}: {value:?}"
        );
        let collation = value
            .get("collationConnection")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("collationConnection missing for {name}: {value:?}"));
        assert!(
            !collation.is_empty(),
            "collationConnection must be non-empty for {name}: {value:?}"
        );
    }
}

fn replace_privacy(on: bool) -> Option<privacy::Config> {
    on.then(|| privacy::Config {
        operator: privacy::Operator::Replace,
        ..privacy::Config::default()
    })
}

fn backend_with_redaction(redact_privacy: bool) -> MysqlBackend {
    let config = base_db_config(false);
    MysqlBackend::new(
        &config,
        Privacy::from_config(replace_privacy(redact_privacy).as_ref()).expect("privacy builds"),
        Mode::new(config.read_only, config.name.is_some()),
    )
}

/// HMAC key for the `hash` operator: the 32-byte keyed-token spec test key.
const PRIVACY_TEST_KEY: &str = "0123456789abcdef0123456789abcdef";

fn backend_with_operator(operator: privacy::Operator) -> MysqlBackend {
    let config = base_db_config(false);
    MysqlBackend::new(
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
async fn write_query_redacts_when_enabled() {
    let backend = backend_with_redaction(true);
    backend
        .write(
            PinnedWriteRequest {
                query: "INSERT INTO users (name, email) VALUES ('PIIWrite', 'piiwrite@example.com')".into(),
            },
            None,
        )
        .await
        .unwrap();

    let rows = backend
        .read(
            PinnedReadRequest {
                query: "SELECT email FROM users WHERE name = 'PIIWrite'".into(),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(rows.rows[0]["email"], "<EMAIL_ADDRESS>");

    backend_with_redaction(false)
        .write(
            PinnedWriteRequest {
                query: "DELETE FROM users WHERE name = 'PIIWrite'".into(),
            },
            None,
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn explain_query_redacts_when_enabled() {
    let backend = backend_with_redaction(true);
    let rows = backend
        .explain(
            PinnedExplainRequest {
                query: "SELECT 'ping me at jane.doe@example.com' AS msg".into(),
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
async fn read_query_hashes_email_keys_in_json() {
    if database_backend() == database::Backend::Mariadb {
        eprintln!("skip: MariaDB returns JSON as text");
        return;
    }
    let rows = backend_with_operator(privacy::Operator::Hash)
        .read(
            PinnedReadRequest {
                query: r#"SELECT CAST('{"x@y.com": 1}' AS JSON) AS j"#.into(),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("read");
    assert_eq!(
        rows.rows[0]["j"],
        serde_json::json!({"<EMAIL_ADDRESS_06fff299b93c0784>": 1})
    );
}

#[tokio::test]
async fn read_query_suffixes_colliding_email_keys_in_json() {
    if database_backend() == database::Backend::Mariadb {
        eprintln!("skip: MariaDB returns JSON as text");
        return;
    }
    let rows = backend_with_operator(privacy::Operator::Replace)
        .read(
            PinnedReadRequest {
                query: r#"SELECT CAST('{"a@b.com": 1, "c@d.com": 2}' AS JSON) AS j"#.into(),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("read");
    assert_eq!(
        rows.rows[0]["j"],
        serde_json::json!({"<EMAIL_ADDRESS>": 1, "<EMAIL_ADDRESS>#2": 2})
    );
    assert_eq!(keys(&rows.rows[0]["j"]), ["<EMAIL_ADDRESS>", "<EMAIL_ADDRESS>#2"]);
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

// Numeric columns round-trip through readQuery without silent nulls or
// precision loss, following the value-driven JSON shape rule from data-model.md.
#[tokio::test]
async fn test_read_numeric_columns_round_trip() {
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);
    let rows = backend
        .read(
            PinnedReadRequest {
                query:
                    "SELECT label, d_small, d_int, d_overflow, f, dbl, u_tiny, u_small, u_medium, u_int, u_big, yr, \
                bits, flag, uflag FROM numeric_samples ORDER BY id"
                        .into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .unwrap();
    let by_label: std::collections::HashMap<&str, &Value> = rows
        .rows
        .iter()
        .map(|r| (r["label"].as_str().expect("label is a string"), r))
        .collect();

    let basic = by_label["basic"];
    assert_eq!(basic["d_small"], serde_json::json!(123.45), "DECIMAL(10,2) basic");
    assert_eq!(basic["d_int"], serde_json::json!(42), "DECIMAL(10,0) integer");
    assert_eq!(basic["d_overflow"], serde_json::json!(1.5), "DECIMAL(38,10) small fits");
    assert_eq!(basic["f"], serde_json::json!(1.5), "FLOAT must not be null");
    assert_eq!(basic["dbl"], serde_json::json!(2.5), "DOUBLE round-trip");
    assert_eq!(basic["u_tiny"], serde_json::json!(255));
    assert_eq!(basic["u_small"], serde_json::json!(65_535));
    assert_eq!(basic["u_medium"], serde_json::json!(16_777_215));
    assert_eq!(basic["u_int"], serde_json::json!(4_294_967_295_u64));
    assert_eq!(
        basic["u_big"],
        serde_json::json!("18446744073709551615"),
        "BIGINT UNSIGNED past i64::MAX is a string"
    );
    assert_eq!(basic["yr"], serde_json::json!(2155));
    assert_eq!(basic["bits"], serde_json::json!(170));
    assert_eq!(basic["flag"], serde_json::json!(5));
    assert_eq!(basic["uflag"], serde_json::json!(200));

    let trailing = by_label["trailing_zero"];
    assert_eq!(trailing["d_small"], serde_json::json!(1.2), "trailing zero normalized");
    assert_eq!(trailing["d_int"], serde_json::json!(10));
    assert_eq!(trailing["d_overflow"], serde_json::json!(0.1));
    assert_eq!(trailing["f"], serde_json::json!(0.5));
    assert_eq!(trailing["dbl"], serde_json::json!(1.0));

    let neg = by_label["negative"];
    assert_eq!(neg["d_small"], serde_json::json!(-99.99));
    assert_eq!(neg["d_int"], serde_json::json!(-7));
    assert_eq!(neg["d_overflow"], serde_json::json!(-123.45));
    assert_eq!(neg["f"], serde_json::json!(-1.5));
    assert_eq!(neg["dbl"], serde_json::json!(-2.5));

    let overflow = by_label["overflow"];
    assert_eq!(overflow["d_small"], serde_json::json!(0.01));
    assert_eq!(overflow["d_int"], serde_json::json!(1));
    assert_eq!(
        overflow["d_overflow"],
        serde_json::json!("12345678901234567890.123456789"),
        "DECIMAL(38,10) beyond f64 precision must be exact-text string"
    );
    assert_eq!(overflow["f"], serde_json::json!(1.5));
    assert_eq!(overflow["dbl"], serde_json::json!(1e100));

    let null_row = by_label["all_null"];
    assert_eq!(null_row["d_small"], Value::Null, "explicit SQL NULL preserved");
    assert_eq!(null_row["d_int"], Value::Null);
    assert_eq!(null_row["d_overflow"], Value::Null);
    assert_eq!(null_row["f"], Value::Null);
    assert_eq!(null_row["dbl"], Value::Null);
    for column in [
        "u_tiny", "u_small", "u_medium", "u_int", "u_big", "yr", "bits", "flag", "uflag",
    ] {
        assert_eq!(null_row[column], Value::Null, "{column}");
    }
}

// Spec 092 US2 — DECIMAL aggregation preserves precision end-to-end (SC-003).
#[tokio::test]
async fn test_read_decimal_aggregation_exact_precision() {
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);
    let rows = backend
        .read(PinnedReadRequest { query: "SELECT SUM(d_small) AS total FROM numeric_samples WHERE label IN ('basic', 'trailing_zero', 'overflow')"
                .into(), ..Default::default() }, Some("app".into()))
        .await
        .unwrap();
    // 123.45 + 1.20 + 0.01 = 124.66 — fits in f64 → JSON number.
    assert_eq!(rows.rows[0]["total"], serde_json::json!(124.66));
}

// AVG over DECIMAL widens scale per MySQL rules (DECIMAL(M+4, D+4)).
// Verifies the digit-gate handles the resulting higher-precision result
// correctly and integer-valued averages still take the integer fast-path.
#[tokio::test]
async fn test_read_decimal_avg_preserves_precision() {
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);
    let rows = backend
        .read(
            PinnedReadRequest {
                query: "SELECT AVG(d_int) AS avg_int FROM numeric_samples \
                WHERE label IN ('basic', 'trailing_zero')"
                    .into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .unwrap();
    // (42 + 10) / 2 = 26 — integer-valued → integer fast-path.
    assert_eq!(rows.rows[0]["avg_int"], serde_json::json!(26));
}

// MySQL rejects NaN/Inf for FLOAT/DOUBLE storage and produces NULL (not
// NaN) for invalid math like 0/0. Verifies the wire shape is consistent
// regardless of how the engine arrives at the missing value.
#[tokio::test]
async fn test_read_float_invalid_math_emits_null() {
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);
    let rows = backend
        .read(
            PinnedReadRequest {
                query: "SELECT 0.0 / 0.0 AS div_zero, \
                       LOG(-1) AS log_neg, \
                       SQRT(-1) AS sqrt_neg"
                    .into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .unwrap();
    assert_eq!(rows.rows[0]["div_zero"], Value::Null);
    assert_eq!(rows.rows[0]["log_neg"], Value::Null);
    assert_eq!(rows.rows[0]["sqrt_neg"], Value::Null);
}

// FLOAT (sqlx-mysql strict-checks the column type) was previously decoded
// as f64 and silently emitted Null for every row. Asserts the FLOAT path
// works for negative, zero, and large magnitudes — a regression test for
// issue #141.
#[tokio::test]
async fn test_read_float_column_full_range() {
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);
    let rows = backend
        .read(
            PinnedReadRequest {
                query: "SELECT label, f FROM numeric_samples ORDER BY id".into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .unwrap();
    let by_label: std::collections::HashMap<&str, &Value> = rows
        .rows
        .iter()
        .map(|r| (r["label"].as_str().expect("label"), r))
        .collect();
    assert_matches!(by_label["basic"]["f"], Value::Number(_), "FLOAT must not be Null");
    assert_matches!(by_label["negative"]["f"], Value::Number(_));
    assert_matches!(by_label["overflow"]["f"], Value::Number(_));
}

#[tokio::test]
async fn test_read_only_rejects_side_effecting_functions() {
    let writer = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);
    for query in [
        "DROP FUNCTION IF EXISTS ro_probe_writer",
        "DROP TABLE IF EXISTS ro_probe",
        "CREATE TABLE ro_probe (id INT)",
        "CREATE FUNCTION ro_probe_writer() RETURNS INT DETERMINISTIC MODIFIES SQL DATA \
         BEGIN INSERT INTO ro_probe VALUES (1); RETURN 1; END",
    ] {
        writer
            .write(PinnedWriteRequest { query: query.into() }, Some("app".into()))
            .await
            .unwrap_or_else(|e| panic!("{query}: {e:?}"));
    }

    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .read(
            PinnedReadRequest {
                query: "SELECT ro_probe_writer()".into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await;
    assert!(response.is_err(), "readQuery must reject a writing function");

    // MariaDB evaluates functions while planning, so plain EXPLAIN can run them too.
    let _ = backend
        .explain(
            PinnedExplainRequest {
                query: "SELECT * FROM users WHERE id = ro_probe_writer()".into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await;
    // ANALYZE runs the statement; with read-only mode off, only the read-only transaction stops the write.
    let _ = writer
        .explain(
            PinnedExplainRequest {
                query: "SELECT * FROM users WHERE id = ro_probe_writer()".into(),
                analyze: true,
                ..Default::default()
            },
            Some("app".into()),
        )
        .await;

    let rows = backend
        .read(
            PinnedReadRequest {
                query: "SELECT COUNT(*) AS n FROM ro_probe".into(),
                ..Default::default()
            },
            Some("app".into()),
        )
        .await
        .expect("count ro_probe");
    assert_eq!(rows.rows[0]["n"], 0, "no row may be written");

    for query in ["DROP FUNCTION ro_probe_writer", "DROP TABLE ro_probe"] {
        writer
            .write(PinnedWriteRequest { query: query.into() }, Some("app".into()))
            .await
            .unwrap_or_else(|e| panic!("{query}: {e:?}"));
    }
}

#[tokio::test]
async fn test_read_only_session_per_connection() {
    // MariaDB names the variable `tx_read_only` before 11.1.
    let variable = match database_backend() {
        database::Backend::Mariadb if server_version().await < Line::new(11, 1) => "tx_read_only",
        _ => "transaction_read_only",
    };
    for (read_only, expected) in [(true, 1), (false, 0)] {
        let backend = backend(read_only, false, database::Config::DEFAULT_PAGE_SIZE);
        for database in ["app", "analytics"] {
            let rows = backend
                .read(
                    PinnedReadRequest {
                        query: format!("SELECT CAST(@@SESSION.{variable} AS SIGNED) AS ro"),
                        ..Default::default()
                    },
                    Some(database.into()),
                )
                .await
                .unwrap_or_else(|e| panic!("read {variable}: {e:?}"));
            assert_eq!(
                rows.rows[0]["ro"], expected,
                "session read-only on {database} (read_only={read_only})"
            );
        }
    }
}

#[tokio::test]
async fn http_probes_answer_without_token() {
    probe::assert_ready(probe::backend_command("mysql", "root")).await;
}

#[tokio::test]
async fn http_readyz_fails_when_database_unreachable() {
    probe::assert_unready(probe::unreachable(probe::backend_command("mysql", "root"))).await;
}

#[tokio::test]
async fn test_write_query_reports_rows_affected_and_insert_id() {
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);
    let db = Some("app".to_string());

    let insert = backend
        .write(PinnedWriteRequest { query: "INSERT INTO users (name, email) VALUES ('Counter', 'counter1@test.com'), ('Counter', 'counter2@test.com')"
                .into() }, db.clone())
        .await
        .unwrap();
    assert!(insert.rows.is_empty());
    assert_eq!(insert.rows_affected, 2);
    let first_id = backend
        .read(
            PinnedReadRequest {
                query: "SELECT MIN(id) AS id FROM users WHERE email LIKE 'counter_@test.com'".into(),
                ..Default::default()
            },
            db.clone(),
        )
        .await
        .unwrap()
        .rows[0]["id"]
        .as_u64();
    assert_eq!(
        insert.last_insert_id, first_id,
        "lastInsertId is the first id of a multi-row insert"
    );

    // Matched rows count even when no value changes (sqlx sets CLIENT_FOUND_ROWS).
    let update = backend
        .write(
            PinnedWriteRequest {
                query: "UPDATE users SET name = 'Counter' WHERE email LIKE 'counter_@test.com'".into(),
            },
            db.clone(),
        )
        .await
        .unwrap();
    assert_eq!(update.rows_affected, 2);
    assert_eq!(update.last_insert_id, None);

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
    assert_eq!(create.last_insert_id, None);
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
    assert_eq!(delete.last_insert_id, None);
}

fn backend_with_caps(max_cell_chars: usize, max_response_chars: usize, redact_privacy: bool) -> MysqlBackend {
    let config = database::Config {
        max_cell_chars,
        max_response_chars,
        ..base_db_config(false)
    };
    MysqlBackend::new(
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
                query: "DESCRIBE users".into(),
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
    if database_backend() != database::Backend::Mariadb {
        eprintln!("skip: needs DBMCP_DB_BACKEND=mariadb (INSERT ... RETURNING)");
        return;
    }
    let backend = backend_with_caps(0, 12, false);
    let response = backend
        .write(
            PinnedWriteRequest {
                query: "INSERT INTO users (name, email) VALUES \
             ('CapReturn', 'capreturn1@test.com'), \
             ('CapReturn', 'capreturn2@test.com'), \
             ('CapReturn', 'capreturn3@test.com') RETURNING id"
                    .into(),
            },
            Some("app".into()),
        )
        .await;
    backend
        .write(
            PinnedWriteRequest {
                query: "DELETE FROM users WHERE email LIKE 'capreturn_@test.com'".into(),
            },
            Some("app".into()),
        )
        .await
        .expect("cleanup");
    let response = response.expect("write_query");
    // `rows_affected` is not asserted: MariaDB reports 0 for `… RETURNING`
    // (known bug, out of scope here).
    assert_eq!(response.rows.len(), 1);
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
    // `LIMIT 18446744073709551615` is out of `i64`, so `plan` skips it.
    let ids = collect_paged_ids("SELECT id FROM users ORDER BY id DESC LIMIT 18446744073709551615").await;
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
    assert_duplicate_names_page("SELECT id, name AS id FROM users ORDER BY users.id LIMIT 18446744073709551615").await;
}

/// Five rows that fail at the fourth. The scalar subquery returns two rows at `n = 4`.
const LATE_ERROR: &str = "SELECT n, (SELECT 1 FROM (SELECT 1 AS x UNION ALL SELECT 2) AS d WHERE t.n = 4) AS v FROM (SELECT 1 AS n UNION ALL SELECT 2 UNION ALL SELECT 3 UNION ALL SELECT 4 UNION ALL SELECT 5) AS t";

#[tokio::test]
async fn test_read_query_pagination_late_error_fails_skipped_page() {
    let backend = backend(false, true, 2);
    let result = backend
        .read(
            PinnedReadRequest {
                query: format!("{LATE_ERROR} LIMIT 18446744073709551615"),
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

fn column_rule(table: &str, column: &str, entity: &'static str, operator: privacy::Operator) -> privacy::ColumnRule {
    privacy::ColumnRule {
        name: format!("{table}_{column}"),
        item: 0,
        key: ["def", "app", table, column].map(Segment::exact),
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

fn standard_rules() -> Vec<privacy::ColumnRule> {
    vec![
        column_rule("users", "email", "EMAIL_ADDRESS", privacy::Operator::Hash),
        column_rule("orders", "customer_email", "EMAIL_ADDRESS", privacy::Operator::Hash),
        column_rule("users", "phone", "PHONE_NUMBER", privacy::Operator::Mask),
        column_rule("users", "ssn", "US_SSN", privacy::Operator::Redact),
        column_rule("users", "credit_card", "CREDIT_CARD", privacy::Operator::Replace),
        column_rule("policy_hashed", "email", "EMAIL_ADDRESS", privacy::Operator::Hash),
        column_rule("policy_hashed_copy", "email", "EMAIL_ADDRESS", privacy::Operator::Hash),
        column_rule(
            "policy_hashed_default",
            "email",
            "EMAIL_ADDRESS",
            privacy::Operator::Hash,
        ),
        column_rule(
            "policy_hashed_generated",
            "email",
            "EMAIL_ADDRESS",
            privacy::Operator::Hash,
        ),
        column_rule(
            "policy_hashed_on_update",
            "email",
            "EMAIL_ADDRESS",
            privacy::Operator::Hash,
        ),
        column_rule("policy_cascade_child", "k", "EMAIL_ADDRESS", privacy::Operator::Hash),
        column_rule("policy_json", "doc", "EMAIL_ADDRESS", privacy::Operator::Hash),
        column_rule(
            "policy_hashed_trigger",
            "email",
            "EMAIL_ADDRESS",
            privacy::Operator::Hash,
        ),
        column_rule("policy_masked", "phone", "PHONE_NUMBER", privacy::Operator::Mask),
        column_rule("policy_masked", "note", "PHONE_NUMBER", privacy::Operator::Mask),
        column_rule("policy_masked_copy", "phone", "PHONE_NUMBER", privacy::Operator::Mask),
        column_rule("policy_ruled_id", "id", "US_SSN", privacy::Operator::Redact),
        column_rule("policy_ruled_id_copy", "id", "US_SSN", privacy::Operator::Redact),
    ]
}

/// A backend connected as `user` (default when `None`) under the standard rules.
fn ruled_backend(user: Option<&str>, page_size: u16) -> MysqlBackend {
    let base = base_db_config(false);
    let database = match user {
        Some(user) => database::Config {
            page_size,
            user: user.into(),
            password: None,
            ..base
        },
        None => database::Config { page_size, ..base },
    };
    MysqlBackend::new(
        &database,
        Privacy::from_config(Some(&privacy::Config {
            key: Some(PRIVACY_TEST_KEY.into()),
            rules: privacy::Rules::new(standard_rules()),
            ..privacy::Config::default()
        }))
        .expect("privacy builds"),
        Mode::new(database.read_only, database.name.is_some()),
    )
}

async fn ruled_read(backend: &MysqlBackend, query: &str) -> Result<Vec<Value>, ToolError> {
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

async fn ruled_refusal(backend: &MysqlBackend, query: &str) -> String {
    ruled_read(backend, query).await.expect_err(query).to_string()
}

async fn ruled_write_refusal(backend: &MysqlBackend, query: &str) -> String {
    backend
        .write(PinnedWriteRequest { query: query.into() }, None)
        .await
        .expect_err(query)
        .to_string()
}

async fn ruled_insert_id(backend: &MysqlBackend, query: &str) -> Option<u64> {
    backend
        .write(PinnedWriteRequest { query: query.into() }, None)
        .await
        .expect(query)
        .last_insert_id
}

#[tokio::test]
async fn column_rules_hide_the_insert_id_of_a_ruled_table() {
    let backend = ruled_backend(None, 100);
    for query in [
        "INSERT INTO policy_ruled_id (name) VALUES ('single')",
        "INSERT INTO policy_ruled_id (name) VALUES ('first'), ('second')",
        "INSERT INTO policy_ruled_id (id, name) VALUES (900, 'explicit')",
        "INSERT INTO policy_ruled_id (id, name) VALUES (900, 'twice') ON DUPLICATE KEY UPDATE name = 'upserted'",
        // The server reports the last explicit value it stored in the `AUTO_INCREMENT` column.
        "INSERT INTO policy_ruled_id_copy (id, name) SELECT id, name FROM policy_ruled_id",
    ] {
        assert_eq!(ruled_insert_id(&backend, query).await, None, "{query}");
    }
    let id = ruled_insert_id(
        &backend,
        "INSERT INTO policy_unruled_id (name) SELECT name FROM policy_ruled_id WHERE name = 'single'",
    )
    .await;
    let rows = ruled_read(
        &backend,
        "SELECT id FROM policy_unruled_id WHERE name = 'single' ORDER BY id",
    )
    .await
    .expect("read");
    assert_eq!(id, Some(rows[0]["id"].as_u64().expect("id")));
    for query in [
        "DELETE FROM policy_ruled_id",
        "DELETE FROM policy_ruled_id_copy",
        "DELETE FROM policy_unruled_id",
    ] {
        backend
            .write(PinnedWriteRequest { query: query.into() }, None)
            .await
            .expect(query);
    }
}

#[tokio::test]
async fn column_rules_wildcard_keys_match_across_databases_and_refuse_writes() {
    let config = base_db_config(false);
    let backend = MysqlBackend::new(
        &config,
        Privacy::from_config(Some(&privacy::Config {
            key: Some(PRIVACY_TEST_KEY.into()),
            rules: privacy::Rules::new(vec![privacy::ColumnRule {
                name: "ids".into(),
                item: 0,
                key: glob_key("*.*.*.*_id"),
                entity: "EMAIL_ADDRESS".parse().expect("known entity"),
                operator: privacy::Operator::Hash,
            }]),
            ..privacy::Config::default()
        }))
        .expect("privacy builds"),
        Mode::new(config.read_only, config.name.is_some()),
    );
    let rows = ruled_read(
        &backend,
        "SELECT p.user_id, e.name FROM app.posts p, analytics.events e WHERE p.id = 1 AND e.id = 1",
    )
    .await
    .expect("read");
    assert!(is_email_token(&rows[0]["user_id"]), "{}", rows[0]);
    assert_eq!(rows[0]["name"], "signup", "{}", rows[0]);
    let message = ruled_write_refusal(&backend, "INSERT INTO posts (user_id, title) VALUES (1, 'wildcard')").await;
    assert!(message.contains("wildcard"), "{message}");
}

fn is_email_token(value: &Value) -> bool {
    value.as_str().is_some_and(|v| v.starts_with("<EMAIL_ADDRESS_"))
}

#[tokio::test]
async fn column_rules_rewrite_each_operator_whole() {
    let backend = ruled_backend(None, 100);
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
    let backend = ruled_backend(None, 100);
    let rows = ruled_read(&backend, "SELECT phone, name, email FROM users WHERE id = 1")
        .await
        .expect("read");
    assert_eq!(keys(&rows[0]), ["phone", "name", "email"]);
}

#[tokio::test]
async fn column_rules_apply_to_star_and_keep_nulls() {
    let backend = ruled_backend(None, 100);
    let rows = ruled_read(&backend, "SELECT * FROM users WHERE id = 2")
        .await
        .expect("read");
    assert!(is_email_token(&rows[0]["email"]), "{}", rows[0]);
    assert_eq!(rows[0]["ssn"], Value::Null);
}

#[tokio::test]
async fn column_rules_follow_star_order_over_right_using_and_natural_joins() {
    // MySQL and MariaDB put the right side first for a RIGHT join with USING or NATURAL.
    let backend = ruled_backend(None, 100);
    let users = "(SELECT name, credit_card, id FROM users WHERE id = 1) u";
    let orders = "(SELECT id, user_id FROM orders WHERE id = 1) o";
    let keys_first = || {
        vec![
            Value::from(1),
            Value::from("Alice Johnson"),
            Value::from("<CREDIT_CARD>"),
            Value::from(1),
        ]
    };
    // MySQL reads a RIGHT JOIN ... ON operand right side first; MariaDB does not.
    let operand = match database_backend() {
        database::Backend::Mariadb => vec![
            Value::from(1),
            Value::from(7),
            Value::from("Alice Johnson"),
            Value::from("<CREDIT_CARD>"),
            Value::from(1),
        ],
        _ => vec![
            Value::from(1),
            Value::from("Alice Johnson"),
            Value::from("<CREDIT_CARD>"),
            Value::from(7),
            Value::from(1),
        ],
    };
    for (query, expected) in [
        (
            format!(
                "SELECT 0 AS a, 0 AS b, 0 AS c, 0 AS d WHERE FALSE UNION ALL SELECT * FROM {orders} RIGHT JOIN {users} USING (id)"
            ),
            keys_first(),
        ),
        (
            format!("SELECT 0 AS a, 0 AS b, 0 AS c, 0 AS d WHERE FALSE UNION ALL SELECT * FROM {users} JOIN {orders} USING (id)"),
            keys_first(),
        ),
        (
            format!(
                "SELECT 0 AS a, 0 AS b, 0 AS c, 0 AS d WHERE FALSE UNION ALL SELECT * FROM {orders} NATURAL RIGHT JOIN {users}"
            ),
            keys_first(),
        ),
        (
            format!("WITH j AS (SELECT * FROM {orders} RIGHT JOIN {users} USING (id)) SELECT * FROM j"),
            keys_first(),
        ),
        // No shared columns: still the right side first.
        (
            "SELECT 0 AS a, 0 AS b, 0 AS c WHERE FALSE UNION ALL SELECT * FROM (SELECT user_id FROM orders WHERE id = 1) o \
             NATURAL RIGHT JOIN (SELECT name, credit_card FROM users WHERE id = 1) u"
                .to_string(),
            vec![
                Value::from("Alice Johnson"),
                Value::from("<CREDIT_CARD>"),
                Value::from(1),
            ],
        ),
        (
            format!(
                "SELECT 0 AS a, 0 AS b, 0 AS c, 0 AS d, 0 AS e WHERE FALSE UNION ALL \
                 SELECT * FROM (SELECT 7 AS z) c RIGHT JOIN {users} ON 1 = 1 JOIN {orders} USING (id)"
            ),
            operand,
        ),
    ] {
        let rows = ruled_read(&backend, &query).await.expect(&query);
        rows::assert_cells(&query, &rows, &expected);
    }
}

#[tokio::test]
async fn column_rules_hash_the_same_value_to_the_same_token_across_tables() {
    let backend = ruled_backend(None, 100);
    let users = ruled_read(&backend, "SELECT email FROM users WHERE id = 1")
        .await
        .expect("users");
    let orders = ruled_read(&backend, "SELECT customer_email FROM orders WHERE user_id = 1")
        .await
        .expect("orders");
    assert!(is_email_token(&users[0]["email"]));
    assert_eq!(users[0]["email"], orders[0]["customer_email"]);
}

#[tokio::test]
async fn column_rules_hash_one_json_document_to_one_token_in_any_key_order() {
    let backend = ruled_backend(None, 100);
    let rows = ruled_read(&backend, "SELECT doc FROM policy_json ORDER BY id")
        .await
        .expect("policy_json");
    rows::assert_json_doc_tokens(&rows);
}

#[tokio::test]
async fn column_rules_hash_token_differs_from_a_literal_hashed_by_global_detection() {
    let backend = ruled_backend(None, 100);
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
    let backend = ruled_backend(None, 100);
    let stored = ruled_read(&backend, "SELECT email FROM users WHERE id = 1")
        .await
        .expect("stored")[0]["email"]
        .clone();
    assert!(is_email_token(&stored), "{stored}");
    for guess in [
        "IF(email IS NULL, 'alice@example.com', 'alice@example.com')",
        "CASE WHEN email IS NULL THEN 'alice@example.com' ELSE 'alice@example.com' END",
    ] {
        let query = format!("SELECT {guess} AS e FROM users WHERE id = 1");
        let rows = ruled_read(&backend, &query).await.expect(&query);
        assert_eq!(rows[0]["e"], "<EMAIL_ADDRESS>", "{query}");
        assert_ne!(rows[0]["e"], stored, "{query}");
    }
}

#[tokio::test]
async fn column_rules_read_min_and_max_as_the_placeholder() {
    let backend = ruled_backend(None, 100);
    let rows = ruled_read(&backend, "SELECT MIN(email) AS lo, MAX(email) AS hi FROM users")
        .await
        .expect("aggregates");
    assert_eq!(rows[0]["lo"], "<EMAIL_ADDRESS>", "{}", rows[0]);
    assert_eq!(rows[0]["hi"], "<EMAIL_ADDRESS>", "{}", rows[0]);
}

#[tokio::test]
async fn column_rules_read_select_list_conditions_as_the_placeholder() {
    let backend = ruled_backend(None, 100);
    for (expression, placeholder) in [
        ("IF(email LIKE '%@example.com', NULL, 1)", "<EMAIL_ADDRESS>"),
        ("IF(ssn LIKE '078%', NULL, 1)", "<US_SSN>"),
        ("IF(credit_card LIKE '4%', NULL, 1)", "<CREDIT_CARD>"),
        ("CASE WHEN phone LIKE '+1%' THEN 'yes' ELSE 'n' END", "<PHONE_NUMBER>"),
        ("IF(LENGTH(phone) > 12, 'aaaaaaaaaa', 'a')", "<PHONE_NUMBER>"),
        (
            "CASE WHEN email LIKE 'a%' THEN 'x@example.com' ELSE 'y@example.com' END",
            "<EMAIL_ADDRESS>",
        ),
        ("substr(email, 1, 1) = 'a'", "<EMAIL_ADDRESS>"),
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
    let backend = ruled_backend(None, 100);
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
    let backend = ruled_backend(None, 100);
    let stored = ruled_read(&backend, "SELECT email FROM users WHERE id = 1")
        .await
        .expect("stored")[0]["email"]
        .clone();
    assert!(is_email_token(&stored), "{stored}");
    for query in [
        "SELECT email FROM active_users WHERE id = 1",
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
    let backend = ruled_backend(None, 100);
    let rows = ruled_read(&backend, "SELECT email FROM active_users WHERE id = 1")
        .await
        .expect("view");
    assert!(is_email_token(&rows[0]["email"]), "{}", rows[0]);
    let refusal = ruled_refusal(&backend, "SELECT id FROM users_with_ssn").await;
    assert!(refusal.contains("users_with_ssn"), "{refusal}");
}

#[tokio::test]
async fn column_rules_refuse_views_whose_body_the_user_cannot_read() {
    let backend = ruled_backend(Some("policy_viewer"), 100);
    ruled_read(&backend, "SELECT id FROM audit").await.expect("table read");
    let refusal = ruled_refusal(&backend, "SELECT id FROM active_users").await;
    assert!(refusal.contains("column policy"), "{refusal}");
}

#[tokio::test]
async fn column_rules_refuse_ruled_columns_outside_the_output() {
    let backend = ruled_backend(None, 100);
    for query in [
        "SELECT id FROM users WHERE email = 'alice@example.com'",
        "SELECT u.id FROM users u JOIN orders o ON o.customer_email = u.email",
        "SELECT count(*) FROM users GROUP BY email",
        "SELECT id FROM users ORDER BY ssn",
    ] {
        let refusal = ruled_refusal(&backend, query).await;
        assert!(refusal.contains("(ruled) used in"), "{query}: {refusal}");
    }
}

#[tokio::test]
async fn column_rules_refuse_conflicting_rules_in_one_column() {
    let backend = ruled_backend(None, 100);
    let refusal = ruled_refusal(&backend, "SELECT CONCAT(email, phone) AS contact FROM users").await;
    assert!(refusal.contains("conflicting"), "{refusal}");
}

#[tokio::test]
async fn column_rules_name_withheld_built_ins() {
    let backend = ruled_backend(None, 100);
    for (query, name, reason) in [
        (
            "SELECT LAST_INSERT_ID() AS v",
            "last_insert_id",
            "it reports state outside the statement",
        ),
        (
            "SELECT ROW_COUNT() AS v",
            "row_count",
            "it reports state outside the statement",
        ),
        (
            "SELECT FOUND_ROWS() AS v",
            "found_rows",
            "it reports state outside the statement",
        ),
        ("SELECT SLEEP(0) AS v", "sleep", "it delays the statement"),
        ("SELECT BENCHMARK(1, 1) AS v", "benchmark", "it delays the statement"),
    ] {
        let refusal = ruled_refusal(&backend, query).await;
        let expected = format!("column policy: function \"{name}\" is refused while column rules exist ({reason})");
        assert!(refusal.contains(&expected), "{query}: {refusal}");
    }
}

#[tokio::test]
async fn column_rules_allow_session_information_built_ins() {
    let backend = ruled_backend(None, 100);
    let mut calls = vec![
        "VERSION()",
        "DATABASE()",
        "SCHEMA()",
        "CONNECTION_ID()",
        "CURRENT_USER()",
        "CURRENT_USER",
        "CURRENT_ROLE()",
        "USER()",
        "SESSION_USER()",
        "SYSTEM_USER()",
    ];
    if database_backend() == database::Backend::Mariadb {
        calls.push("CURRENT_ROLE");
    }
    for call in calls {
        let query = format!("SELECT {call} AS v");
        let rows = ruled_read(&backend, &query).await.expect(&query);
        assert_eq!(rows.len(), 1, "{query}");
    }
}

#[tokio::test]
async fn column_rules_refuse_quoted_session_information_names() {
    let backend = ruled_backend(None, 100);
    for name in ["user", "database", "current_user"] {
        let query = format!("SELECT `{name}`() AS v");
        let refusal = ruled_refusal(&backend, &query).await;
        let expected = format!(r#"column policy: function "{name}" is not a known built-in"#);
        assert!(refusal.contains(&expected), "{query}: {refusal}");
    }
}

#[tokio::test]
async fn column_rules_refuse_unknown_functions_and_denied_relations() {
    let backend = ruled_backend(None, 100);
    for (query, reason) in [
        (
            "SELECT no_such_function(name) FROM users",
            r#"column policy: function "no_such_function" is not a known built-in"#,
        ),
        (
            "SELECT * FROM performance_schema.threads",
            r#"column policy: relation "performance_schema.threads" is denied"#,
        ),
        (
            "SELECT user FROM mysql.user",
            r#"column policy: relation "mysql.user" is denied"#,
        ),
    ] {
        let refusal = ruled_refusal(&backend, query).await;
        assert!(refusal.contains(reason), "{query}: {refusal}");
    }
}

#[tokio::test]
async fn column_rules_refuse_work_counters_and_checksums() {
    let backend = ruled_backend(None, 100);
    for query in [
        "SHOW SESSION STATUS LIKE 'Handler_read_rnd_next'",
        "SHOW GLOBAL STATUS",
        "SHOW TABLE STATUS LIKE 'users'",
    ] {
        let refusal = ruled_refusal(&backend, query).await;
        assert!(
            refusal.contains("column policy: this SHOW form is denied"),
            "{query}: {refusal}"
        );
    }
    let refusal = ruled_refusal(&backend, "SHOW VARIABLES LIKE 'last_insert_id'").await;
    assert!(
        refusal.contains("column policy: SHOW [SESSION] VARIABLES is denied; use SHOW GLOBAL VARIABLES"),
        "{refusal}"
    );
    for relation in [
        "performance_schema.session_status",
        "performance_schema.table_io_waits_summary_by_table",
        "information_schema.SESSION_VARIABLES",
        "information_schema.INNODB_METRICS",
    ] {
        let refusal = ruled_refusal(&backend, &format!("SELECT * FROM {relation}")).await;
        let expected = format!("column policy: relation \"{relation}\" is denied");
        assert!(refusal.contains(&expected), "{relation}: {refusal}");
    }
    let refusal = ruled_refusal(
        &backend,
        "SELECT TABLE_NAME, CHECKSUM FROM information_schema.TABLES WHERE TABLE_SCHEMA = 'information_schema'",
    )
    .await;
    assert!(
        refusal.contains("column policy: column \"information_schema.TABLES.CHECKSUM\" is denied"),
        "{refusal}"
    );
    ruled_read(&backend, "SHOW GLOBAL VARIABLES LIKE 'max_connections'")
        .await
        .expect("global variables");
    ruled_read(
        &backend,
        "SELECT TABLE_NAME, TABLE_ROWS FROM information_schema.TABLES WHERE TABLE_SCHEMA = 'information_schema'",
    )
    .await
    .expect("table names and row counts");
}

#[tokio::test]
async fn column_rules_refuse_index_and_optimizer_hints() {
    let backend = ruled_backend(None, 100);
    for query in [
        "SELECT id FROM users FORCE INDEX (PRIMARY)",
        "SELECT id FROM users USE INDEX FOR ORDER BY (PRIMARY)",
        "SELECT id FROM users IGNORE KEY (PRIMARY)",
        "SELECT /*+ INDEX(users PRIMARY) */ id FROM users",
        "SELECT id /*+ NO_INDEX(users) */ FROM users",
    ] {
        let refusal = ruled_refusal(&backend, query).await;
        assert!(
            refusal.contains("column policy: statement could not be analyzed (unsupported SQL)"),
            "{query}: {refusal}"
        );
    }
    ruled_read(&backend, "SELECT /* plain + note */ id FROM users")
        .await
        .expect("plain comment");
}

#[tokio::test]
async fn column_rules_deny_relations_the_user_cannot_see() {
    let backend = ruled_backend(Some("policy_viewer"), 100);
    let refusal = ruled_refusal(&backend, "SELECT * FROM mysql.help_topic").await;
    assert!(
        refusal.contains(r#"column policy: relation "mysql.help_topic" is denied"#),
        "{refusal}"
    );
}

#[tokio::test]
async fn column_rules_explain_ruled_relations_returns_pruned_plan() {
    let backend = ruled_backend(None, 100);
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
    let plan = explain_plan(&response.rows);
    assert!(plan.get("query_block").is_some(), "{plan}");
    assert!(plan.to_string().contains("\"users\""), "{plan}");
    assert!(!has_key(&plan, "attached_condition"), "{plan}");
}

#[tokio::test]
async fn column_rules_refuse_explain_analyze_of_ruled_relations() {
    let backend = ruled_backend(None, 100);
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
    // MariaDB refuses every analyze under rules before the planner runs.
    let expected = match database_backend() {
        database::Backend::Mariadb => "ANALYZE is denied on MariaDB while column rules exist",
        _ => "EXPLAIN ANALYZE on ruled relation",
    };
    assert!(error.to_string().contains(expected), "{error}");
    assert_eq!(
        ErrorData::from(error).data,
        Some(serde_json::json!({ "kind": "refused", "gate": "explain-analyze" })),
        "a counted column-rule refusal"
    );
}

#[tokio::test]
async fn column_rules_analyze_of_unruled_relations_per_flavour() {
    let result = ruled_backend(None, 100)
        .explain(
            PinnedExplainRequest {
                query: "SELECT id FROM tags".into(),
                analyze: true,
                ..Default::default()
            },
            None,
        )
        .await;
    match database_backend() {
        // The planner cannot read MariaDB's ANALYZE statement, so every one is denied.
        database::Backend::Mariadb => {
            let error = result.expect_err("MariaDB analyze under rules");
            assert!(
                error
                    .to_string()
                    .contains("ANALYZE is denied on MariaDB while column rules exist"),
                "{error}"
            );
        }
        _ => assert!(!result.expect("unruled analyze").rows.is_empty()),
    }
}

#[tokio::test]
async fn column_rules_refuse_read_query_explain_of_ruled_relations_in_other_forms() {
    let backend = ruled_backend(None, 100);
    for query in [
        "EXPLAIN SELECT email FROM users",
        "EXPLAIN FORMAT=TREE SELECT email FROM users",
    ] {
        let error = ruled_refusal(&backend, query).await;
        assert!(error.contains("use the explain tool"), "{query}: {error}");
    }
    let error = ruled_refusal(&backend, "EXPLAIN ANALYZE SELECT email FROM users").await;
    assert!(error.contains("explain without ANALYZE"), "{error}");
}

#[tokio::test]
async fn column_rules_read_query_json_explain_of_ruled_relations_returns_pruned_plan() {
    let backend = ruled_backend(None, 100);
    let rows = ruled_read(&backend, "EXPLAIN FORMAT=JSON SELECT email FROM users WHERE id = 1")
        .await
        .expect("ruled explain");
    let plan = explain_plan(&rows);
    assert!(plan.get("query_block").is_some(), "{plan}");
    assert!(!has_key(&plan, "attached_condition"), "{plan}");
}

#[tokio::test]
async fn column_rules_restore_the_explain_format_after_a_pruned_plan() {
    // One pooled connection, so every call reuses the session the pin touched.
    let config = database::Config {
        max_pool_size: 1,
        ..base_db_config(false)
    };
    let backend = MysqlBackend::new(
        &config,
        Privacy::from_config(Some(&privacy::Config {
            key: Some(PRIVACY_TEST_KEY.into()),
            rules: privacy::Rules::new(standard_rules()),
            ..privacy::Config::default()
        }))
        .expect("privacy builds"),
        Mode::new(config.read_only, config.name.is_some()),
    );
    let unruled = async |backend: &MysqlBackend| {
        let response = backend
            .explain(
                PinnedExplainRequest {
                    query: "SELECT note FROM audit".into(),
                    ..Default::default()
                },
                None,
            )
            .await
            .expect("unruled explain");
        explain_plan(&response.rows).get("query_block").is_some()
    };
    let before = unruled(&backend).await;
    backend
        .explain(
            PinnedExplainRequest {
                query: "SELECT email FROM users".into(),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("ruled explain");
    assert_eq!(unruled(&backend).await, before, "the server's format version is back");
}

#[tokio::test]
async fn column_rules_refuse_explaining_ruled_columns_in_conditions() {
    let backend = ruled_backend(None, 100);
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
    let backend = ruled_backend(None, 100);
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
    // Unpruned plans keep the server's format version: `MySQL` 9.5+ defaults to 2.
    let plan = explain_plan(&response.rows);
    assert!(plan.to_string().contains("'x'"), "{plan}");
}

/// Parses the single `EXPLAIN` cell of a `FORMAT=JSON` plan.
fn explain_plan(rows: &[Value]) -> Value {
    assert_eq!(rows.len(), 1, "{rows:?}");
    let text = rows[0]["EXPLAIN"].as_str().expect("EXPLAIN cell is a string");
    serde_json::from_str(text).expect("EXPLAIN cell is JSON")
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
    let backend = ruled_backend(None, 100);
    let refusal = ruled_write_refusal(&backend, "INSERT INTO audit (note) SELECT email FROM users").await;
    assert!(refusal.contains("column policy"), "{refusal}");
    let rows = ruled_read(&backend, "SELECT count(*) AS n FROM audit")
        .await
        .expect("count");
    assert_eq!(rows[0]["n"], 2);
}

#[tokio::test]
async fn column_rules_redact_returning_rows() {
    let backend = ruled_backend(None, 100);
    let insert = "INSERT INTO policy_hashed (id, email) SELECT 90, email FROM policy_hashed WHERE id = 1 \
                  RETURNING id, email";
    let delete = "DELETE FROM policy_hashed WHERE id = 90 RETURNING email";
    if database_backend() == database::Backend::Mariadb {
        for query in [insert, delete] {
            let response = backend
                .write(PinnedWriteRequest { query: query.into() }, None)
                .await
                .expect(query);
            assert_eq!(response.rows.len(), 1, "{query}");
            assert!(
                is_email_token(&response.rows[0]["email"]),
                "{query}: {}",
                response.rows[0]
            );
        }
    } else {
        // MySQL has no `RETURNING`: a syntax error that runs nothing.
        let refusal = ruled_write_refusal(&backend, insert).await;
        assert!(!refusal.contains("alice@example.com"), "{refusal}");
        assert_eq!(count_id(&backend, "policy_hashed", 90).await, 0);
    }
}

/// Counts the rows of `table` whose `id` is `id`.
async fn count_id(backend: &MysqlBackend, table: &str, id: i64) -> Value {
    let query = format!("SELECT count(*) AS n FROM {table} WHERE id = {id}");
    ruled_read(backend, &query).await.expect(&query)[0]["n"].clone()
}

/// The token `SELECT email FROM <table> WHERE id = <id>` reads.
async fn stored_token(backend: &MysqlBackend, table: &str, id: i64) -> Value {
    let query = format!("SELECT email FROM {table} WHERE id = {id}");
    ruled_read(backend, &query).await.expect(&query)[0]["email"].clone()
}

#[tokio::test]
async fn column_rules_refuse_chosen_values_in_hashed_columns() {
    let backend = ruled_backend(None, 100);
    let before = stored_token(&backend, "policy_hashed", 1).await;
    for query in [
        "INSERT INTO policy_hashed (id, email) VALUES (900, 'x@example.com')",
        "INSERT INTO policy_hashed (id, email) SELECT 900, name FROM users WHERE id = 1",
        "UPDATE policy_hashed SET email = 'x@example.com' WHERE id = 1",
        "INSERT INTO policy_hashed (id, email) VALUES (1, NULL) \
         ON DUPLICATE KEY UPDATE email = 'x@example.com'",
    ] {
        let refusal = ruled_write_refusal(&backend, query).await;
        assert!(
            refusal.contains(
                r#"column "app.policy_hashed.email" is hashed and only takes copies of columns hashed the same way, or NULL"#
            ),
            "{query}: {refusal}"
        );
    }
    assert_eq!(count_id(&backend, "policy_hashed", 900).await, 0);
    assert_eq!(stored_token(&backend, "policy_hashed", 1).await, before);
}

#[tokio::test]
async fn column_rules_refuse_derived_copies_into_hashed_columns() {
    let backend = ruled_backend(None, 100);
    let query = "INSERT INTO policy_hashed_copy (id, email) SELECT 900, lower(email) FROM policy_hashed WHERE id = 1";
    let refusal = ruled_write_refusal(&backend, query).await;
    assert!(
        refusal.contains("would weaken the rules of its source columns"),
        "{refusal}"
    );
    assert_eq!(count_id(&backend, "policy_hashed_copy", 900).await, 0);
}

/// The values of `<table>.<column>`, ordered by `id`.
async fn masked_rows(backend: &MysqlBackend, table: &str, column: &str) -> Vec<Value> {
    let query = format!("SELECT {column} FROM {table} ORDER BY id");
    let rows = ruled_read(backend, &query).await.expect(&query);
    rows.into_iter().map(|row| row[column].clone()).collect()
}

#[tokio::test]
async fn column_rules_refuse_derived_writes_into_same_ruled_columns() {
    let backend = ruled_backend(None, 100);
    let notes = masked_rows(&backend, "policy_masked", "note").await;
    for query in [
        "INSERT INTO policy_masked_copy (id, phone) SELECT id + 900, IF(phone LIKE '+1%', NULL, '1') FROM policy_masked",
        "UPDATE policy_masked SET note = IF(phone LIKE '+1%', NULL, 'x')",
    ] {
        let refusal = ruled_write_refusal(&backend, query).await;
        assert!(
            refusal.contains("would weaken the rules of its source columns"),
            "{query}: {refusal}"
        );
    }
    assert_eq!(count_id(&backend, "policy_masked_copy", 901).await, 0);
    assert_eq!(count_id(&backend, "policy_masked_copy", 902).await, 0);
    assert_eq!(masked_rows(&backend, "policy_masked", "note").await, notes);

    let query = "INSERT INTO policy_masked_copy (id, phone) SELECT id + 910, phone FROM policy_masked";
    assert_eq!(
        backend
            .write(PinnedWriteRequest { query: query.into() }, None)
            .await
            .expect(query)
            .rows_affected,
        2
    );
    assert_eq!(
        masked_rows(&backend, "policy_masked_copy", "phone").await,
        masked_rows(&backend, "policy_masked", "phone").await
    );
    let query = "DELETE FROM policy_masked_copy WHERE id > 900";
    assert_eq!(
        backend
            .write(PinnedWriteRequest { query: query.into() }, None)
            .await
            .expect(query)
            .rows_affected,
        2
    );
}

#[tokio::test]
async fn column_rules_refuse_writes_the_database_fills_into_hashed_columns() {
    let backend = ruled_backend(None, 100);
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
        (
            "policy_hashed_on_update",
            "INSERT INTO policy_hashed_on_update (id) VALUES (900)",
        ),
        (
            "policy_hashed_on_update",
            "UPDATE policy_hashed_on_update SET id = 901 WHERE id = 900",
        ),
    ] {
        let refusal = ruled_write_refusal(&backend, query).await;
        assert!(
            refusal.contains(&format!(
                r#"column "app.{table}.email" is hashed and filled by the database, so this write is refused"#
            )),
            "{query}: {refusal}"
        );
        assert_eq!(count_id(&backend, table, 900).await, 0, "{query}");
    }
}

/// Counts the rows of `policy_cascade_parent` whose `k` is `k`.
async fn count_parent(backend: &MysqlBackend, k: &str) -> Value {
    let query = format!("SELECT count(*) AS n FROM policy_cascade_parent WHERE k = '{k}'");
    ruled_read(backend, &query).await.expect(&query)[0]["n"].clone()
}

#[tokio::test]
async fn column_rules_refuse_writes_cascades_or_triggers_could_steer_into_hashed_columns() {
    let backend = ruled_backend(None, 100);
    let query = "SELECT k FROM policy_cascade_child WHERE id = 1";
    let child = ruled_read(&backend, query).await.expect(query)[0]["k"].clone();
    assert!(is_email_token(&child), "{child}");
    for (query, refusal) in [
        (
            "UPDATE policy_cascade_parent SET k = 'y@example.com' WHERE k = 'alice@example.com'",
            r#"column "app.policy_cascade_child.k" is hashed and filled by the database, so this write is refused"#,
        ),
        (
            "INSERT INTO policy_hashed_trigger (id, email) VALUES (900, NULL)",
            r#"relation "app.policy_hashed_trigger" has triggers or rules, which may fill hashed columns, so writes to it are refused"#,
        ),
    ] {
        let refusal_text = ruled_write_refusal(&backend, query).await;
        assert!(refusal_text.contains(refusal), "{query}: {refusal_text}");
    }
    assert_eq!(count_parent(&backend, "alice@example.com").await, 1);
    assert_eq!(ruled_read(&backend, query).await.expect(query)[0]["k"], child);
    assert_eq!(count_id(&backend, "policy_hashed_trigger", 900).await, 0);
}

#[tokio::test]
async fn column_rules_allow_same_hash_copies_nulls_and_omitted_hashed_columns() {
    let backend = ruled_backend(None, 100);
    for query in [
        "INSERT INTO policy_hashed_copy (id, email) SELECT 910, email FROM policy_hashed WHERE id = 1",
        "INSERT INTO policy_hashed (id, email) VALUES (911, NULL)",
        // `email` is declared `DEFAULT NULL`, which `MariaDB` reports as the text `NULL`.
        "INSERT INTO policy_hashed (id) VALUES (912)",
        "INSERT INTO policy_hashed (id, email) VALUES (913, DEFAULT)",
    ] {
        let response = backend
            .write(PinnedWriteRequest { query: query.into() }, None)
            .await
            .expect(query);
        assert_eq!(response.rows_affected, 1, "{query}");
    }
    let copied = stored_token(&backend, "policy_hashed_copy", 910).await;
    assert!(is_email_token(&copied), "{copied}");
    assert_eq!(copied, stored_token(&backend, "policy_hashed", 1).await);
    for id in [911, 912, 913] {
        assert_eq!(stored_token(&backend, "policy_hashed", id).await, Value::Null);
    }
    for query in [
        "DELETE FROM policy_hashed_generated WHERE id = 910",
        "DELETE FROM policy_hashed_on_update WHERE id = 910",
        "DELETE FROM policy_hashed_copy WHERE id = 910",
        "DELETE FROM policy_hashed WHERE id IN (911, 912, 913)",
    ] {
        backend
            .write(PinnedWriteRequest { query: query.into() }, None)
            .await
            .expect(query);
    }
}

#[tokio::test]
async fn column_rules_keep_positions_across_pages() {
    let backend = ruled_backend(None, 2);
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
    let backend = ruled_backend(None, 100);
    // 1366 quotes the rejected value.
    let refusal = ruled_write_refusal(&backend, "UPDATE orders SET user_id = 'leak-me' WHERE id = 1").await;
    assert!(refusal.contains("withheld"), "{refusal}");
    assert!(!refusal.contains("leak-me"), "{refusal}");
    // 1264 and 1406 report the failing row, which a value computed from a ruled column can choose.
    for (query, number) in [
        (
            "INSERT INTO audit (user_id) SELECT 99999999999 FROM users WHERE id = 1",
            1264,
        ),
        (
            "INSERT INTO audit (action) SELECT REPEAT('x', 41) FROM users WHERE id = 1",
            1406,
        ),
    ] {
        let refusal = ruled_write_refusal(&backend, query).await;
        assert!(refusal.contains(&format!("error {number}")), "{refusal}");
        assert!(refusal.contains("withheld"), "{refusal}");
        assert!(!refusal.contains("at row"), "{refusal}");
    }
    if database_backend() == database::Backend::Mysql {
        let refusal = ruled_refusal(&backend, "SELECT JSON_EXTRACT('{}', email) AS x FROM users").await;
        assert!(refusal.contains("withheld"), "{refusal}");
        // 3141 reports the position of the invalid JSON text, here the first character's code.
        let refusal = ruled_refusal(
            &backend,
            "SELECT CAST(CONCAT(REPEAT(' ', ASCII(email)), 'x') AS JSON) AS x FROM users",
        )
        .await;
        assert!(refusal.contains("withheld"), "{refusal}");
    }
}

#[tokio::test]
async fn column_rules_replace_and_drop_views() {
    let backend = ruled_backend(None, 100);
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
async fn column_rules_refuse_multi_statement_writes_and_executable_comments() {
    let backend = ruled_backend(None, 100);
    for (query, expected) in [
        (
            "UPDATE audit SET note = 'a' WHERE id = 1; UPDATE audit SET note = 'ok' WHERE id = 1",
            "single statements",
        ),
        (
            "UPDATE audit SET note = 'x' /*! , user_id = 3 */ WHERE id = 1",
            "executable comments",
        ),
        (
            "UPDATE audit SET note = 'x' /*M! , user_id = 3 */ WHERE id = 1",
            "executable comments",
        ),
    ] {
        let refusal = ruled_write_refusal(&backend, query).await;
        assert!(refusal.contains(expected), "{query}: {refusal}");
    }
    let rows = ruled_read(&backend, "SELECT note, user_id FROM audit WHERE id = 1")
        .await
        .expect("audit");
    assert_eq!(rows[0]["note"], "ok");
    assert_eq!(rows[0]["user_id"], 1);
}

/// Reads the names of the system variables the server under test holds only per session.
async fn session_only_variables() -> Vec<String> {
    let query = match database_backend() {
        database::Backend::Mariadb => {
            "SELECT VARIABLE_NAME AS n FROM information_schema.SYSTEM_VARIABLES WHERE VARIABLE_SCOPE = 'SESSION ONLY'"
        }
        _ => {
            "SELECT VARIABLE_NAME AS n FROM performance_schema.session_variables \
             WHERE VARIABLE_NAME NOT IN (SELECT VARIABLE_NAME FROM performance_schema.global_variables)"
        }
    };
    let backend = backend(true, true, database::Config::DEFAULT_PAGE_SIZE);
    collect_all_paged_read_query(&backend, query)
        .await
        .iter()
        .map(|row| row["n"].as_str().expect("variable name is text").to_lowercase())
        .collect()
}

#[tokio::test]
async fn column_rules_refuse_variables() {
    let backend = ruled_backend(None, 100);
    let refusal = ruled_write_refusal(&backend, "UPDATE audit SET note = @x WHERE id = 2").await;
    assert!(
        refusal.contains(
            r#"column policy: user variable "@x" is refused while column rules exist (it carries values between statements)"#
        ),
        "{refusal}"
    );
    let names = session_only_variables().await;
    assert!(names.iter().any(|name| name == "warning_count"), "{names:?}");
    let cases = names
        .iter()
        .flat_map(|name| {
            [
                (format!("SELECT @@{name} AS v"), format!("@@{name}")),
                (format!("SELECT @@SESSION.{name} AS v"), format!("@@SESSION.{name}")),
            ]
        })
        .chain(
            [
                ("SELECT @@session/**/.warning_count AS v", "@@session.warning_count"),
                ("SELECT @@session.'warning_count' AS v", "@@session.'warning_count'"),
            ]
            .map(|(query, name)| (query.to_owned(), name.to_owned())),
        );
    for (query, name) in cases {
        let refusal = ruled_refusal(&backend, &query).await;
        assert!(
            refusal.contains(&format!(
                "column policy: system variable \"{name}\" is refused while column rules exist (it reports state outside the statement)"
            )),
            "{query}: {refusal}"
        );
    }
}

#[tokio::test]
async fn column_rules_pass_other_system_variables() {
    let backend = ruled_backend(None, 100);
    let rows = ruled_read(
        &backend,
        "SELECT @@version AS v, VERSION() AS w, @@GLOBAL.max_connections AS c, @@session /* c */ . time_zone AS z",
    )
    .await
    .expect("system variables");
    assert_eq!(rows[0]["v"], rows[0]["w"]);
    assert!(rows[0]["c"].as_u64().is_some_and(|c| c > 0), "{rows:?}");
    assert!(rows[0]["z"].is_string(), "{rows:?}");
    let rows = ruled_read(
        &backend,
        "SELECT id FROM users WHERE @@version <> '' ORDER BY id LIMIT 1",
    )
    .await
    .expect("system variable in a filter");
    assert_eq!(rows.len(), 1);
}

#[tokio::test]
async fn column_rules_follow_renamed_columns() {
    let backend = ruled_backend(None, 100);
    let derived_list = "SELECT * FROM (SELECT email, name FROM users WHERE id = 1) AS t(a, b)";
    // MariaDB parses a derived column list (`AS t(a, b)`) from 11.7 on.
    let derived_lists = database_backend() != database::Backend::Mariadb || server_version().await >= Line::new(11, 7);
    for query in [
        "WITH c(a, b) AS (SELECT email, name FROM users WHERE id = 1) SELECT * FROM c",
        derived_list,
        "SELECT d.a, d.b FROM (SELECT email AS a, name AS b FROM users WHERE id = 1) AS d",
    ] {
        if query == derived_list && !derived_lists {
            let refusal = ruled_refusal(&backend, query).await;
            assert!(refusal.contains("1064"), "{refusal}");
            assert!(!refusal.contains("alice@example.com"), "{refusal}");
            continue;
        }
        let rows = ruled_read(&backend, query).await.expect(query);
        assert!(is_email_token(&rows[0]["a"]), "{query}: {}", rows[0]);
        assert_eq!(rows[0]["b"], "Alice Johnson", "{query}");
    }
}

#[tokio::test]
async fn column_rules_refuse_writes_reading_views_that_cannot_roll_back() {
    let backend = ruled_backend(None, 100);
    let refusal = ruled_write_refusal(
        &backend,
        "CREATE TABLE policy_ctas AS SELECT id, name FROM active_users",
    )
    .await;
    assert!(refusal.contains("roll back"), "{refusal}");
    for query in [
        "CREATE TABLE policy_copy (id INT, name VARCHAR(100)) ENGINE=InnoDB",
        "INSERT INTO policy_copy (id, name) SELECT id, name FROM active_users",
        "CREATE TABLE policy_myisam (id INT, name VARCHAR(100)) ENGINE=MyISAM",
        "INSERT INTO policy_myisam (id, name) SELECT id, name FROM users",
    ] {
        backend
            .write(PinnedWriteRequest { query: query.into() }, None)
            .await
            .expect(query);
    }
    let refusal = ruled_write_refusal(
        &backend,
        "INSERT INTO policy_myisam (id, name) SELECT id, name FROM active_users",
    )
    .await;
    assert!(refusal.contains("roll back"), "{refusal}");
    for query in ["DROP TABLE policy_copy", "DROP TABLE policy_myisam"] {
        backend
            .write(PinnedWriteRequest { query: query.into() }, None)
            .await
            .expect(query);
    }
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
async fn json_object_comes_back_in_canonical_order() {
    if database_backend() == database::Backend::Mariadb {
        eprintln!("skip: MariaDB returns JSON as text");
        return;
    }
    let rows = ruled_read(
        &backend(true, true, database::Config::DEFAULT_PAGE_SIZE),
        "SELECT JSON_OBJECT('bb', 1, 'a', 2) AS j",
    )
    .await
    .expect("read");
    assert_eq!(keys(&rows[0]["j"]), ["a", "bb"]);
}

#[tokio::test]
async fn write_query_returning_keys_follow_returning_order() {
    if database_backend() != database::Backend::Mariadb {
        eprintln!("skip: MySQL has no RETURNING");
        return;
    }
    let backend = backend(false, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = backend
        .write(
            PinnedWriteRequest {
                query: "INSERT INTO users (name, email) VALUES ('Order', 'order@test.com') RETURNING name, id, email"
                    .into(),
            },
            Some("app".into()),
        )
        .await
        .expect("insert");
    backend
        .write(
            PinnedWriteRequest {
                query: "DELETE FROM users WHERE email = 'order@test.com'".into(),
            },
            Some("app".into()),
        )
        .await
        .expect("clean up");
    assert_eq!(keys(&response.rows[0]), ["name", "id", "email"]);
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

#[tokio::test]
async fn test_write_drop_database_evicts_its_pool() {
    // One session per pool: the session that drops its own default database
    // is the one a later call on that database would reuse.
    let backend = backend_with(&database::Config {
        max_pool_size: 1,
        name: None,
        ..base_db_config(false)
    });
    let db = "dbmcp_evict_pool";
    let _ = backend
        .write(
            PinnedWriteRequest {
                query: format!("DROP DATABASE IF EXISTS {db}"),
            },
            None,
        )
        .await;
    backend
        .write(
            PinnedWriteRequest {
                query: format!("CREATE DATABASE {db}"),
            },
            None,
        )
        .await
        .expect("create");

    backend
        .write(
            PinnedWriteRequest {
                query: format!("DROP DATABASE {db}"),
            },
            Some(db.into()),
        )
        .await
        .expect("drop");
    backend
        .write(
            PinnedWriteRequest {
                query: format!("CREATE DATABASE {db}"),
            },
            None,
        )
        .await
        .expect("recreate");
    backend
        .write(
            PinnedWriteRequest {
                query: "CREATE TABLE t (id INT)".into(),
            },
            Some(db.into()),
        )
        .await
        .expect("a fresh pool selects the recreated database");

    let rows = backend
        .read(
            PinnedReadRequest {
                query: "SELECT COUNT(*) AS n FROM t".into(),
                ..Default::default()
            },
            Some(db.into()),
        )
        .await
        .expect("read from the recreated database");
    assert_eq!(rows.rows[0]["n"], 0);

    backend
        .write(
            PinnedWriteRequest {
                query: format!("DROP DATABASE {db}"),
            },
            None,
        )
        .await
        .expect("cleanup");
}
