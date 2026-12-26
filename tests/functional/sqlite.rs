//! Functional tests for `SQLite`.
//!
//! Tests call the source methods directly, the ones each tool's `invoke` forwards to.
//! `DB_PATH` names the seeded database that `tests/run.sh` generates with Docker
//! Compose. CLI tests spawn the `dbmcp` binary to check env-var parsing.
//!
//! ```bash
//! ./tests/run.sh --filter sqlite
//! ```

mod probe;
mod rows;

use dbmcp_miniglob::{Segment, parse};
use dbmcp_policy::{Privacy, Process};
use dbmcp_source::types::{Detail, ReadRequest, WriteRequest};
use dbmcp_source::{Mode, Timeout};
use dbmcp_sql::SqlError;
use dbmcp_sqlite::types::{ExplainRequest, ObjectKind, ObjectsRequest};
use dbmcp_sqlite::{SqliteSource, ToolError};
use dbmcp_types::{database, privacy};
use rmcp::ServiceExt;
use rmcp::model::CallToolRequestParams;
use rmcp::transport::TokioChildProcess;
use serde_json::Value;
use std::path::Path;
use std::sync::Arc;

fn built_privacy(config: Option<&privacy::Config>) -> Privacy {
    let process = Process::new(config).expect("process builds");
    Privacy::new(&process, config).expect("privacy builds")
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

fn base_db_config(readonly: bool) -> database::Config {
    database::Config {
        backend: database::Backend::Sqlite,
        name: Some(std::env::var("DB_PATH").expect("DB_PATH must be set")),
        readonly,
        ..database::Config::default()
    }
}

fn source(readonly: bool) -> SqliteSource {
    source_with(&base_db_config(readonly))
}

fn source_with(source: &database::Config) -> SqliteSource {
    new_source(source, Privacy::default())
}

fn source_with_page_size(page_size: u16) -> SqliteSource {
    source_with(&database::Config {
        page_size,
        ..base_db_config(false)
    })
}

#[tokio::test]
async fn test_write_query_insert_and_verify() {
    let source = source(false);

    let insert = WriteRequest {
        query: "INSERT INTO users (name, email) VALUES ('WriteTest', 'write@test.com')".into(),
    };
    source.write(insert).await.unwrap();

    let select = ReadRequest {
        query: "SELECT name FROM users WHERE email = 'write@test.com'".into(),
        cursor: None,
        timeout: None,
    };
    let rows = source.read(select).await.unwrap();
    let arr = &rows.rows;
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["name"], "WriteTest");

    let delete = WriteRequest {
        query: "DELETE FROM users WHERE email = 'write@test.com'".into(),
    };
    source.write(delete).await.unwrap();
}

#[tokio::test]
async fn test_write_query_update() {
    let source = source(false);

    let insert = WriteRequest {
        query: "INSERT INTO users (name, email) VALUES ('Before', 'update@test.com')".into(),
    };
    source.write(insert).await.unwrap();

    let update = WriteRequest {
        query: "UPDATE users SET name = 'After' WHERE email = 'update@test.com'".into(),
    };
    source.write(update).await.unwrap();

    let select = ReadRequest {
        query: "SELECT name FROM users WHERE email = 'update@test.com'".into(),
        cursor: None,
        timeout: None,
    };
    let rows = source.read(select).await.unwrap();
    let arr = &rows.rows;
    assert_eq!(arr[0]["name"], "After");

    let delete = WriteRequest {
        query: "DELETE FROM users WHERE email = 'update@test.com'".into(),
    };
    source.write(delete).await.unwrap();
}

#[tokio::test]
async fn test_write_query_delete() {
    let source = source(false);

    let insert = WriteRequest {
        query: "INSERT INTO users (name, email) VALUES ('Deletable', 'delete@test.com')".into(),
    };
    source.write(insert).await.unwrap();

    let delete = WriteRequest {
        query: "DELETE FROM users WHERE email = 'delete@test.com'".into(),
    };
    source.write(delete).await.unwrap();

    let select = ReadRequest {
        query: "SELECT * FROM users WHERE email = 'delete@test.com'".into(),
        cursor: None,
        timeout: None,
    };
    let rows = source.read(select).await.unwrap();
    let arr = &rows.rows;
    assert!(arr.is_empty(), "Row should be deleted");
}

#[tokio::test]
async fn test_lists_tables() {
    let source = source(false);

    let response = source.objects(ObjectsRequest::default()).await.unwrap();
    let tables = response.objects.as_brief().expect("brief mode");

    for expected in ["users", "posts", "tags", "post_tags"] {
        assert!(
            tables.iter().any(|t| t == expected),
            "Missing '{expected}' in: {tables:?}"
        );
    }
}

#[tokio::test]
async fn test_executes_sql() {
    let source = source(false);
    let request = ReadRequest {
        query: "SELECT * FROM users ORDER BY id".into(),
        cursor: None,
        timeout: None,
    };

    let response = source.read(request).await.unwrap();
    assert_eq!(response.rows.len(), 3, "Expected 3 users, got {}", response.rows.len());
}

#[tokio::test]
async fn read_refuses_unsafe_sql() {
    let source = source(false);
    for (sql, expected) in [
        (
            "INSERT INTO users (name, email) VALUES ('Hacker', 'hack@evil.com')",
            SqlError::ReadonlyViolation,
        ),
        ("", SqlError::ReadonlyViolation),
        ("   \t\n  ", SqlError::ReadonlyViolation),
        ("SELECT 1; DROP TABLE users", SqlError::MultiStatement),
        (
            "SELECT * FROM users INTO OUTFILE '/tmp/out'",
            SqlError::IntoOutfileBlocked,
        ),
        ("PRAGMA user_version(5)", SqlError::PragmaBlocked),
        ("PRAGMA user_version = 5", SqlError::PragmaBlocked),
    ] {
        let request = ReadRequest {
            query: sql.into(),
            cursor: None,
            timeout: None,
        };
        let err = source.read(request).await.expect_err(sql);
        assert_eq!(err.to_string(), expected.to_string(), "{sql:?}");
    }
}

#[tokio::test]
async fn read_runs_pragma_reads() {
    let source = source(false);
    let read = |query: &str| {
        source.read(ReadRequest {
            query: query.into(),
            cursor: None,
            timeout: None,
        })
    };

    let columns = read("PRAGMA table_info(users)").await.expect("table_info runs").rows;
    let names: Vec<&Value> = columns.iter().map(|column| &column["name"]).collect();
    assert_eq!(names[..3], ["id", "name", "email"], "{columns:?}");

    let header = read("pragma main.USER_VERSION;").await.expect("user_version runs").rows;
    assert_eq!(header, [serde_json::json!({ "user_version": 0 })]);

    read("PRAGMA user_version(5)").await.expect_err("setter refused");
    let header = read("PRAGMA user_version").await.expect("user_version runs").rows;
    assert_eq!(header[0]["user_version"], 0, "user_version must stay unset");
}

#[tokio::test]
async fn test_read_query_timeout_argument() {
    let source = source_with(&database::Config {
        query_timeout: 5,
        max_query_timeout: 10,
        ..base_db_config(false)
    });
    let request = |timeout| ReadRequest {
        query: "SELECT 1 AS value".into(),
        cursor: None,
        timeout: Some(timeout),
    };

    let response = source.read(request(1)).await;
    assert!(response.is_ok(), "fast query succeeds with a 1s timeout");
    let err = source.read(request(11)).await.expect_err("above the cap");
    assert_eq!(err.to_string(), "timeout 11s exceeds the maximum of 10s");
}

#[tokio::test]
async fn test_query_timeout_disabled_with_zero() {
    let source = source_with(&database::Config {
        query_timeout: 0,
        ..base_db_config(false)
    });
    let request = ReadRequest {
        query: "SELECT * FROM users ORDER BY id".into(),
        cursor: None,
        timeout: None,
    };

    let response = source.read(request).await;
    assert!(response.is_ok(), "Query should succeed without timeout");
}

#[tokio::test]
async fn test_query_timeout_stops_long_statement() {
    let source = source_with(&database::Config {
        query_timeout: 1,
        ..base_db_config(true)
    });
    // Counting an endless recursive CTE yields no row until the statement ends.
    let endless = ReadRequest {
        query: "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT COUNT(*) AS n FROM c".into(),
        cursor: None,
        timeout: None,
    };
    let fast = ReadRequest {
        query: "SELECT 1 AS value".into(),
        cursor: None,
        timeout: None,
    };

    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let error = source.read(endless).await.expect_err("endless query must time out");
        assert!(
            error.to_string().contains("Query timed out"),
            "unexpected error: {error}"
        );
        source.read(fast).await.expect("connection is usable after the timeout");
    })
    .await
    .expect("timed-out statement must stop and free the connection");
}

#[tokio::test]
async fn nul_byte_is_refused_and_connection_stays_usable() {
    let source = source_with(&database::Config {
        query_timeout: 1,
        ..base_db_config(false)
    });
    let read = |query: &str| {
        source.read(ReadRequest {
            query: query.into(),
            cursor: None,
            timeout: None,
        })
    };
    let refused = SqlError::UnreadableCharacter.to_string();

    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        for query in ["SELECT 1 AS a -- x\0y", "PRAGMA user_version -- x\0y"] {
            let error = read(query).await.expect_err("read refuses a NUL");
            assert_eq!(error.to_string(), refused, "{query:?}");
        }
        let query = "SELECT 1 AS a -- x\0y";
        let error = source
            .explain(ExplainRequest { query: query.into() })
            .await
            .expect_err("explain refuses a NUL");
        assert_eq!(error.to_string(), refused);
        let query = "UPDATE users SET name = name WHERE 0 -- x\0y";
        let error = source
            .write(WriteRequest { query: query.into() })
            .await
            .expect_err("write refuses a NUL");
        assert_eq!(error.to_string(), refused);

        let rows = read("SELECT 2 AS b").await.expect("connection is usable").rows;
        assert_eq!(rows, [serde_json::json!({ "b": 2 })]);
    })
    .await
    .expect("a NUL must not leave the connection stuck");
}

#[tokio::test]
async fn test_explain_query_select() {
    let source = source(false);
    let request = ExplainRequest {
        query: "SELECT * FROM users".into(),
    };

    let response = source.explain(request).await.unwrap();
    let plan = &response.rows;
    assert!(!plan.is_empty(), "Expected non-empty execution plan");
}

#[tokio::test]
async fn test_explain_query_invalid_sql() {
    let source = source(false);
    let request = ExplainRequest {
        query: "NOT VALID SQL AT ALL".into(),
    };

    let response = source.explain(request).await;
    assert!(response.is_err(), "Expected error for invalid SQL");
}

#[tokio::test]
async fn test_explain_query_multi_statement_blocked() {
    let source = source(true);
    let request = ExplainRequest {
        query: "SELECT 1; CREATE TABLE readonly_probe_explain(i int)".into(),
    };

    let response = source.explain(request).await;
    let err_msg = format!(
        "{}",
        response.expect_err("Expected multi-statement EXPLAIN to be blocked")
    );
    assert!(
        err_msg.contains("single statements"),
        "Expected multi-statement error, got: {err_msg}"
    );

    let select = ReadRequest {
        query: "SELECT COUNT(*) AS n FROM sqlite_master WHERE type = 'table' AND name = 'readonly_probe_explain'"
            .into(),
        cursor: None,
        timeout: None,
    };
    let rows = source.read(select).await.unwrap();
    assert_eq!(rows.rows[0]["n"], 0, "Second statement must not have executed");
}

#[tokio::test]
async fn test_explain_query_pragma_blocked() {
    let source = source(false);
    for query in ["PRAGMA case_sensitive_like=1", "PRAGMA hard_heap_limit=123456789"] {
        let error = source
            .explain(ExplainRequest { query: query.into() })
            .await
            .expect_err("explain must refuse a PRAGMA");
        assert!(
            error.to_string().contains("this PRAGMA is not allowed"),
            "{query}: {error}"
        );
    }

    let check = ReadRequest {
        query: "SELECT 'a' LIKE 'A' AS ci, (SELECT hard_heap_limit FROM pragma_hard_heap_limit) AS hhl".into(),
        cursor: None,
        timeout: None,
    };
    let rows = source.read(check).await.expect("settings query runs").rows;
    assert_eq!(rows[0]["ci"], 1, "case_sensitive_like must stay off");
    assert_eq!(rows[0]["hhl"], 0, "hard_heap_limit must stay unset");
}

#[tokio::test]
async fn test_read_query_explain_write_blocked() {
    let source = source(false);
    for sql in [
        "EXPLAIN DELETE FROM users WHERE id < 0",
        "EXPLAIN QUERY PLAN DELETE FROM users WHERE id < 0",
    ] {
        let request = ReadRequest {
            query: sql.into(),
            cursor: None,
            timeout: None,
        };
        let err_msg = format!(
            "{}",
            source
                .read(request)
                .await
                .expect_err("Expected EXPLAIN write to be blocked")
        );
        assert!(
            err_msg.contains("read-only mode"),
            "Unexpected error for {sql:?}: {err_msg}"
        );
    }

    let request = ReadRequest {
        query: "EXPLAIN QUERY PLAN SELECT * FROM users".into(),
        cursor: None,
        timeout: None,
    };
    assert!(source.read(request).await.is_ok(), "EXPLAIN of a read must still work");
}

#[tokio::test]
async fn test_read_query_dangerous_functions_blocked() {
    let source = source(false);
    for sql in [
        "SELECT load_extension('/tmp/evil.so')",
        "SELECT writefile('/tmp/x', 'data')",
        "SELECT * FROM pragma_optimize",
    ] {
        let request = ReadRequest {
            query: sql.into(),
            cursor: None,
            timeout: None,
        };
        let err_msg = format!(
            "{}",
            source
                .read(request)
                .await
                .expect_err("Expected dangerous function to be blocked")
        );
        assert!(
            err_msg.contains("is not allowed"),
            "Unexpected error for {sql:?}: {err_msg}"
        );
    }
}

#[tokio::test]
async fn test_write_query_create_table() {
    let source = source(false);

    let create = WriteRequest {
        query: "CREATE TABLE write_test_create (id INTEGER PRIMARY KEY, value TEXT)".into(),
    };
    source.write(create).await.unwrap();

    let response = source.objects(ObjectsRequest::default()).await.unwrap();
    let tables = response.objects.as_brief().expect("brief mode");
    assert!(
        tables.iter().any(|t| t == "write_test_create"),
        "Created table should appear in list"
    );

    let drop = WriteRequest {
        query: "DROP TABLE write_test_create".into(),
    };
    source.write(drop).await.unwrap();
}

#[tokio::test]
async fn test_read_query_with_comments() {
    let source = source(false);
    let request = ReadRequest {
        query: "/* fetch users */ SELECT * FROM users ORDER BY id".into(),
        cursor: None,
        timeout: None,
    };

    let response = source.read(request).await.unwrap();
    let rows = &response.rows;
    assert_eq!(rows.len(), 3, "Comment-prefixed SELECT should work");
}

#[tokio::test]
async fn test_write_query_invalid_sql() {
    let source = source(false);
    let request = WriteRequest {
        query: "NOT VALID SQL AT ALL".into(),
    };

    let response = source.write(request).await;
    assert!(response.is_err(), "Expected error for invalid SQL in write_query");
}

#[tokio::test]
async fn test_read_query_with_line_comment() {
    let source = source(false);
    let request = ReadRequest {
        query: "-- get users\nSELECT * FROM users ORDER BY id".into(),
        cursor: None,
        timeout: None,
    };

    let response = source.read(request).await.unwrap();
    let rows = &response.rows;
    assert_eq!(rows.len(), 3, "Line-comment prefixed SELECT should work");
}

#[tokio::test]
async fn test_read_query_null_values() {
    let source = source(false);
    let request = ReadRequest {
        query: "SELECT title, body FROM posts WHERE title = 'My First Post'".into(),
        cursor: None,
        timeout: None,
    };

    let response = source.read(request).await.unwrap();
    let rows = &response.rows;
    assert_eq!(rows.len(), 1);
    assert!(rows[0].get("body").is_some(), "body column should be present");
}

async fn collect_all_paged(source: &SqliteSource) -> Vec<String> {
    let mut all = Vec::new();
    let mut cursor: Option<dbmcp_source::listing::Cursor> = None;
    loop {
        let request = ObjectsRequest {
            cursor,
            ..Default::default()
        };
        let response = source.objects(request).await.expect("list page");
        let page = response.objects.as_brief().expect("brief mode").to_vec();
        all.extend(page);
        match response.next_cursor {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }
    all
}

#[tokio::test]
async fn test_list_tables_pagination_traverses_pages() {
    let source_paged = source_with_page_size(2);
    let source_full = source(true);

    let collected = collect_all_paged(&source_paged).await;

    let single_page = source_full
        .objects(ObjectsRequest::default())
        .await
        .expect("single page");
    let single_page_vec = single_page.objects.as_brief().expect("brief mode").to_vec();

    assert_eq!(
        collected, single_page_vec,
        "paged traversal must yield identical results (and ordering) to a single full page"
    );
    let unique: std::collections::HashSet<&String> = collected.iter().collect();
    assert_eq!(unique.len(), collected.len(), "no duplicates across pages");
}

#[tokio::test]
async fn test_list_tables_respects_configured_page_size() {
    let source = source_with_page_size(2);
    let first = source.objects(ObjectsRequest::default()).await.expect("first page");
    assert_eq!(first.objects.len(), 2, "configured page_size=2 must cap page 1");
    assert!(
        first.next_cursor.is_some(),
        "page 1 must emit nextCursor when total > page_size"
    );
}

async fn collect_all_paged_read_query(source: &SqliteSource, query: &str) -> Vec<Value> {
    let mut all = Vec::new();
    let mut cursor: Option<dbmcp_source::listing::Cursor> = None;
    loop {
        let request = ReadRequest {
            query: query.into(),
            cursor,
            timeout: None,
        };
        let response = source.read(request).await.expect("read_query page");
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
    let source_paged = source_with_page_size(2);
    let source_full = source(true);
    let query = "SELECT id FROM users ORDER BY id";

    let collected = collect_all_paged_read_query(&source_paged, query).await;

    let single = source_full
        .read(ReadRequest {
            query: query.into(),
            cursor: None,
            timeout: None,
        })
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
    let source = source_with_page_size(2);
    let response = source
        .read(ReadRequest {
            query: "SELECT id FROM users WHERE id = -1".into(),
            cursor: None,
            timeout: None,
        })
        .await
        .unwrap();
    assert!(&response.rows.is_empty());
    assert!(response.next_cursor.is_none());
}

#[tokio::test]
async fn test_read_query_pagination_preserves_inner_limit() {
    let source = source_with_page_size(2);
    let response = source
        .read(ReadRequest {
            query: "SELECT id FROM users ORDER BY id LIMIT 1 OFFSET 1".into(),
            cursor: None,
            timeout: None,
        })
        .await
        .unwrap();
    let rows = &response.rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0]["id"].as_i64(),
        Some(2),
        "inner OFFSET 1 LIMIT 1 must return id=2"
    );
    assert!(response.next_cursor.is_none(), "inner 1-row result fits on one page");
}

#[tokio::test]
async fn test_read_query_pagination_survives_trailing_line_comment() {
    // The page window goes on a new line, or the trailing comment would swallow it.
    let source = source_with_page_size(2);
    let response = source
        .read(ReadRequest {
            query: "SELECT id FROM users ORDER BY id -- fetch users".into(),
            cursor: None,
            timeout: None,
        })
        .await
        .expect("trailing comment must not break the subquery wrap");
    let rows = &response.rows;
    assert_eq!(
        rows.len(),
        2,
        "page 1 should cap at page_size=2 even with trailing comment"
    );
    assert!(response.next_cursor.is_some());
}

#[tokio::test]
async fn test_read_query_pagination_strips_trailing_semicolon() {
    let source = source_with_page_size(2);
    let response = source
        .read(ReadRequest {
            query: "SELECT id FROM users WHERE id = 1;".into(),
            cursor: None,
            timeout: None,
        })
        .await
        .unwrap();
    let rows = &response.rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"].as_i64(), Some(1));
}

#[tokio::test]
async fn test_read_query_cursor_does_not_bypass_readonly() {
    use dbmcp_source::listing::Cursor;
    let source = source_with_page_size(2);
    let result = source
        .read(ReadRequest {
            query: "DELETE FROM users WHERE id = 1".into(),
            cursor: Some(Cursor { offset: 0 }),
            timeout: None,
        })
        .await;
    assert!(
        result.is_err(),
        "DELETE must fail read-only check even with a valid cursor"
    );
}

#[tokio::test]
async fn test_read_query_non_select_single_page_with_cursor_ignored() {
    use dbmcp_source::listing::Cursor;
    let source = source_with_page_size(2);

    let without_cursor = source
        .read(ReadRequest {
            query: "EXPLAIN SELECT 1".into(),
            cursor: None,
            timeout: None,
        })
        .await
        .expect("EXPLAIN without cursor should succeed");

    let with_cursor = source
        .read(ReadRequest {
            query: "EXPLAIN SELECT 1".into(),
            cursor: Some(Cursor { offset: 100 }),
            timeout: None,
        })
        .await
        .expect("EXPLAIN with cursor should succeed — cursor must be ignored");

    assert!(without_cursor.next_cursor.is_none());
    assert!(with_cursor.next_cursor.is_none());
    assert_eq!(
        without_cursor.rows, with_cursor.rows,
        "cursor must be silently ignored for non-SELECT statements"
    );
}

#[tokio::test]
async fn test_read_query_temporal_columns_preserved() {
    // SQLite stores these values as text (a space, not `T`, in the timestamp); the
    // server must not reformat them.
    let source = source(false);

    let response = source
        .read(ReadRequest {
            query: "SELECT date, time, timestamp FROM temporal WHERE id = 1".into(),
            cursor: None,
            timeout: None,
        })
        .await
        .expect("temporal SELECT should succeed");

    let arr = &response.rows;
    assert_eq!(arr.len(), 1, "temporal seeds exactly one row");
    assert_eq!(arr[0]["date"], "2026-04-20");
    assert_eq!(arr[0]["time"], "14:30:00");
    assert_eq!(arr[0]["timestamp"], "2026-04-20 14:30:00");
}

#[tokio::test]
async fn test_list_views_returns_seeded_views() {
    let source = source(true);
    let response = source
        .objects(ObjectsRequest {
            kind: ObjectKind::View,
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
    let source = source(true);
    let response = source
        .objects(ObjectsRequest {
            kind: ObjectKind::View,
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
async fn test_list_views_pagination_traverses_pages() {
    let source_paged = source_with_page_size(1);
    let source_full = source(true);

    let mut all = Vec::new();
    let mut cursor: Option<dbmcp_source::listing::Cursor> = None;
    loop {
        let response = source_paged
            .objects(ObjectsRequest {
                kind: ObjectKind::View,
                cursor,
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

    let single = source_full
        .objects(ObjectsRequest {
            kind: ObjectKind::View,
            ..Default::default()
        })
        .await
        .expect("single-page list_views");

    let single_names = single.objects.as_brief().expect("brief").to_vec();
    assert_eq!(all, single_names, "paginated traversal should equal single page");
}

#[tokio::test]
async fn test_list_triggers_returns_seeded_triggers() {
    let source = source(true);
    let response = source
        .objects(ObjectsRequest {
            kind: ObjectKind::Trigger,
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
async fn test_list_tables_search_filter_returns_only_matches() {
    let source = source(true);
    for search in ["post", "PoSt"] {
        let response = source
            .objects(ObjectsRequest {
                search: Some(search.into()),
                ..Default::default()
            })
            .await
            .expect("brief + search");
        let names = response.objects.as_brief().expect("brief").to_vec();
        assert_eq!(
            names,
            vec!["post_tags", "posts", "posts_fts"],
            "search {search:?} must match exactly these three tables"
        );
    }
}

#[tokio::test]
async fn test_list_tables_search_no_match_returns_empty() {
    let source = source(true);
    let response = source
        .objects(ObjectsRequest {
            search: Some("zzznosuch".into()),
            ..Default::default()
        })
        .await
        .expect("brief + search");
    assert!(response.objects.as_brief().expect("brief").is_empty());
    assert!(response.next_cursor.is_none());
}

#[tokio::test]
async fn test_list_tables_search_supports_like_wildcards() {
    let source = source(true);
    // `p_sts` matches `posts` (single-char `_`) but NOT `post_tags` (would need `p____tags`).
    let response = source
        .objects(ObjectsRequest {
            search: Some("p_sts".into()),
            ..Default::default()
        })
        .await
        .expect("brief + search");
    let names = response.objects.as_brief().expect("brief").to_vec();
    assert!(
        names.iter().any(|n| n == "posts"),
        "'_' wildcard should match 'posts': {names:?}"
    );
    assert!(
        !names.iter().any(|n| n == "post_tags"),
        "'_' wildcard should NOT match 'post_tags': {names:?}"
    );
}

#[tokio::test]
async fn test_list_tables_search_sql_meta_payloads_are_safe() {
    let source = source(true);
    let response = source
        .objects(ObjectsRequest {
            search: Some("'; DROP TABLE users; --".into()),
            ..Default::default()
        })
        .await
        .expect("bound payload must not error");
    assert!(response.objects.as_brief().expect("brief").is_empty());

    let follow_up = source
        .objects(ObjectsRequest::default())
        .await
        .expect("users still present");
    assert!(
        follow_up
            .objects
            .as_brief()
            .expect("brief")
            .iter()
            .any(|n| n == "users"),
        "users table must survive any bind-based SQL meta payload"
    );
}

#[tokio::test]
async fn test_list_tables_search_paginates_filtered_results() {
    let source = source_with_page_size(1);
    let mut collected = Vec::new();
    let mut cursor: Option<dbmcp_source::listing::Cursor> = None;
    loop {
        let response = source
            .objects(ObjectsRequest {
                cursor,
                search: Some("post".into()),
                ..Default::default()
            })
            .await
            .expect("paged brief + search");
        collected.extend(response.objects.as_brief().expect("brief").to_vec());
        match response.next_cursor {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }
    assert_eq!(
        collected,
        vec!["post_tags", "posts", "posts_fts"],
        "paginated filter must yield the full filtered set in order"
    );
}

async fn detailed_objects(source: &SqliteSource, search: &str) -> indexmap::IndexMap<String, Value> {
    let response = source
        .objects(ObjectsRequest {
            search: Some(search.into()),
            detail: Detail::Full,
            ..Default::default()
        })
        .await
        .expect("detailed + search");
    response.objects.as_detailed().expect("detailed mode").clone()
}

#[tokio::test]
async fn test_list_tables_detailed_returns_full_metadata_for_posts() {
    let source = source(true);
    let objects = detailed_objects(&source, "posts").await;
    let posts = objects.get("posts").expect("posts entry present");

    assert_eq!(posts["kind"], "TABLE");
    assert_eq!(posts["schema"], "main");
    assert!(posts["owner"].is_null(), "owner always null on SQLite");
    assert!(posts["comment"].is_null(), "comment always null on SQLite");

    let columns = posts["columns"].as_array().expect("columns array");
    assert_eq!(columns.len(), 5, "posts has 5 columns: {columns:?}");
    let id_col = columns.iter().find(|c| c["name"] == "id").expect("id column present");
    assert_eq!(id_col["ordinalPosition"], 1, "ordinalPosition is 1-based (cid + 1)");
    assert!(id_col["comment"].is_null(), "column comment always null on SQLite");

    let constraints = posts["constraints"].as_array().expect("constraints array");
    let types: Vec<&str> = constraints.iter().map(|c| c["type"].as_str().unwrap_or("")).collect();
    assert!(
        types.contains(&"PRIMARY KEY"),
        "PRIMARY KEY constraint expected: {types:?}"
    );
    assert!(
        types.contains(&"FOREIGN KEY"),
        "FOREIGN KEY constraint expected: {types:?}"
    );
    assert!(
        types.contains(&"UNIQUE"),
        "UNIQUE constraint expected from posts_user_title_uidx: {types:?}"
    );
    assert!(
        !types.contains(&"CHECK"),
        "CHECK constraints must never appear on SQLite: {types:?}"
    );

    let fk = constraints
        .iter()
        .find(|c| c["type"] == "FOREIGN KEY")
        .expect("FK present");
    assert_eq!(fk["referencedTable"], "users");
    assert_eq!(fk["referencedColumns"], serde_json::json!(["id"]));

    // `posts.id` is an `INTEGER PRIMARY KEY`, a rowid alias, so it has no autoindex row.
    let indexes = posts["indexes"].as_array().expect("indexes array");
    let names: Vec<&str> = indexes.iter().map(|i| i["name"].as_str().unwrap_or("")).collect();
    assert!(
        names.contains(&"posts_user_title_uidx"),
        "unique index present: {names:?}"
    );
    assert!(
        names.contains(&"posts_published_idx"),
        "secondary index present: {names:?}"
    );
    let unique_idx = indexes.iter().find(|i| i["name"] == "posts_user_title_uidx").unwrap();
    assert_eq!(unique_idx["unique"], true);
    let secondary_idx = indexes.iter().find(|i| i["name"] == "posts_published_idx").unwrap();
    assert_eq!(secondary_idx["unique"], false);
    assert_eq!(secondary_idx["primary"], false);
}

#[tokio::test]
async fn test_list_tables_detailed_distinguishes_virtual_tables() {
    let source = source(true);
    let objects = detailed_objects(&source, "fts").await;
    let fts = objects.get("posts_fts").expect("posts_fts entry present");
    assert_eq!(
        fts["kind"], "VIRTUAL_TABLE",
        "FTS5 virtual table must be tagged VIRTUAL_TABLE"
    );
    let columns = fts["columns"].as_array().expect("columns array");
    assert!(
        !columns.is_empty(),
        "virtual table columns must come from pragma_table_info"
    );
}

#[tokio::test]
async fn test_list_tables_detailed_handles_without_rowid_table() {
    let source = source(true);
    let objects = detailed_objects(&source, "lookup_codes").await;
    let lookup = objects.get("lookup_codes").expect("lookup_codes entry present");
    let columns = lookup["columns"].as_array().expect("columns array");
    let first = columns.first().expect("at least one column");
    assert_eq!(first["name"], "code");
    assert_eq!(first["ordinalPosition"], 1);
    let constraints = lookup["constraints"].as_array().expect("constraints array");
    let pk = constraints
        .iter()
        .find(|c| c["type"] == "PRIMARY KEY")
        .expect("PK present on WITHOUT ROWID table");
    assert_eq!(pk["columns"], serde_json::json!(["code"]));
}

#[tokio::test]
async fn test_list_tables_detailed_synthesises_autoindex_definition() {
    // A composite PRIMARY KEY gets a real `sqlite_autoindex_*` row, which has no SQL
    // text; an INTEGER PRIMARY KEY is the rowid and gets none.
    let source = source(true);
    let objects = detailed_objects(&source, "post_tags").await;
    let table = objects.get("post_tags").expect("post_tags entry present");
    let indexes = table["indexes"].as_array().expect("indexes array");
    let autoindex = indexes
        .iter()
        .find(|i| i["name"].as_str().is_some_and(|n| n.starts_with("sqlite_autoindex_")))
        .expect("composite-PK table must have a sqlite_autoindex_ entry");
    assert_eq!(autoindex["primary"], true, "PK autoindex must be primary");
    assert_eq!(autoindex["unique"], true, "PK autoindex must be unique");
    let definition = autoindex["definition"].as_str().expect("definition string");
    assert!(
        !definition.is_empty(),
        "autoindex definition must be synthesised, never null/empty"
    );
    let upper = definition.to_uppercase();
    assert!(
        upper.contains("CREATE") && upper.contains("INDEX"),
        "synthesised definition should look like a CREATE [UNIQUE] INDEX statement: {definition}"
    );
    assert!(
        definition.contains("post_id") && definition.contains("tag_id"),
        "synthesised autoindex definition must reference the composite PK columns: {definition}"
    );
}

#[tokio::test]
async fn test_list_tables_detailed_reports_trigger() {
    let source = source(true);
    let objects = detailed_objects(&source, "posts").await;
    let posts = objects.get("posts").expect("posts entry present");
    let triggers = posts["triggers"].as_array().expect("triggers array");
    let trigger = triggers
        .iter()
        .find(|t| t["name"] == "posts_before_update")
        .expect("seeded posts_before_update trigger must surface");
    assert!(
        trigger["definition"]
            .as_str()
            .unwrap_or("")
            .to_uppercase()
            .contains("CREATE TRIGGER"),
        "trigger definition should be the raw CREATE TRIGGER text"
    );
    assert_eq!(trigger["enabled"], true, "SQLite triggers always report enabled: true");
}

#[tokio::test]
async fn test_list_tables_detailed_paginates() {
    let source = source_with_page_size(1);
    let mut collected = Vec::new();
    let mut cursor: Option<dbmcp_source::listing::Cursor> = None;
    loop {
        let response = source
            .objects(ObjectsRequest {
                cursor,
                search: Some("post".into()),
                detail: Detail::Full,
                ..Default::default()
            })
            .await
            .expect("paged detailed");
        let page = response.objects.as_detailed().expect("detailed");
        assert!(page.len() <= 1, "page_size=1 caps to 1 per page");
        collected.extend(page.keys().cloned());
        match response.next_cursor {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }
    assert_eq!(
        collected,
        vec!["post_tags", "posts", "posts_fts"],
        "detailed pagination must yield filtered sequence"
    );
}

#[tokio::test]
async fn test_list_tables_detailed_with_search_only_fetches_filtered_subset() {
    let source = source(true);
    let objects = detailed_objects(&source, "post").await;
    let names: Vec<_> = objects.keys().cloned().collect();
    assert_eq!(
        names,
        vec!["post_tags", "posts", "posts_fts"],
        "detailed + search must yield only matching tables"
    );
}

#[tokio::test]
async fn test_list_tables_detailed_values_have_no_redundant_name_field() {
    let source = source(true);
    let objects = detailed_objects(&source, "post").await;
    assert!(!objects.is_empty(), "fixture must yield at least one match for 'post'");
    for (key, value) in &objects {
        assert!(value.is_object(), "value for {key} must be a JSON object: {value}");
        assert!(
            value.get("name").is_none(),
            "FR-002 violated: value for {key} still carries 'name': {value}"
        );
    }
}

#[tokio::test]
async fn test_list_tables_detailed_key_order_matches_brief_order() {
    let source = source(true);
    let brief = source
        .objects(ObjectsRequest {
            search: Some("post".into()),
            ..Default::default()
        })
        .await
        .expect("brief + search");
    let detailed = detailed_objects(&source, "post").await;
    let brief_names: Vec<String> = brief.objects.as_brief().expect("brief mode").to_vec();
    let detailed_keys: Vec<String> = detailed.keys().cloned().collect();
    assert_eq!(
        brief_names, detailed_keys,
        "detailed key order must match brief string order — FR-010"
    );
}

// ----- Triggers: search and detailed mode -----

const AUDIT_TRIGGERS: &[&str] = &[
    "posts_audit_after_insert",
    "users_audit_after_delete",
    "users_audit_after_insert",
    "users_audit_after_update",
];

#[tokio::test]
async fn test_list_triggers_search_filter_returns_only_matches() {
    let source = source(true);
    let response = source
        .objects(ObjectsRequest {
            kind: ObjectKind::Trigger,
            search: Some("audit".into()),
            ..Default::default()
        })
        .await
        .expect("brief + search");
    let names = response.objects.as_brief().expect("brief mode").to_vec();
    let expected: Vec<String> = AUDIT_TRIGGERS.iter().map(|s| (*s).to_string()).collect();
    assert_eq!(
        names, expected,
        "search 'audit' must match exactly the four *_audit_* triggers, alphabetically"
    );
}

#[tokio::test]
async fn test_list_triggers_search_is_case_insensitive() {
    let source = source(true);
    let lower = source
        .objects(ObjectsRequest {
            kind: ObjectKind::Trigger,
            search: Some("audit".into()),
            ..Default::default()
        })
        .await
        .expect("lower");
    let upper = source
        .objects(ObjectsRequest {
            kind: ObjectKind::Trigger,
            search: Some("AUDIT".into()),
            ..Default::default()
        })
        .await
        .expect("upper");
    assert_eq!(
        lower.objects.as_brief().expect("brief"),
        upper.objects.as_brief().expect("brief"),
        "case-insensitive (SQLite `LIKE` is ASCII-case-insensitive by default)"
    );
}

#[tokio::test]
async fn test_list_triggers_search_no_match_returns_empty() {
    let source = source(true);
    let response = source
        .objects(ObjectsRequest {
            kind: ObjectKind::Trigger,
            search: Some("nonexistent_xyz".into()),
            ..Default::default()
        })
        .await
        .expect("brief + search");
    assert!(response.objects.as_brief().expect("brief").is_empty());
    assert!(response.next_cursor.is_none());
}

#[tokio::test]
async fn test_list_triggers_search_supports_wildcard_semantics() {
    let source = source(true);
    // The search is already wrapped in `%…%`, and its own `%` stays a wildcard.
    let bare = source
        .objects(ObjectsRequest {
            kind: ObjectKind::Trigger,
            search: Some("audit".into()),
            ..Default::default()
        })
        .await
        .expect("bare");
    let wildcards = source
        .objects(ObjectsRequest {
            kind: ObjectKind::Trigger,
            search: Some("%audit%".into()),
            ..Default::default()
        })
        .await
        .expect("wildcards");
    assert_eq!(
        bare.objects.as_brief().expect("brief"),
        wildcards.objects.as_brief().expect("brief"),
        "%/_ retain LIKE wildcard semantics consistent with listTables"
    );
}

#[tokio::test]
async fn test_list_triggers_search_sql_meta_payloads_are_safe() {
    let source = source(true);
    for payload in ["'", ";", "--", "\"", "/* */", "'; DROP TABLE users; --"] {
        let response = source
            .objects(ObjectsRequest {
                kind: ObjectKind::Trigger,
                search: Some(payload.into()),
                ..Default::default()
            })
            .await
            .unwrap_or_else(|e| panic!("payload {payload:?} must not error: {e:?}"));
        let _ = response.objects.as_brief().expect("brief").to_vec();
    }
    let follow_up = source
        .objects(ObjectsRequest::default())
        .await
        .expect("users table check");
    assert!(
        follow_up
            .objects
            .as_brief()
            .expect("brief")
            .iter()
            .any(|n| n == "users"),
        "users table must survive every adversarial search payload"
    );
}

#[tokio::test]
async fn test_list_triggers_search_paginates_filtered_results() {
    let source = source_with_page_size(2);
    let mut collected: Vec<String> = Vec::new();
    let mut cursor: Option<dbmcp_source::listing::Cursor> = None;
    loop {
        let response = source
            .objects(ObjectsRequest {
                kind: ObjectKind::Trigger,
                cursor,
                search: Some("audit".into()),
                ..Default::default()
            })
            .await
            .expect("paged brief + search");
        let page = response.objects.as_brief().expect("brief").to_vec();
        assert!(page.len() <= 2, "page exceeds page_size=2: {page:?}");
        collected.extend(page);
        match response.next_cursor {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }
    let expected: Vec<String> = AUDIT_TRIGGERS.iter().map(|s| (*s).to_string()).collect();
    assert_eq!(
        collected, expected,
        "paginated audit-filter must yield the full set in alphabetical order"
    );
}

async fn detailed_trigger_objects(source: &SqliteSource, search: &str) -> indexmap::IndexMap<String, Value> {
    let response = source
        .objects(ObjectsRequest {
            kind: ObjectKind::Trigger,
            search: Some(search.into()),
            detail: Detail::Full,
            ..Default::default()
        })
        .await
        .expect("detailed + search");
    response.objects.as_detailed().expect("detailed mode").clone()
}

#[tokio::test]
async fn test_list_triggers_detailed_returns_keyed_object_with_three_fields() {
    let source = source(true);
    let objects = detailed_trigger_objects(&source, "users_audit_after_insert").await;
    assert_eq!(objects.len(), 1, "exactly one match for the exact name");
    let entry = objects
        .get("users_audit_after_insert")
        .expect("entry keyed by trigger name");
    let obj = entry.as_object().expect("entry is an object");
    let keys: Vec<&str> = obj.keys().map(String::as_str).collect();
    assert_eq!(keys.len(), 3, "detailed entry has exactly three fields, got {keys:?}");
    assert_eq!(entry["schema"], "main", "schema literal");
    assert_eq!(entry["table"], "users", "table = tbl_name");
    let definition = entry["definition"].as_str().expect("definition is a string");
    assert!(
        definition.starts_with("CREATE TRIGGER"),
        "definition must start with the original CREATE TRIGGER text: {definition:?}"
    );
    assert!(
        definition.contains("AFTER INSERT ON users"),
        "definition must reflect the seeded body: {definition:?}"
    );
}

#[tokio::test]
async fn test_list_triggers_detailed_omits_unrelated_keys() {
    let source = source(true);
    let objects = detailed_trigger_objects(&source, "audit").await;
    assert!(!objects.is_empty(), "audit search must match");
    for (name, entry) in &objects {
        let obj = entry.as_object().expect("entry object");
        for forbidden in [
            "timing",
            "events",
            "activationLevel",
            "status",
            "functionName",
            "sqlMode",
            "characterSetClient",
            "collationConnection",
            "databaseCollation",
            "created",
            "name",
        ] {
            assert!(
                !obj.contains_key(forbidden),
                "trigger {name:?} must not carry forbidden field {forbidden:?} (per Clarification Q1 / FR-005)"
            );
        }
    }
}

#[tokio::test]
async fn test_list_triggers_detailed_instead_of_view_carries_view_name_in_table() {
    let source = source(true);
    let objects = detailed_trigger_objects(&source, "published_posts_instead_of_delete").await;
    let entry = objects
        .get("published_posts_instead_of_delete")
        .expect("INSTEAD OF trigger entry");
    assert_eq!(
        entry["table"], "published_posts",
        "INSTEAD OF triggers attach to a view; `table` reports the view name"
    );
    let definition = entry["definition"].as_str().expect("definition string");
    assert!(
        definition.contains("INSTEAD OF DELETE ON published_posts"),
        "definition must reflect the INSTEAD OF clause: {definition:?}"
    );
}

#[tokio::test]
async fn test_list_triggers_detailed_definition_round_trips_multiline_body() {
    let source = source(true);
    let objects = detailed_trigger_objects(&source, "users_audit_after_insert").await;
    let entry = objects
        .get("users_audit_after_insert")
        .expect("multi-statement trigger entry");
    let definition = entry["definition"].as_str().expect("definition string");
    assert!(
        definition.contains("a note\nspans two lines"),
        "definition must preserve the seeded literal newline + quote characters byte-for-byte: {definition:?}"
    );
}

#[tokio::test]
async fn test_list_triggers_detailed_search_narrows_payload() {
    let source = source(true);
    let objects = detailed_trigger_objects(&source, "audit").await;
    for name in objects.keys() {
        assert!(
            name.contains("audit"),
            "search 'audit' + detailed must not surface unrelated triggers: got {name:?}"
        );
    }
    assert!(
        !objects.contains_key("users_before_insert"),
        "non-audit triggers must not appear in detailed audit-filtered response"
    );
    assert!(
        !objects.contains_key("posts_before_update"),
        "non-audit triggers must not appear in detailed audit-filtered response"
    );
}

#[tokio::test]
async fn test_list_triggers_detailed_paginates() {
    let source = source_with_page_size(2);
    let mut collected: Vec<String> = Vec::new();
    let mut cursor: Option<dbmcp_source::listing::Cursor> = None;
    loop {
        let response = source
            .objects(ObjectsRequest {
                kind: ObjectKind::Trigger,
                cursor,
                search: Some("audit".into()),
                detail: Detail::Full,
            })
            .await
            .expect("paged detailed + search");
        let page = response.objects.as_detailed().expect("detailed mode");
        assert!(page.len() <= 2, "page exceeds page_size=2: {page:?}");
        collected.extend(page.keys().cloned());
        match response.next_cursor {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }
    let expected: Vec<String> = AUDIT_TRIGGERS.iter().map(|s| (*s).to_string()).collect();
    assert_eq!(
        collected, expected,
        "paginated detailed audit-filter must yield the full set in alphabetical order"
    );
}

#[tokio::test]
async fn test_list_triggers_detailed_omits_null_sql_rows_brief_lists_them() {
    let source = source(false);

    // Only `writable_schema` can add a trigger row without SQL text.
    source
        .write(WriteRequest {
            query: "PRAGMA writable_schema = ON".into(),
        })
        .await
        .expect("writable_schema on");
    source
        .write(WriteRequest {
            query: "INSERT INTO sqlite_schema (type, name, tbl_name, rootpage, sql) \
                    VALUES ('trigger', 'orphan_trigger', 'users', 0, NULL)"
                .into(),
        })
        .await
        .expect("synthetic NULL-sql row");
    source
        .write(WriteRequest {
            query: "PRAGMA writable_schema = OFF".into(),
        })
        .await
        .expect("writable_schema off");

    let brief = source
        .objects(ObjectsRequest {
            kind: ObjectKind::Trigger,
            search: Some("orphan".into()),
            ..Default::default()
        })
        .await
        .expect("brief search");
    let names = brief.objects.as_brief().expect("brief").to_vec();
    assert_eq!(
        names,
        vec!["orphan_trigger"],
        "brief mode lists NULL-sql triggers by name"
    );

    let detailed = source
        .objects(ObjectsRequest {
            kind: ObjectKind::Trigger,
            search: Some("orphan".into()),
            detail: Detail::Full,
            ..Default::default()
        })
        .await
        .expect("detailed search");
    let keyed = detailed.objects.as_detailed().expect("detailed");
    assert!(
        keyed.is_empty(),
        "detailed mode silently omits NULL-sql triggers (FR-018 / Clarification Q2): {keyed:?}"
    );

    source
        .write(WriteRequest {
            query: "PRAGMA writable_schema = ON".into(),
        })
        .await
        .expect("writable_schema on");
    source
        .write(WriteRequest {
            query: "DELETE FROM sqlite_schema WHERE name = 'orphan_trigger'".into(),
        })
        .await
        .expect("cleanup synthetic row");
    source
        .write(WriteRequest {
            query: "PRAGMA writable_schema = OFF".into(),
        })
        .await
        .expect("writable_schema off");
}

fn replace_privacy(on: bool) -> Option<privacy::Config> {
    on.then(|| privacy::Config {
        operator: privacy::Operator::Replace,
        ..privacy::Config::default()
    })
}

fn source_with_redaction(redact_privacy: bool) -> SqliteSource {
    new_source(
        &base_db_config(false),
        built_privacy(replace_privacy(redact_privacy).as_ref()),
    )
}

/// HMAC key for the `hash` operator, at the 32-byte minimum.
const PRIVACY_TEST_KEY: &str = "0123456789abcdef0123456789abcdef";

fn source_with_operator(operator: privacy::Operator) -> SqliteSource {
    new_source(
        &base_db_config(false),
        built_privacy(Some(&privacy::Config {
            operator,
            key: (operator == privacy::Operator::Hash).then(|| PRIVACY_TEST_KEY.into()),
            ..privacy::Config::default()
        })),
    )
}

#[tokio::test]
async fn read_query_redacts_email_when_enabled() {
    let source = source_with_redaction(true);
    let select = ReadRequest {
        query: "SELECT 'ping me at jane.doe@example.com' AS msg".into(),
        cursor: None,
        timeout: None,
    };
    let rows = source.read(select).await.unwrap();
    assert_eq!(rows.rows.len(), 1);
    assert_eq!(rows.rows[0]["msg"], "ping me at <EMAIL_ADDRESS>");
}

#[tokio::test]
async fn read_query_unchanged_when_disabled() {
    let source = source_with_redaction(false);
    let select = ReadRequest {
        query: "SELECT 'ping me at jane.doe@example.com' AS msg".into(),
        cursor: None,
        timeout: None,
    };
    let rows = source.read(select).await.unwrap();
    assert_eq!(rows.rows[0]["msg"], "ping me at jane.doe@example.com");
}

#[tokio::test]
async fn read_query_does_not_redact_non_string_values() {
    let source = source_with_redaction(true);
    let select = ReadRequest {
        query: "SELECT 42 AS n, 1 AS flag, NULL AS missing".into(),
        cursor: None,
        timeout: None,
    };
    let rows = source.read(select).await.unwrap();
    assert_eq!(rows.rows[0]["n"], 42);
    assert_eq!(rows.rows[0]["flag"], 1);
    assert!(rows.rows[0]["missing"].is_null());
}

#[tokio::test]
async fn read_query_does_not_redact_column_names() {
    let source = source_with_redaction(true);
    let select = ReadRequest {
        query: "SELECT 1 AS \"user@example.com\"".into(),
        cursor: None,
        timeout: None,
    };
    let rows = source.read(select).await.unwrap();
    let obj = rows.rows[0].as_object().expect("row object");
    assert!(
        obj.contains_key("user@example.com"),
        "column name preserved verbatim: {obj:?}"
    );
}

#[tokio::test]
async fn write_query_redacts_when_enabled() {
    let source = source_with_redaction(true);
    let insert = WriteRequest {
        query: "INSERT INTO users (name, email) VALUES ('PIIWrite', 'piiwrite@example.com')".into(),
    };
    source.write(insert).await.unwrap();

    let select = ReadRequest {
        query: "SELECT email FROM users WHERE name = 'PIIWrite'".into(),
        cursor: None,
        timeout: None,
    };
    let rows = source.read(select).await.unwrap();
    assert_eq!(rows.rows[0]["email"], "<EMAIL_ADDRESS>");

    let cleanup = WriteRequest {
        query: "DELETE FROM users WHERE name = 'PIIWrite'".into(),
    };
    source_with_redaction(false).write(cleanup).await.unwrap();
}

#[tokio::test]
async fn read_query_applies_each_operator() {
    const EMAIL: &str = "jane.doe@example.com";
    for (operator, expected) in [
        (privacy::Operator::Mask, "*".repeat(EMAIL.len())),
        (privacy::Operator::Redact, String::new()),
        (privacy::Operator::Hash, "<EMAIL_ADDRESS_4e1f0dd69c51e84c>".into()),
    ] {
        let source = source_with_operator(operator);
        let rows = source
            .read(ReadRequest {
                query: format!("SELECT '{EMAIL}' AS a, '{EMAIL}' AS b"),
                cursor: None,
                timeout: None,
            })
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
async fn hash_operator_error_token_matches_row_token() {
    use dbmcp_source::Source;

    let source = source_with_operator(privacy::Operator::Hash);
    let select = ReadRequest {
        query: "SELECT * FROM \"jane.doe@example.com\"".into(),
        cursor: None,
        timeout: None,
    };
    let error = source.read(select).await.expect_err("table does not exist");
    let message = source.redact(&error.to_string()).await;
    assert!(!message.contains("jane.doe@example.com"), "email leaked: {message}");
    assert!(message.contains("<EMAIL_ADDRESS_4e1f0dd69c51e84c>"), "got: {message}");
}

/// Returns a `dbmcp` command pointed at the `SQLite` fixture through env vars.
fn sqlite_command() -> tokio::process::Command {
    let mut command = probe::dbmcp();
    command
        .env("DBMCP_DB_BACKEND", "sqlite")
        .env("DBMCP_DB_NAME", std::env::var("DB_PATH").expect("DB_PATH must be set"));
    command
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
    let mut command = sqlite_command();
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
    for value in ["disabled", "no"] {
        let mut command = sqlite_command();
        command.env("DBMCP_DB_READONLY", value);
        let output = run_to_exit(command).await;
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(1),
            "DBMCP_DB_READONLY={value:?} must fail startup"
        );
        assert!(
            stderr.contains("DBMCP_DB_READONLY: database.readonly: expected boolean"),
            "{stderr}"
        );
    }
}

#[tokio::test]
async fn test_config_file_and_env_file_set_settings() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = std::env::var("DB_PATH").expect("DB_PATH must be set");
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

    let mut command = probe::dbmcp();
    command.arg("--env-file").arg(&env_file);
    assert!(
        exposes_write_query_with(command).await,
        "the env file must name the config file and feed its ${{}} values"
    );

    let mut command = probe::dbmcp();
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
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = Path::new(&std::env::var("DB_PATH").expect("DB_PATH must be set"))
        .canonicalize()
        .expect("fixture database exists");
    let local_dir = dir.path().join("local");
    std::fs::create_dir(&local_dir).expect("create local dir");
    std::fs::copy(&db_path, local_dir.join("copy.db")).expect("copy fixture database");
    let base = dir.path().join("base.yaml");
    std::fs::write(
        &base,
        "database:\n  backend: sqlite\n  name: missing.db\n  readonly: false\n",
    )
    .expect("write base config");
    let local = local_dir.join("local.yaml");
    std::fs::write(&local, "database:\n  name: copy.db\n").expect("write local config");

    let mut command = probe::dbmcp();
    // Inherited DBMCP_* values would beat the config files under test.
    for (name, _) in std::env::vars().filter(|(name, _)| name.starts_with("DBMCP_")) {
        command.env_remove(name);
    }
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
    let mut command = sqlite_command();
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
    let mut command = sqlite_command();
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
    assert_eq!(failed_exit_reasons(sqlite_command()).await, ["transport"]);
}

#[tokio::test]
async fn log_mode_counts_a_failed_model_load_as_privacy() {
    let model = tempfile::tempdir().expect("tempdir");
    let mut command = sqlite_command();
    command.env("DBMCP_PRIVACY_MODEL", model.path());
    assert_eq!(failed_exit_reasons(command).await, ["privacy"]);
}

#[tokio::test]
async fn log_mode_counts_a_taken_port_as_bind() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = taken.local_addr().expect("local addr").port();
    let mut command = sqlite_command();
    command
        .env("DBMCP_TRANSPORT", "http")
        .env("DBMCP_HTTP_HOST", "127.0.0.1")
        .env("DBMCP_HTTP_PORT", port.to_string());
    assert_eq!(failed_exit_reasons(command).await, ["bind"]);
}

#[tokio::test]
async fn log_mode_records_durations_and_rounded_output_sizes() {
    let mut command = sqlite_command();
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
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("dbmcp.yaml");
    std::fs::write(
        &config,
        "privacy:\n  rules:\n    email:\n      columns: [users.email]\n      entity: EMAIL_ADDRESS\n",
    )
    .expect("write config");
    let mut command = sqlite_command();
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
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("dbmcp.yaml");
    std::fs::write(
        &config,
        "privacy:\n  rules:\n    email:\n      columns: [users.email]\n      entity: EMAIL_ADDRESS\n",
    )
    .expect("write config");
    let mut command = sqlite_command();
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
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("dbmcp.yaml");
    std::fs::write(&config, "database:\n  readonly: true\n").expect("write config");
    let mut command = sqlite_command();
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
    let dir = tempfile::tempdir().expect("tempdir");
    let ca = dir.path().join("ca.pem");
    std::fs::write(&ca, "not a certificate").expect("write ca");
    let mut command = sqlite_command();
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
    probe::assert_ready(sqlite_command()).await;
}

#[tokio::test]
async fn http_readyz_fails_when_database_missing() {
    let mut command = sqlite_command();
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
    let mut session = StdioSession::start(sqlite_command()).await;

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
    let mut command = sqlite_command();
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
    let mut command = sqlite_command();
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
    let mut command = sqlite_command();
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
    let mut command = sqlite_command();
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
async fn repeated_sigint_during_shutdown_exits_at_once() {
    repeated_signal_exits_at_once(libc::SIGINT).await;
}

#[cfg(unix)]
#[tokio::test]
async fn repeated_sigterm_during_shutdown_exits_at_once() {
    repeated_signal_exits_at_once(libc::SIGTERM).await;
}

/// Sends `signal` twice during the HTTP drain and checks the second exits at once.
#[cfg(unix)]
async fn repeated_signal_exits_at_once(signal: libc::c_int) {
    let mut command = sqlite_command();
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
    let mut command = sqlite_command();
    command.env("DBMCP_TELEMETRY_MODE", "off");
    let mut server = probe::HttpServer::spawn(command).await;
    let _stalled = server.stall().await;

    send_signal(server.child(), libc::SIGTERM);
    let status = exits(server.child()).await;

    assert_eq!(status.code(), Some(0), "dbmcp exit status {status}");
}

#[tokio::test]
async fn test_write_query_reports_rows_affected_and_insert_id() {
    let source = source(false);

    let insert = source
        .write(WriteRequest {
            query: "INSERT INTO users (name, email) VALUES ('Counter', 'counter1@test.com')".into(),
        })
        .await
        .unwrap();
    assert!(insert.rows.is_empty());
    assert_eq!(insert.rows_affected, 1);
    let id = source
        .read(ReadRequest {
            query: "SELECT id FROM users WHERE email = 'counter1@test.com'".into(),
            cursor: None,
            timeout: None,
        })
        .await
        .unwrap()
        .rows[0]["id"]
        .as_u64();
    assert_eq!(insert.last_insert_id, id);

    // SQLite keeps the change count and rowid per connection; they must not leak
    // into later statements that set neither.
    let create = source
        .write(WriteRequest {
            query: "CREATE TABLE counter_ddl (id INTEGER PRIMARY KEY)".into(),
        })
        .await
        .unwrap();
    assert_eq!(create.rows_affected, 0);
    assert_eq!(create.last_insert_id, None);
    source
        .write(WriteRequest {
            query: "DROP TABLE counter_ddl".into(),
        })
        .await
        .unwrap();

    let update = source
        .write(WriteRequest {
            query: "UPDATE users SET name = 'Counted' WHERE email = 'counter1@test.com' RETURNING id".into(),
        })
        .await
        .unwrap();
    assert_eq!(update.rows.len(), 1);
    assert_eq!(update.rows_affected, 1);
    assert_eq!(update.last_insert_id, None);

    let delete = source
        .write(WriteRequest {
            query: "DELETE FROM users WHERE email = 'counter1@test.com'".into(),
        })
        .await
        .unwrap();
    assert_eq!(delete.rows_affected, 1);
    assert_eq!(delete.last_insert_id, None);
}

fn source_with_caps(max_cell_chars: usize, max_response_chars: usize, redact_privacy: bool) -> SqliteSource {
    new_source(
        &database::Config {
            max_cell_chars,
            max_response_chars,
            ..base_db_config(false)
        },
        built_privacy(replace_privacy(redact_privacy).as_ref()),
    )
}

#[tokio::test]
async fn read_query_cuts_long_cells_and_reports_truncation() {
    let source = source_with_caps(4, 0, false);
    let response = source
        .read(ReadRequest {
            query: "SELECT 'abcdefghij' AS s".into(),
            cursor: None,
            timeout: None,
        })
        .await
        .expect("read_query");
    assert_eq!(response.rows[0]["s"], "abcd…[truncated, 10 chars total]");
    assert!(response.truncation.truncated);
    assert_eq!(response.truncation.hint, Some(dbmcp_source::truncate::HINT));
}

#[tokio::test]
async fn read_query_response_cap_defers_dropped_rows_to_the_next_page() {
    // `{"id":N}` is 8 chars, so a 12-char budget fits one row per page.
    let source = source_with_caps(0, 12, false);
    let query = "SELECT id FROM users ORDER BY id";

    let first = source
        .read(ReadRequest {
            query: query.into(),
            cursor: None,
            timeout: None,
        })
        .await
        .expect("read_query");
    assert_eq!(first.rows.len(), 1);
    assert!(first.truncation.truncated);
    assert!(first.next_cursor.is_some());

    let collected = collect_all_paged_read_query(&source, query).await;
    let ids: Vec<i64> = collected.iter().map(|row| row["id"].as_i64().expect("id")).collect();
    assert_eq!(ids, vec![1, 2, 3], "capped pages must not lose rows");
}

#[tokio::test]
async fn read_query_response_cap_counts_unpaged_rows_it_drops() {
    // A non-`SELECT` cannot resume, so dropped rows are counted instead.
    let source = source_with_caps(0, 12, false);
    let response = source
        .read(ReadRequest {
            query: "EXPLAIN SELECT * FROM users".into(),
            cursor: None,
            timeout: None,
        })
        .await
        .expect("read_query");
    assert_eq!(response.rows.len(), 1);
    assert!(response.truncation.truncated);
    assert!(response.next_cursor.is_none());
    assert!(response.truncation.rows_omitted.is_some_and(|omitted| omitted > 0));
}

#[tokio::test]
async fn write_query_response_cap_counts_returned_rows_it_drops() {
    let source = source_with_caps(0, 12, false);
    let response = source
        .write(WriteRequest {
            query: "UPDATE users SET name = name WHERE id IN (1, 2, 3) RETURNING id".into(),
        })
        .await
        .expect("write_query");
    assert_eq!(response.rows.len(), 1);
    assert_eq!(response.rows_affected, 3);
    assert!(response.truncation.truncated);
    assert_eq!(response.truncation.rows_omitted, Some(2));
}

#[tokio::test]
async fn read_query_redacts_before_cutting() {
    let source = source_with_caps(14, 0, true);
    let response = source
        .read(ReadRequest {
            query: "SELECT 'contact jane.doe@example.com now' AS msg".into(),
            cursor: None,
            timeout: None,
        })
        .await
        .expect("read_query");
    let msg = response.rows[0]["msg"].as_str().expect("msg is text");
    assert_eq!(msg, "contact <EMAIL…[truncated, 27 chars total]");
}

#[tokio::test]
async fn read_query_default_caps_leave_small_results_unchanged() {
    let source = source(true);
    let response = source
        .read(ReadRequest {
            query: "SELECT 'abc' AS s".into(),
            cursor: None,
            timeout: None,
        })
        .await
        .expect("read_query");
    assert_eq!(response.rows[0]["s"], "abc");
    assert!(!response.truncation.truncated);
    assert!(response.truncation.hint.is_none());
}

/// Collected ids of `query` paged two rows at a time.
async fn collect_paged_ids(query: &str) -> Vec<i64> {
    let source = source_with_page_size(2);
    collect_all_paged_read_query(&source, query)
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
    // A subquery limit is a `Skip` shape.
    let ids = collect_paged_ids("SELECT id FROM users ORDER BY id DESC LIMIT (SELECT 100)").await;
    assert_eq!(ids, vec![3, 2, 1]);
}

/// Pages through `query`, whose two output columns are both named `id`.
async fn assert_duplicate_names_page(query: &str) {
    let source = source_with_page_size(2);
    let rows = collect_all_paged_read_query(&source, query).await;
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
    assert_duplicate_names_page("SELECT id, name AS id FROM users ORDER BY users.id LIMIT (SELECT 100)").await;
}

/// Five rows that fail at the fourth. `abs(i64::MIN)` overflows at `n = 4`.
const LATE_ERROR: &str = "WITH RECURSIVE c(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM c WHERE n < 5) SELECT n, CASE WHEN n = 4 THEN abs(-9223372036854775807 - 1) ELSE n END AS v FROM c";

#[tokio::test]
async fn test_read_query_pagination_late_error_fails_skipped_page() {
    let source = source_with_page_size(2);
    let result = source
        .read(ReadRequest {
            query: format!("{LATE_ERROR} LIMIT (SELECT 100)"),
            cursor: None,
            timeout: None,
        })
        .await;
    assert!(result.is_err(), "a skipped page reads the whole result: {result:?}");
}

#[tokio::test]
async fn test_read_query_pagination_late_error_spares_merged_first_page() {
    let source = source_with_page_size(2);
    let response = source
        .read(ReadRequest {
            query: format!("{LATE_ERROR} LIMIT 100"),
            cursor: None,
            timeout: None,
        })
        .await
        .expect("a merged first page stops before the failing row");
    assert_eq!(response.rows.len(), 2);
    assert!(response.next_cursor.is_some());
}

// Column rules (`privacy.rules`)

fn column_rule(
    table: &str,
    column: &str,
    entity: &'static str,
    operator: privacy::Operator,
) -> dbmcp_types::privacy::ColumnRule {
    dbmcp_types::privacy::ColumnRule {
        name: format!("{table}_{column}"),
        item: 0,
        key: ["main", "main", table, column].map(Segment::exact),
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

/// A source whose rules hash e-mails (`users`, `orders`, the `policy_hashed*`
/// tables, the `policy_cascade_*` children's `k`), mask phones, redact SSNs and
/// the `policy_ruled_id*` ids, and replace card numbers.
fn source_with_rules(page_size: u16) -> SqliteSource {
    new_source(
        &database::Config {
            page_size,
            ..base_db_config(false)
        },
        built_privacy(Some(&privacy::Config {
            key: Some(PRIVACY_TEST_KEY.into()),
            rules: privacy::Rules::new(vec![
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
                column_rule("policy_cascade_child", "k", "EMAIL_ADDRESS", privacy::Operator::Hash),
                column_rule("policy_cascade_default", "k", "EMAIL_ADDRESS", privacy::Operator::Hash),
                column_rule(
                    "policy_hashed_trigger",
                    "email",
                    "EMAIL_ADDRESS",
                    privacy::Operator::Hash,
                ),
                column_rule("policy_json", "doc", "EMAIL_ADDRESS", privacy::Operator::Hash),
                column_rule("policy_masked", "phone", "PHONE_NUMBER", privacy::Operator::Mask),
                column_rule("policy_masked", "note", "PHONE_NUMBER", privacy::Operator::Mask),
                column_rule("policy_masked_copy", "phone", "PHONE_NUMBER", privacy::Operator::Mask),
                column_rule("policy_ruled_id", "id", "US_SSN", privacy::Operator::Redact),
                column_rule("policy_ruled_id_copy", "id", "US_SSN", privacy::Operator::Redact),
            ]),
            ..privacy::Config::default()
        })),
    )
}

async fn ruled_read(source: &SqliteSource, query: &str) -> Result<Vec<Value>, ToolError> {
    source
        .read(ReadRequest {
            query: query.into(),
            cursor: None,
            timeout: None,
        })
        .await
        .map(|response| response.rows)
}

async fn ruled_refusal(source: &SqliteSource, query: &str) -> String {
    ruled_read(source, query).await.expect_err(query).to_string()
}

#[tokio::test]
async fn column_rules_refuse_pragma_reads() {
    let source = source_with_rules(100);
    for query in ["PRAGMA table_info(users)", "PRAGMA user_version"] {
        let refusal = ruled_refusal(&source, query).await;
        assert!(
            refusal.contains("column policy: statement could not be analyzed"),
            "{query}: {refusal}"
        );
    }
}

fn is_email_token(value: &Value) -> bool {
    value.as_str().is_some_and(|v| v.starts_with("<EMAIL_ADDRESS_"))
}

#[tokio::test]
async fn column_rules_rewrite_each_operator_whole() {
    let source = source_with_rules(100);
    let rows = ruled_read(
        &source,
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
async fn column_rules_apply_to_star_and_keep_nulls() {
    let source = source_with_rules(100);
    let rows = ruled_read(&source, "SELECT * FROM users WHERE id = 2")
        .await
        .expect("read");
    assert!(is_email_token(&rows[0]["email"]), "{}", rows[0]);
    assert_eq!(rows[0]["ssn"], Value::Null);
}

#[tokio::test]
async fn column_rules_follow_star_order_over_using_and_natural_joins() {
    // SQLite keeps the left columns in place, so the key is not first here;
    // a parenthesized join that is not first reads as a subquery, keys first.
    let source = source_with_rules(100);
    let users = "(SELECT name, credit_card, id FROM users WHERE id = 1) u";
    let orders = "(SELECT id, user_id FROM orders WHERE id = 1) o";
    let flat = || {
        vec![
            Value::from("Alice Johnson"),
            Value::from("<CREDIT_CARD>"),
            Value::from(1),
            Value::from(1),
        ]
    };
    for (query, expected) in [
        (
            format!(
                "SELECT 0 AS a, 0 AS b, 0 AS c, 0 AS d WHERE 0 UNION ALL SELECT * FROM {users} JOIN {orders} USING (id)"
            ),
            flat(),
        ),
        (
            format!(
                "SELECT 0 AS a, 0 AS b, 0 AS c, 0 AS d WHERE 0 UNION ALL SELECT * FROM {users} LEFT JOIN {orders} USING (id)"
            ),
            flat(),
        ),
        (
            format!(
                "SELECT 0 AS a, 0 AS b, 0 AS c, 0 AS d WHERE 0 UNION ALL SELECT * FROM {users} NATURAL JOIN {orders}"
            ),
            flat(),
        ),
        (
            format!("WITH j AS (SELECT * FROM {users} JOIN {orders} USING (id)) SELECT * FROM j"),
            flat(),
        ),
        (
            format!(
                "SELECT 0 AS a, 0 AS b, 0 AS c, 0 AS d, 0 AS e WHERE 0 UNION ALL \
                 SELECT * FROM (SELECT 7 AS z) c JOIN ({users} JOIN {orders} USING (id)) ON 1 = 1"
            ),
            vec![
                Value::from(7),
                Value::from(1),
                Value::from("Alice Johnson"),
                Value::from("<CREDIT_CARD>"),
                Value::from(1),
            ],
        ),
    ] {
        let rows = ruled_read(&source, &query).await.expect(&query);
        rows::assert_cells(&query, &rows, &expected);
    }
}

#[tokio::test]
async fn column_rules_hash_the_same_value_to_the_same_token_across_tables() {
    let source = source_with_rules(100);
    let users = ruled_read(&source, "SELECT email FROM users WHERE id = 1")
        .await
        .expect("users");
    let orders = ruled_read(&source, "SELECT customer_email FROM orders WHERE id = 1")
        .await
        .expect("orders");
    assert!(is_email_token(&users[0]["email"]));
    assert_eq!(users[0]["email"], orders[0]["customer_email"]);
}

#[tokio::test]
async fn column_rules_hash_one_json_document_to_one_token_in_any_key_order() {
    let source = source_with_rules(100);
    let rows = ruled_read(&source, "SELECT doc FROM policy_json ORDER BY id")
        .await
        .expect("policy_json");
    rows::assert_json_doc_tokens(&rows);
}

#[tokio::test]
async fn column_rules_hash_token_differs_from_a_literal_hashed_by_global_detection() {
    let source = source_with_rules(100);
    let stored = ruled_read(&source, "SELECT email FROM users WHERE id = 1")
        .await
        .expect("stored")[0]["email"]
        .clone();
    let guess = ruled_read(&source, "SELECT 'alice@example.com' AS g")
        .await
        .expect("guess")[0]["g"]
        .clone();
    assert!(is_email_token(&stored), "{stored}");
    assert!(is_email_token(&guess), "{guess}");
    assert_ne!(stored, guess, "a chosen literal must not reproduce a rule token");
}

#[tokio::test]
async fn column_rules_read_values_a_query_computes_as_the_placeholder() {
    let source = source_with_rules(100);
    let stored = ruled_read(&source, "SELECT email FROM users WHERE id = 1")
        .await
        .expect("stored")[0]["email"]
        .clone();
    assert!(is_email_token(&stored), "{stored}");
    for guess in [
        "iif(email IS NULL, 'alice@example.com', 'alice@example.com')",
        "CASE WHEN email IS NULL THEN 'alice@example.com' ELSE 'alice@example.com' END",
    ] {
        let query = format!("SELECT {guess} AS e FROM users WHERE id = 1");
        let rows = ruled_read(&source, &query).await.expect(&query);
        assert_eq!(rows[0]["e"], "<EMAIL_ADDRESS>", "{query}");
        assert_ne!(rows[0]["e"], stored, "{query}");
    }
}

#[tokio::test]
async fn column_rules_read_min_and_max_as_the_placeholder() {
    let source = source_with_rules(100);
    let rows = ruled_read(&source, "SELECT MIN(email) AS lo, MAX(email) AS hi FROM users")
        .await
        .expect("aggregates");
    assert_eq!(rows[0]["lo"], "<EMAIL_ADDRESS>", "{}", rows[0]);
    assert_eq!(rows[0]["hi"], "<EMAIL_ADDRESS>", "{}", rows[0]);
}

#[tokio::test]
async fn column_rules_read_select_list_conditions_as_the_placeholder() {
    let source = source_with_rules(100);
    for (expression, placeholder) in [
        ("iif(email LIKE '%@example.com', NULL, 1)", "<EMAIL_ADDRESS>"),
        ("iif(ssn LIKE '078%', NULL, 1)", "<US_SSN>"),
        ("iif(credit_card LIKE '4%', NULL, 1)", "<CREDIT_CARD>"),
        ("CASE WHEN phone LIKE '+1%' THEN 'yes' ELSE 'n' END", "<PHONE_NUMBER>"),
        ("iif(LENGTH(phone) > 12, 'aaaaaaaaaa', 'a')", "<PHONE_NUMBER>"),
        (
            "CASE WHEN email LIKE 'a%' THEN 'x@example.com' ELSE 'y@example.com' END",
            "<EMAIL_ADDRESS>",
        ),
        ("substr(email, 1, 1) = 'a'", "<EMAIL_ADDRESS>"),
    ] {
        let query = format!("SELECT {expression} AS p FROM users");
        let rows = ruled_read(&source, &query).await.expect(&query);
        assert!(!rows.is_empty(), "{query}");
        for row in &rows {
            assert_eq!(row["p"], placeholder, "{query}: {row}");
        }
    }
}

#[tokio::test]
async fn column_rules_refuse_row_counts_that_compare_or_multiply_ruled_values() {
    let source = source_with_rules(100);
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
        let refusal = ruled_refusal(&source, query).await;
        assert!(
            refusal.contains(&format!("(ruled) used in {role}")),
            "{query}: {refusal}"
        );
    }
    let query = "SELECT DISTINCT name FROM users WHERE id = 1 UNION SELECT 'x'";
    assert_eq!(ruled_read(&source, query).await.expect(query).len(), 2);
}

#[tokio::test]
async fn column_rules_keep_hash_on_bare_columns_through_views_ctes_and_unions() {
    let source = source_with_rules(100);
    let stored = ruled_read(&source, "SELECT email FROM users WHERE id = 1")
        .await
        .expect("stored")[0]["email"]
        .clone();
    assert!(is_email_token(&stored), "{stored}");
    for query in [
        "SELECT email FROM active_users WHERE id = 1",
        "WITH c AS (SELECT id, email FROM users) SELECT email FROM c WHERE id = 1",
    ] {
        let rows = ruled_read(&source, query).await.expect(query);
        assert_eq!(rows[0]["email"], stored, "{query}");
    }
    let query = "SELECT email FROM users WHERE id = 1 UNION ALL SELECT NULL";
    let rows = ruled_read(&source, query).await.expect(query);
    let mut emails: Vec<&Value> = rows.iter().map(|row| &row["email"]).collect();
    emails.sort_by_key(|email| email.is_null());
    assert_eq!(emails, [&stored, &Value::Null], "{query}");
}

#[tokio::test]
async fn column_rules_follow_views_and_refuse_ruled_view_bodies() {
    let source = source_with_rules(100);
    let rows = ruled_read(&source, "SELECT email FROM active_users WHERE id = 1")
        .await
        .expect("view");
    assert!(is_email_token(&rows[0]["email"]));
    let refusal = ruled_refusal(&source, "SELECT id FROM users_with_ssn").await;
    assert!(refusal.contains("users_with_ssn"), "{refusal}");
}

#[tokio::test]
async fn column_rules_refuse_ruled_columns_outside_the_output() {
    let source = source_with_rules(100);
    for query in [
        "SELECT id FROM users WHERE email = 'alice@example.com'",
        "SELECT u.id FROM users u JOIN orders o ON o.customer_email = u.email",
        "SELECT count(*) FROM users GROUP BY email",
        "SELECT id FROM users ORDER BY ssn",
    ] {
        let refusal = ruled_refusal(&source, query).await;
        assert!(refusal.contains("(ruled) used in"), "{query}: {refusal}");
    }
}

#[tokio::test]
async fn column_rules_refuse_conflicting_rules_in_one_column() {
    let source = source_with_rules(100);
    let refusal = ruled_refusal(&source, "SELECT email || phone AS contact FROM users").await;
    assert!(refusal.contains("conflicting"), "{refusal}");
}

#[tokio::test]
async fn column_rules_name_withheld_built_ins() {
    let source = source_with_rules(100);
    for (query, name, reason) in [
        (
            "SELECT changes() AS v",
            "changes",
            "it reports state outside the statement",
        ),
        (
            "SELECT last_insert_rowid() AS v",
            "last_insert_rowid",
            "it reports state outside the statement",
        ),
        (
            "SELECT total_changes() AS v",
            "total_changes",
            "it reports state outside the statement",
        ),
    ] {
        let refusal = ruled_refusal(&source, query).await;
        let expected = format!("column policy: function \"{name}\" is refused while column rules exist ({reason})");
        assert!(refusal.contains(&expected), "{query}: {refusal}");
    }
}

#[tokio::test]
async fn column_rules_allow_session_information_built_ins() {
    let source = source_with_rules(100);
    for call in ["sqlite_version()", "sqlite_source_id()"] {
        let query = format!("SELECT {call} AS v");
        let rows = ruled_read(&source, &query).await.expect(&query);
        assert_eq!(rows.len(), 1, "{query}");
    }
}

#[tokio::test]
async fn column_rules_refuse_unknown_functions_and_virtual_tables() {
    let source = source_with_rules(100);
    for query in [
        "SELECT no_such_function(name) FROM users",
        "SELECT title FROM posts_fts",
        "SELECT * FROM posts_fts_content",
        "SELECT * FROM sqlite_master",
    ] {
        let refusal = ruled_refusal(&source, query).await;
        assert!(refusal.contains("column policy"), "{query}: {refusal}");
    }
}

#[tokio::test]
async fn column_rules_refuse_index_hints() {
    let source = source_with_rules(100);
    for query in [
        "SELECT id FROM users INDEXED BY sqlite_autoindex_users_1",
        "SELECT id FROM users NOT INDEXED",
        "SELECT /*+ x */ id FROM users",
    ] {
        let refusal = ruled_refusal(&source, query).await;
        assert!(
            refusal.contains("column policy: statement could not be analyzed (unsupported SQL)"),
            "{query}: {refusal}"
        );
    }
}

#[tokio::test]
async fn column_rules_deny_relations_not_yet_created() {
    let source = source_with_rules(100);
    let refusal = ruled_refusal(&source, "SELECT * FROM sqlite_stat1").await;
    assert!(
        refusal.contains(r#"column policy: relation "sqlite_stat1" is denied"#),
        "{refusal}"
    );
}

#[tokio::test]
async fn column_rules_explain_ruled_relations_returns_plan() {
    let source = source_with_rules(100);
    let response = source
        .explain(ExplainRequest {
            query: "SELECT email FROM users WHERE id = 1".into(),
        })
        .await
        .expect("ruled explain");
    assert!(!response.rows.is_empty());
    for row in &response.rows {
        assert_eq!(keys(row), ["id", "parent", "notused", "detail"], "{row}");
    }
    assert!(
        response
            .rows
            .iter()
            .any(|row| row["detail"].as_str().is_some_and(|d| d.contains("users"))),
        "{:?}",
        response.rows
    );
}

#[tokio::test]
async fn column_rules_read_query_explain_query_plan_of_ruled_relations_returns_plan() {
    let source = source_with_rules(100);
    let rows = ruled_read(&source, "EXPLAIN QUERY PLAN SELECT email FROM users")
        .await
        .expect("ruled explain");
    assert!(!rows.is_empty());
    for row in &rows {
        assert_eq!(keys(row), ["id", "parent", "notused", "detail"], "{row}");
    }
}

#[tokio::test]
async fn column_rules_refuse_read_query_bytecode_explain_of_ruled_relations() {
    let source = source_with_rules(100);
    let error = ruled_refusal(&source, "EXPLAIN SELECT email FROM users").await;
    assert!(error.contains("use this source's explain tool"), "{error}");
}

#[tokio::test]
async fn column_rules_refuse_explaining_ruled_columns_in_conditions() {
    let source = source_with_rules(100);
    let error = source
        .explain(ExplainRequest {
            query: "SELECT id FROM users WHERE email = 'x'".into(),
        })
        .await
        .expect_err("ruled condition");
    assert!(error.to_string().contains("column policy"), "{error}");
    assert!(error.to_string().contains("WHERE"), "{error}");
}

#[tokio::test]
async fn column_rules_refuse_laundering_writes() {
    let source = source_with_rules(100);
    let error = source
        .write(WriteRequest {
            query: "INSERT INTO audit (note) SELECT email FROM users".into(),
        })
        .await
        .expect_err("laundering");
    assert!(error.to_string().contains("column policy"), "{error}");
    let rows = ruled_read(&source, "SELECT count(*) AS n FROM audit")
        .await
        .expect("count");
    assert_eq!(rows[0]["n"], 2);
}

#[tokio::test]
async fn column_rules_redact_returning_rows() {
    let source = source_with_rules(100);
    let response = source
        .write(WriteRequest {
            query: "UPDATE policy_hashed SET email = email WHERE id = 2 RETURNING id, email".into(),
        })
        .await
        .expect("update");
    assert_eq!(response.rows_affected, 1);
    assert!(is_email_token(&response.rows[0]["email"]), "{}", response.rows[0]);
}

async fn ruled_insert_id(source: &SqliteSource, query: &str) -> Option<u64> {
    source
        .write(WriteRequest { query: query.into() })
        .await
        .expect(query)
        .last_insert_id
}

#[tokio::test]
async fn column_rules_hide_the_insert_id_of_a_ruled_table() {
    let source = source_with_rules(100);
    for query in [
        "INSERT INTO policy_ruled_id (name) VALUES ('single')",
        "INSERT INTO policy_ruled_id (name) VALUES ('first'), ('second')",
        "INSERT INTO policy_ruled_id_copy (id, name) SELECT id, name FROM policy_ruled_id",
    ] {
        assert_eq!(ruled_insert_id(&source, query).await, None, "{query}");
    }
    let id = ruled_insert_id(
        &source,
        "INSERT INTO policy_unruled_id (name) SELECT name FROM policy_ruled_id WHERE name = 'single'",
    )
    .await;
    let rows = ruled_read(
        &source,
        "SELECT id FROM policy_unruled_id WHERE name = 'single' ORDER BY id",
    )
    .await
    .expect("read");
    assert_eq!(id, Some(rows[0]["id"].as_u64().expect("id")));
    // The connection keeps the ruled rowid; an upsert that only updates leaves it as it was.
    ruled_insert_id(&source, "INSERT INTO policy_ruled_id (name) VALUES ('third')").await;
    let upsert = "INSERT INTO policy_unruled_id (id, name) SELECT id, 'upserted' FROM policy_unruled_id \
                  WHERE true ON CONFLICT(id) DO UPDATE SET name = excluded.name";
    assert_eq!(ruled_insert_id(&source, upsert).await, None);
    for query in [
        "DELETE FROM policy_ruled_id",
        "DELETE FROM policy_ruled_id_copy",
        "DELETE FROM policy_unruled_id",
    ] {
        ruled_write(&source, query).await.expect(query);
    }
}

async fn ruled_write(source: &SqliteSource, query: &str) -> Result<u64, ToolError> {
    source
        .write(WriteRequest { query: query.into() })
        .await
        .map(|response| response.rows_affected)
}

#[tokio::test]
async fn column_rules_wildcard_keys_match_reported_columns_and_refuse_writes() {
    let source = new_source(
        &base_db_config(false),
        built_privacy(Some(&privacy::Config {
            key: Some(PRIVACY_TEST_KEY.into()),
            rules: privacy::Rules::new(vec![privacy::ColumnRule {
                name: "ids".into(),
                item: 0,
                key: glob_key("*.*.*.*_id"),
                entity: "EMAIL_ADDRESS".parse().expect("known entity"),
                operator: privacy::Operator::Hash,
            }]),
            ..privacy::Config::default()
        })),
    );
    let rows = ruled_read(&source, "SELECT p.user_id, p.title FROM posts p WHERE p.id = 1")
        .await
        .expect("read");
    assert!(is_email_token(&rows[0]["user_id"]), "{}", rows[0]);
    assert!(rows[0]["title"].is_string(), "{}", rows[0]);
    let error = ruled_write(&source, "INSERT INTO posts (user_id, title) VALUES (1, 'wildcard')")
        .await
        .expect_err("refused");
    assert!(error.to_string().contains("wildcard"), "{error}");
}

async fn count_id(source: &SqliteSource, table: &str, id: i64) -> Value {
    let query = format!("SELECT count(*) AS n FROM {table} WHERE id = {id}");
    ruled_read(source, &query).await.expect(&query)[0]["n"].clone()
}

async fn stored_token(source: &SqliteSource, table: &str, id: i64) -> Value {
    let query = format!("SELECT email FROM {table} WHERE id = {id}");
    ruled_read(source, &query).await.expect(&query)[0]["email"].clone()
}

#[tokio::test]
async fn column_rules_refuse_chosen_values_in_hashed_columns() {
    let source = source_with_rules(100);
    let before = stored_token(&source, "policy_hashed", 1).await;
    for query in [
        "INSERT INTO policy_hashed (id, email) VALUES (900, 'x@example.com')",
        "INSERT INTO policy_hashed (id, email) SELECT 900, name FROM users WHERE id = 1",
        "UPDATE policy_hashed SET email = 'x@example.com' WHERE id = 1",
        // `excluded` holds what the server filled in for an unwritten column.
        "INSERT INTO policy_hashed (email) VALUES (NULL) \
         ON CONFLICT (id) DO UPDATE SET email = excluded.id",
    ] {
        let error = ruled_write(&source, query).await.expect_err(query);
        assert!(
            error.to_string().contains(
                r#"column "main.policy_hashed.email" is hashed and only takes copies of columns hashed the same way, or NULL"#
            ),
            "{query}: {error}"
        );
    }
    assert_eq!(count_id(&source, "policy_hashed", 900).await, 0);
    assert_eq!(stored_token(&source, "policy_hashed", 1).await, before);
}

#[tokio::test]
async fn column_rules_refuse_derived_copies_into_hashed_columns() {
    let source = source_with_rules(100);
    let query = "INSERT INTO policy_hashed_copy (id, email) SELECT 900, lower(email) FROM policy_hashed WHERE id = 1";
    let error = ruled_write(&source, query).await.expect_err(query);
    assert!(
        error
            .to_string()
            .contains("would weaken the rules of its source columns"),
        "{error}"
    );
    assert_eq!(count_id(&source, "policy_hashed_copy", 900).await, 0);
}

async fn masked_rows(source: &SqliteSource, table: &str, column: &str) -> Vec<Value> {
    let query = format!("SELECT {column} FROM {table} ORDER BY id");
    let rows = ruled_read(source, &query).await.expect(&query);
    rows.into_iter().map(|row| row[column].clone()).collect()
}

#[tokio::test]
async fn column_rules_refuse_derived_writes_into_same_ruled_columns() {
    let source = source_with_rules(100);
    let notes = masked_rows(&source, "policy_masked", "note").await;
    for query in [
        "INSERT INTO policy_masked_copy (id, phone) SELECT id + 900, iif(phone LIKE '+1%', NULL, '1') FROM policy_masked",
        "UPDATE policy_masked SET note = iif(phone LIKE '+1%', NULL, 'x')",
    ] {
        let error = ruled_write(&source, query).await.expect_err(query);
        assert!(
            error
                .to_string()
                .contains("would weaken the rules of its source columns"),
            "{query}: {error}"
        );
    }
    assert_eq!(count_id(&source, "policy_masked_copy", 901).await, 0);
    assert_eq!(count_id(&source, "policy_masked_copy", 902).await, 0);
    assert_eq!(masked_rows(&source, "policy_masked", "note").await, notes);

    let query = "INSERT INTO policy_masked_copy (id, phone) SELECT id + 910, phone FROM policy_masked";
    assert_eq!(ruled_write(&source, query).await.expect(query), 2);
    assert_eq!(
        masked_rows(&source, "policy_masked_copy", "phone").await,
        masked_rows(&source, "policy_masked", "phone").await
    );
    let query = "DELETE FROM policy_masked_copy WHERE id > 900";
    assert_eq!(ruled_write(&source, query).await.expect(query), 2);
}

#[tokio::test]
async fn column_rules_refuse_writes_the_database_fills_into_hashed_columns() {
    let source = source_with_rules(100);
    for (table, query) in [
        (
            "policy_hashed_default",
            "INSERT INTO policy_hashed_default (id) VALUES (900)",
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
        let error = ruled_write(&source, query).await.expect_err(query);
        assert!(
            error.to_string().contains(&format!(
                r#"column "main.{table}.email" is hashed and filled by the database, so this write is refused"#
            )),
            "{query}: {error}"
        );
        assert_eq!(count_id(&source, table, 900).await, 0, "{query}");
    }
}

async fn count_parent(source: &SqliteSource, k: &str) -> Value {
    let query = format!("SELECT count(*) AS n FROM policy_cascade_parent WHERE k = '{k}'");
    ruled_read(source, &query).await.expect(&query)[0]["n"].clone()
}

#[tokio::test]
async fn column_rules_refuse_writes_cascades_or_triggers_could_steer_into_hashed_columns() {
    let source = source_with_rules(100);
    let child = stored_k(&source, "policy_cascade_child").await;
    let default = stored_k(&source, "policy_cascade_default").await;
    for (query, refusal) in [
        (
            "UPDATE policy_cascade_parent SET k = 'y@example.com' WHERE k = 'alice@example.com'",
            r#"column "main.policy_cascade_child.k" is hashed and filled by the database, so this write is refused"#,
        ),
        (
            "UPDATE policy_cascade_parent SET j = 'b' WHERE j = 'a'",
            r#"column "main.policy_cascade_default.k" is hashed and filled by the database, so this write is refused"#,
        ),
        (
            "DELETE FROM policy_cascade_parent WHERE k = 'alice@example.com'",
            r#"relation "main.policy_hashed_trigger" has triggers or rules, which may fill hashed columns, so writes to it are refused"#,
        ),
        (
            "INSERT INTO policy_hashed_trigger (id, email) VALUES (900, NULL)",
            r#"relation "main.policy_hashed_trigger" has triggers or rules, which may fill hashed columns, so writes to it are refused"#,
        ),
    ] {
        let error = ruled_write(&source, query).await.expect_err(query);
        assert!(error.to_string().contains(refusal), "{query}: {error}");
    }
    assert_eq!(count_parent(&source, "alice@example.com").await, 1);
    assert_eq!(stored_k(&source, "policy_cascade_child").await, child);
    assert_eq!(stored_k(&source, "policy_cascade_default").await, default);
    assert_eq!(count_id(&source, "policy_hashed_trigger", 900).await, 0);
}

async fn stored_k(source: &SqliteSource, table: &str) -> Value {
    let query = format!("SELECT k FROM {table} WHERE id = 1");
    let token = ruled_read(source, &query).await.expect(&query)[0]["k"].clone();
    assert!(is_email_token(&token), "{token}");
    token
}

#[tokio::test]
async fn column_rules_allow_same_hash_copies_nulls_and_omitted_hashed_columns() {
    let source = source_with_rules(100);
    for query in [
        "INSERT INTO policy_hashed_copy (id, email) SELECT 910, email FROM policy_hashed WHERE id = 1",
        "INSERT INTO policy_hashed (id, email) VALUES (911, NULL)",
        "INSERT INTO policy_hashed (id) VALUES (912)",
    ] {
        assert_eq!(ruled_write(&source, query).await.expect(query), 1, "{query}");
    }
    let copied = stored_token(&source, "policy_hashed_copy", 910).await;
    assert!(is_email_token(&copied), "{copied}");
    assert_eq!(copied, stored_token(&source, "policy_hashed", 1).await);
    for id in [911, 912] {
        assert_eq!(stored_token(&source, "policy_hashed", id).await, Value::Null);
    }
    for query in [
        "DELETE FROM policy_hashed_generated WHERE id = 910",
        "DELETE FROM policy_hashed_copy WHERE id = 910",
        "DELETE FROM policy_hashed WHERE id IN (911, 912)",
    ] {
        ruled_write(&source, query).await.expect(query);
    }
}

#[tokio::test]
async fn column_rules_keep_positions_across_pages() {
    let source = source_with_rules(2);
    let first = source
        .read(ReadRequest {
            query: "SELECT id, email FROM users ORDER BY id".into(),
            cursor: None,
            timeout: None,
        })
        .await
        .expect("first page");
    assert_eq!(first.rows.len(), 2);
    assert!(first.rows.iter().all(|row| is_email_token(&row["email"])));
    let second = source
        .read(ReadRequest {
            query: "SELECT id, email FROM users ORDER BY id".into(),
            cursor: first.next_cursor,
            timeout: None,
        })
        .await
        .expect("second page");
    assert!(!second.rows.is_empty());
    assert!(second.rows.iter().all(|row| is_email_token(&row["email"])));
    assert_ne!(first.rows[0]["id"], second.rows[0]["id"]);
}

#[tokio::test]
async fn column_rules_withhold_value_echoing_errors() {
    let source = source_with_rules(100);
    let refusal = ruled_refusal(&source, "SELECT json_extract('{}', email) AS x FROM users").await;
    assert!(refusal.contains("withheld"), "{refusal}");
    assert!(!refusal.contains("@example.com"), "{refusal}");
}

#[tokio::test]
async fn column_rules_refuse_multi_statement_writes() {
    let source = source_with_rules(100);
    let error = source
        .write(WriteRequest {
            query: "UPDATE audit SET note = 'a' WHERE id = 1; UPDATE audit SET note = 'ok' WHERE id = 1".into(),
        })
        .await
        .expect_err("multi-statement");
    assert!(error.to_string().contains("column policy"), "{error}");
}

#[tokio::test]
async fn column_rules_follow_renamed_cte_columns() {
    let source = source_with_rules(100);
    let rows = ruled_read(
        &source,
        "WITH c(a, b) AS (SELECT email, name FROM users WHERE id = 1) SELECT * FROM c",
    )
    .await
    .expect("read");
    assert!(is_email_token(&rows[0]["a"]), "{}", rows[0]);
    assert_eq!(rows[0]["b"], "Alice Johnson");
}

#[tokio::test]
async fn column_rules_replace_and_drop_views() {
    // A private copy keeps the views out of `test_list_views_pagination_traverses_pages`,
    // which compares two live listings; temp views are refused under rules.
    let dir = tempfile::tempdir().expect("tempdir");
    let copy = dir.path().join("copy.db");
    std::fs::copy(std::env::var("DB_PATH").expect("DB_PATH must be set"), &copy).expect("copy fixture database");
    let source = new_source(
        &database::Config {
            name: Some(copy.display().to_string()),
            ..base_db_config(false)
        },
        built_privacy(Some(&privacy::Config {
            key: Some(PRIVACY_TEST_KEY.into()),
            rules: privacy::Rules::new(vec![column_rule(
                "users",
                "email",
                "EMAIL_ADDRESS",
                privacy::Operator::Hash,
            )]),
            ..privacy::Config::default()
        })),
    );
    // SQLite has no `CREATE OR REPLACE VIEW`: a view is replaced by dropping and recreating it.
    for query in [
        "CREATE VIEW policy_audit_view AS SELECT id FROM audit",
        "DROP VIEW policy_audit_view",
        "CREATE VIEW IF NOT EXISTS policy_audit_view AS SELECT id, note FROM audit",
        "DROP VIEW IF EXISTS policy_audit_view",
    ] {
        source.write(WriteRequest { query: query.into() }).await.expect(query);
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
    let rows = ruled_read(&source(true), "SELECT 3 AS c, 1 AS a, 2 AS b")
        .await
        .expect("read");
    assert_eq!(keys(&rows[0]), ["c", "a", "b"]);
}

#[tokio::test]
async fn write_query_returning_keys_follow_returning_order() {
    let response = source(false)
        .write(WriteRequest {
            query: "UPDATE users SET name = name WHERE id = 1 RETURNING name, id, email".into(),
        })
        .await
        .expect("update");
    assert_eq!(keys(&response.rows[0]), ["name", "id", "email"]);
}

#[tokio::test]
async fn column_rules_keys_follow_select_order() {
    let source = source_with_rules(100);
    let rows = ruled_read(&source, "SELECT phone, name, email FROM users WHERE id = 1")
        .await
        .expect("read");
    assert_eq!(keys(&rows[0]), ["phone", "name", "email"]);
}
