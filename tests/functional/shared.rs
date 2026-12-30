//! The checks that run on more than one backend: one module per check, with one test per backend it runs on.
//!
//! A test's path is `shared::<check>::<backend>`. A backend without a test in a module does not run that check.

use crate::common::*;
use crate::sqlite::AUDIT_TRIGGERS;
use dbmcp_mysql::MysqlSource;
use dbmcp_postgres::PostgresSource;
use dbmcp_source::types::{ExplainRequest, ReadRequest};
use dbmcp_sqlite::SqliteSource;
use dbmcp_types::{database, privacy};
use serde_json::Value;

mod test_write_query_insert_and_verify {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source::<B>(false, true, database::Config::DEFAULT_PAGE_SIZE);

        write_ok(
            &source,
            "INSERT INTO users (name, email) VALUES ('WriteTest', 'write@test.com')",
        )
        .await;

        let rows = rows(&source, "SELECT name FROM users WHERE email = 'write@test.com'").await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["name"], "WriteTest");

        write_ok(&source, "DELETE FROM users WHERE email = 'write@test.com'").await;
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod test_write_query_invalid_sql {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source::<B>(false, true, database::Config::DEFAULT_PAGE_SIZE);

        let response = try_write(&source, "NOT VALID SQL AT ALL").await;
        assert!(response.is_err(), "Expected error for invalid SQL in write_query");
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod test_write_query_delete {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source::<B>(false, true, database::Config::DEFAULT_PAGE_SIZE);

        write_ok(
            &source,
            "INSERT INTO users (name, email) VALUES ('Deletable', 'delete@test.com')",
        )
        .await;

        write_ok(&source, "DELETE FROM users WHERE email = 'delete@test.com'").await;

        let rows = rows(&source, "SELECT * FROM users WHERE email = 'delete@test.com'").await;
        assert!(rows.is_empty(), "Row should be deleted");
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod write_query_response_cap_counts_returned_rows_it_drops {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source_with_caps::<B>(0, 12, false);
        let response = write_ok(
            &source,
            "UPDATE users SET name = name WHERE id IN (1, 2, 3) RETURNING id",
        )
        .await;
        assert_eq!(response.rows.len(), 1);
        assert_eq!(response.rows_affected, 3);
        assert!(response.truncation.truncated);
        assert_eq!(response.truncation.rows_omitted, Some(2));
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod write_query_redacts_when_enabled {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source_with_redaction::<B>(true);
        write_ok(
            &source,
            "INSERT INTO users (name, email) VALUES ('PIIWrite', 'piiwrite@example.com')",
        )
        .await;

        let rows = rows(&source, "SELECT email FROM users WHERE name = 'PIIWrite'").await;
        assert_eq!(rows[0]["email"], "<EMAIL_ADDRESS>");

        write_ok(
            &source_with_redaction::<B>(false),
            "DELETE FROM users WHERE name = 'PIIWrite'",
        )
        .await;
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod test_write_query_update {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source::<B>(false, true, database::Config::DEFAULT_PAGE_SIZE);

        write_ok(
            &source,
            "INSERT INTO users (name, email) VALUES ('Before', 'update@test.com')",
        )
        .await;

        write_ok(
            &source,
            "UPDATE users SET name = 'After' WHERE email = 'update@test.com'",
        )
        .await;

        let rows = rows(&source, "SELECT name FROM users WHERE email = 'update@test.com'").await;
        assert_eq!(rows[0]["name"], "After");

        write_ok(&source, "DELETE FROM users WHERE email = 'update@test.com'").await;
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod test_explain_query_select {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source::<B>(false, true, database::Config::DEFAULT_PAGE_SIZE);

        let response = explain_ok(&source, "SELECT * FROM users").await;
        assert!(!response.is_empty(), "Expected non-empty execution plan");
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod test_executes_sql {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source::<B>(false, true, database::Config::DEFAULT_PAGE_SIZE);

        let response = rows(&source, "SELECT * FROM users ORDER BY id").await;
        assert_eq!(response.len(), 3, "Expected 3 users, got {}", response.len());
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod test_read_query_with_comments {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source::<B>(false, true, database::Config::DEFAULT_PAGE_SIZE);

        let rows = rows(&source, "/* fetch users */ SELECT * FROM users ORDER BY id").await;
        assert_eq!(rows.len(), 3, "Comment-prefixed SELECT should work");
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod test_read_query_with_line_comment {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source::<B>(false, true, database::Config::DEFAULT_PAGE_SIZE);

        let rows = rows(&source, "-- get users\nSELECT * FROM users ORDER BY id").await;
        assert_eq!(rows.len(), 3, "Line-comment prefixed SELECT should work");
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod test_executes_sql_cross_database {
    use super::*;

    async fn check<B: Fixture>()
    where
        for<'a> In<'a, B>: Backend,
    {
        let source = source::<B>(false, false, database::Config::DEFAULT_PAGE_SIZE);

        let response = rows(&In(&source, "analytics"), "SELECT * FROM events ORDER BY id").await;
        assert_eq!(response.len(), 2, "Expected 2 events, got {}", response.len());
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }
}

mod test_explain_query_timeout_above_cap_is_rejected {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source_with::<B>(&database::Config {
            query_timeout: 3,
            max_query_timeout: 10,
            ..B::config(true, true)
        });
        let err = source
            .explain(ExplainRequest {
                query: "SELECT 1".into(),
                timeout: Some(11),
                ..Default::default()
            })
            .await
            .expect_err("above the cap");
        assert_eq!(err.to_string(), "timeout 11s exceeds the maximum of 10s");
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }
}

mod test_server_timeout_stops_slow_read {
    use super::*;

    async fn check<B: Server>() {
        let source = single_connection_source::<B>(1);
        let start = std::time::Instant::now();
        let result = source
            .page(ReadRequest {
                query: B::slow_sql("qt_server_read"),
                ..Default::default()
            })
            .await;
        let elapsed = start.elapsed();
        assert!(elapsed.as_secs_f64() < 6.0, "server timeout took {elapsed:?}");
        assert_timed_out(&source, result, "qt_server_read").await;
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }
}

mod test_explain_query_analyze_write_blocked {
    use super::*;

    async fn check<B: Fixture>() {
        for readonly in [true, false] {
            let response = source::<B>(readonly, true, database::Config::DEFAULT_PAGE_SIZE)
                .explain(ExplainRequest {
                    query: "INSERT INTO users (name, email) VALUES ('x', 'x@x.com')".into(),
                    analyze: true,
                    ..Default::default()
                })
                .await;
            assert!(
                response.is_err(),
                "Expected error for EXPLAIN ANALYZE on write statement (readonly={readonly})"
            );
        }
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }
}

mod test_explain_query_invalid_query {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source::<B>(false, true, database::Config::DEFAULT_PAGE_SIZE);

        let response = try_explain(&source, "NOT VALID SQL AT ALL").await;
        assert!(response.is_err(), "Expected error for invalid SQL");
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }
}

mod test_read_query_explain_select_allowed {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source::<B>(false, true, database::Config::DEFAULT_PAGE_SIZE);

        let response = rows(&source, "EXPLAIN SELECT * FROM users").await;
        assert!(!response.is_empty(), "Expected a query plan");
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }
}

mod test_write_query_cross_database {
    use super::*;

    async fn check<B: Fixture>()
    where
        for<'a> In<'a, B>: Backend,
    {
        let source = source::<B>(false, false, database::Config::DEFAULT_PAGE_SIZE);

        write_ok(
            &In(&source, "analytics"),
            "INSERT INTO events (name, payload) VALUES ('cross_test', '{\"test\":true}')",
        )
        .await;

        let rows = rows(
            &In(&source, "analytics"),
            "SELECT name FROM events WHERE name = 'cross_test'",
        )
        .await;
        assert!(!rows.is_empty(), "Cross-database write should persist");

        write_ok(
            &In(&source, "analytics"),
            "DELETE FROM events WHERE name = 'cross_test'",
        )
        .await;
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }
}

mod test_read_query_null_values {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source::<B>(false, true, database::Config::DEFAULT_PAGE_SIZE);

        let rows = rows(
            &source,
            "SELECT name, tax_id FROM users WHERE email = 'bob@example.com'",
        )
        .await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get("tax_id"), Some(&Value::Null));
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod test_explain_query_cross_database {
    use super::*;

    async fn check<B: Fixture>()
    where
        for<'a> In<'a, B>: Backend,
    {
        let source = source::<B>(false, false, database::Config::DEFAULT_PAGE_SIZE);

        let response = explain_ok(&In(&source, "analytics"), "SELECT * FROM events").await;
        assert!(!response.is_empty(), "EXPLAIN should work cross-database");
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }
}

mod test_read_query_pagination_traverses_pages {
    use super::*;

    async fn check<B: Fixture>() {
        let source_paged = source::<B>(false, true, 2);
        let source_full = source::<B>(true, true, database::Config::DEFAULT_PAGE_SIZE);
        let query = "SELECT id FROM users ORDER BY id";

        let collected = all_rows(&source_paged, query).await;

        let single = read_ok(&source_full, query).await;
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
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod test_read_query_pagination_empty_result_no_next_cursor {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source::<B>(false, true, 2);
        let response = read_ok(&source, "SELECT id FROM users WHERE id = -1").await;
        assert!(response.rows.is_empty());
        assert!(response.next_cursor.is_none());
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod read_query_redacts_email_when_enabled {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source_with_redaction::<B>(true);
        let rows = rows(&source, "SELECT 'ping me at jane.doe@example.com' AS msg").await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["msg"], "ping me at <EMAIL_ADDRESS>");
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod read_query_unchanged_when_disabled {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source_with_redaction::<B>(false);
        let rows = rows(&source, "SELECT 'ping me at jane.doe@example.com' AS msg").await;
        assert_eq!(rows[0]["msg"], "ping me at jane.doe@example.com");
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod read_query_applies_each_operator {
    use super::*;

    async fn check<B: Fixture>() {
        const EMAIL: &str = "jane.doe@example.com";
        for (operator, expected) in [
            (privacy::Operator::Mask, "*".repeat(EMAIL.len())),
            (privacy::Operator::Redact, String::new()),
            (privacy::Operator::Hash, "<EMAIL_ADDRESS_4e1f0dd69c51e84c>".into()),
        ] {
            let source = source_with_operator::<B>(operator);
            let rows = rows(&source, &format!("SELECT '{EMAIL}' AS a, '{EMAIL}' AS b")).await;
            assert_eq!(rows[0]["a"], expected.as_str(), "{operator:?}");
            assert_eq!(rows[0]["b"], rows[0]["a"], "{operator:?}: same text, same output");
        }
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod read_query_cuts_long_cells_and_reports_truncation {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source_with_caps::<B>(4, 0, false);
        let response = read_ok(&source, "SELECT 'abcdefghij' AS s").await;
        assert_eq!(response.rows[0]["s"], "abcd…[truncated, 10 chars total]");
        assert!(response.truncation.truncated);
        assert_eq!(response.truncation.hint, Some(dbmcp_source::truncate::HINT));
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod read_query_response_cap_defers_dropped_rows_to_the_next_page {
    use super::*;

    async fn check<B: Fixture>() {
        // `{"id":N}` is 8 chars, so a 12-char budget fits one row per page.
        let source = source_with_caps::<B>(0, 12, false);
        let query = "SELECT id FROM users ORDER BY id";

        let first = read_ok(&source, query).await;
        assert_eq!(first.rows.len(), 1);
        assert!(first.truncation.truncated);
        assert!(first.next_cursor.is_some());

        let collected = all_rows(&source, query).await;
        let ids: Vec<i64> = collected.iter().map(|row| row["id"].as_i64().expect("id")).collect();
        assert_eq!(ids, vec![1, 2, 3], "capped pages must not lose rows");
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod read_query_redacts_before_cutting {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source_with_caps::<B>(14, 0, true);
        let response = rows(&source, "SELECT 'contact jane.doe@example.com now' AS msg").await;
        let msg = response[0]["msg"].as_str().expect("msg is text");
        assert_eq!(msg, "contact <EMAIL…[truncated, 27 chars total]");
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod read_query_default_caps_leave_small_results_unchanged {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source::<B>(true, true, database::Config::DEFAULT_PAGE_SIZE);
        let response = read_ok(&source, "SELECT 'abc' AS s").await;
        assert_eq!(response.rows[0]["s"], "abc");
        assert!(!response.truncation.truncated);
        assert!(response.truncation.hint.is_none());
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod test_read_query_pagination_keeps_order_by_desc_when_merged {
    use super::*;

    async fn check<B: Fixture>() {
        let ids = collect_paged_ids::<B>("SELECT id FROM users ORDER BY id DESC").await;
        assert_eq!(ids, vec![3, 2, 1]);
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod test_read_query_pagination_duplicate_names_when_merged {
    use super::*;

    async fn check<B: Fixture>() {
        assert_duplicate_names_page::<B>("SELECT id, name AS id FROM users ORDER BY users.id").await;
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod test_read_query_pagination_late_error_spares_merged_first_page {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source::<B>(false, true, 2);
        let response = read_ok(&source, &format!("{} LIMIT 100", B::LATE_ERROR)).await;
        assert_eq!(response.rows.len(), 2);
        assert!(response.next_cursor.is_some());
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod read_query_keys_follow_select_order {
    use super::*;

    async fn check<B: Fixture>() {
        let rows = rows(
            &source::<B>(true, true, database::Config::DEFAULT_PAGE_SIZE),
            "SELECT 3 AS c, 1 AS a, 2 AS b",
        )
        .await;
        assert_eq!(keys(&rows[0]), ["c", "a", "b"]);
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod test_lists_tables {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source::<B>(false, true, database::Config::DEFAULT_PAGE_SIZE);

        let tables = names(&source, Kind::Table, None).await;

        for expected in ["users", "posts", "tags", "post_tags"] {
            assert!(
                tables.iter().any(|t| t == expected),
                "Missing '{expected}' in: {tables:?}"
            );
        }
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod test_list_tables_pagination_traverses_pages {
    use super::*;

    async fn check<B: Fixture>() {
        let source_paged = source::<B>(false, true, 2);
        let source_full = source::<B>(true, true, database::Config::DEFAULT_PAGE_SIZE);

        let collected = all_names(&source_paged, Kind::Table, None).await;

        let single_page_tables = names(&source_full, Kind::Table, None).await;
        assert_eq!(
            collected, single_page_tables,
            "paged traversal must yield identical results (and ordering) to a single full page"
        );
        let unique: std::collections::HashSet<&String> = collected.iter().collect();
        assert_eq!(unique.len(), collected.len(), "no duplicates across pages");
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod test_list_tables_respects_configured_page_size {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source::<B>(false, true, 2);
        let first = listed(&source, Listing::default()).await;
        assert_eq!(first.objects.len(), 2, "configured page_size=2 must cap page 1");
        assert!(
            first.next_cursor.is_some(),
            "page 1 must emit nextCursor when total > page_size"
        );
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod test_lists_tables_cross_database {
    use super::*;

    async fn check<B: Fixture>()
    where
        for<'a> In<'a, B>: Backend,
    {
        let source = source::<B>(false, false, database::Config::DEFAULT_PAGE_SIZE);

        let tables = names(&In(&source, "analytics"), Kind::Table, None).await;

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
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }
}

mod test_list_tables_omitted_database_falls_back_to_default {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source::<B>(false, true, database::Config::DEFAULT_PAGE_SIZE);

        let tables = names(&source, Kind::Table, None).await;
        assert!(
            tables.iter().any(|t| t == "users"),
            "expected default-database tables, got {tables:?}",
        );
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }
}

mod test_list_tables_detailed_with_search_only_fetches_filtered_subset {
    use super::*;

    async fn check<B: Fixture>(search: &str, tables: &[&str]) {
        let source = source::<B>(true, true, database::Config::DEFAULT_PAGE_SIZE);
        let objects = details(&source, Kind::Table, Some(search)).await;
        let names: Vec<_> = objects.keys().cloned().collect();
        assert_eq!(names, tables, "detailed search must return only filtered subset");
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>("order", &["erp_orders", "order_items", "orders"]).await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>("post", &["post_tags", "posts", "posts_fts"]).await;
    }
}

mod test_list_tables_detailed_values_have_no_redundant_name_field {
    use super::*;

    async fn check<B: Fixture>(search: &str) {
        let source = source::<B>(true, true, database::Config::DEFAULT_PAGE_SIZE);
        let objects = details(&source, Kind::Table, Some(search)).await;
        assert!(
            !objects.is_empty(),
            "fixture must yield at least one match for {search:?}"
        );
        for (key, value) in &objects {
            assert!(value.is_object(), "value for {key} must be a JSON object: {value}");
            assert!(
                value.get("name").is_none(),
                "value for {key} still carries 'name': {value}"
            );
        }
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>("post").await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>("order").await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>("post").await;
    }
}

mod test_list_tables_detailed_paginates {
    use super::*;

    async fn check<B: Fixture>(search: &str, tables: &[&str]) {
        let source = source::<B>(false, true, 1);
        let chunks = detail_pages(&source, Kind::Table, Some(search)).await;
        for chunk in &chunks {
            assert!(chunk.len() <= 1, "page exceeds the page size: {chunk:?}");
        }
        assert_eq!(
            chunks.concat(),
            tables,
            "detailed pagination must yield filtered sequence"
        );
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>("order", &["erp_orders", "order_items", "orders"]).await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>("post", &["post_tags", "posts", "posts_fts"]).await;
    }
}

mod test_list_tables_detailed_key_order_matches_brief_order {
    use super::*;

    async fn check<B: Fixture>(search: &str) {
        let source = source::<B>(true, true, database::Config::DEFAULT_PAGE_SIZE);
        let brief = names(&source, Kind::Table, Some(search)).await;
        let detailed = details(&source, Kind::Table, Some(search)).await;
        let detailed_keys: Vec<String> = detailed.keys().cloned().collect();
        assert_eq!(brief, detailed_keys, "detailed key order must match brief string order");
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>("post").await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>("order").await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>("post").await;
    }
}

mod test_list_views_returns_seeded_views {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source::<B>(true, true, database::Config::DEFAULT_PAGE_SIZE);
        let names = names(&source, Kind::View, None).await;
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
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod test_list_views_excludes_base_tables {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source::<B>(true, true, database::Config::DEFAULT_PAGE_SIZE);
        let names = names(&source, Kind::View, None).await;
        for table in ["users", "posts", "tags", "post_tags", "temporal"] {
            assert!(
                !names.contains(&table.to_string()),
                "base table `{table}` must not appear in listViews, got {names:?}"
            );
        }
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod test_list_views_empty_for_view_less_database {
    use super::*;

    async fn check<B: Fixture>()
    where
        for<'a> In<'a, B>: Backend,
    {
        let source = source::<B>(true, false, database::Config::DEFAULT_PAGE_SIZE);
        let names = names(&In(&source, "analytics"), Kind::View, None).await;
        assert!(names.is_empty(), "analytics has no views, got {names:?}");
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }
}

mod test_list_views_pagination_traverses_pages {
    use super::*;

    async fn check<B: Fixture>() {
        let source_paged = source::<B>(false, true, 1);
        let source_full = source::<B>(true, true, database::Config::DEFAULT_PAGE_SIZE);

        let all = all_names(&source_paged, Kind::View, None).await;

        let single = names(&source_full, Kind::View, None).await;
        assert_eq!(all, single, "paginated traversal should equal single page");
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod test_list_triggers_returns_seeded_triggers {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source::<B>(true, true, database::Config::DEFAULT_PAGE_SIZE);
        let names = names(&source, Kind::Trigger, None).await;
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
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod test_list_triggers_empty_for_trigger_less_database {
    use super::*;

    async fn check<B: Fixture>()
    where
        for<'a> In<'a, B>: Backend,
    {
        let source = source::<B>(true, false, database::Config::DEFAULT_PAGE_SIZE);
        let names = names(&In(&source, "analytics"), Kind::Trigger, None).await;
        assert!(names.is_empty(), "analytics has no triggers, got {names:?}");
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }
}

mod test_list_triggers_detailed_search_narrows_payload {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source::<B>(true, true, database::Config::DEFAULT_PAGE_SIZE);
        let objects = details(&source, Kind::Trigger, Some("audit")).await;
        for name in objects.keys() {
            assert!(
                name.contains("audit"),
                "non-matching trigger {name:?} appeared in audit-filtered detailed payload"
            );
        }
        for forbidden in ["users_before_insert", "posts_before_update", "posts_after_insert"] {
            assert!(
                !objects.contains_key(forbidden),
                "{forbidden} must be excluded from audit-filtered payload"
            );
        }
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod test_list_functions_returns_seeded_functions {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source::<B>(true, true, database::Config::DEFAULT_PAGE_SIZE);
        let names = names(&source, Kind::Function, None).await;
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
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }
}

mod test_list_procedures_returns_seeded_procedures {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source::<B>(true, true, database::Config::DEFAULT_PAGE_SIZE);
        let names = names(&source, Kind::Procedure, None).await;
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
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }
}

mod test_lists_databases {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source::<B>(false, false, database::Config::DEFAULT_PAGE_SIZE);

        let dbs = names(&source, Kind::Database, None).await;

        assert!(dbs.iter().any(|db| db == "app"), "Expected 'app' in: {dbs:?}");
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }
}

mod test_lists_databases_includes_cross_db {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source::<B>(false, false, database::Config::DEFAULT_PAGE_SIZE);

        let dbs = names(&source, Kind::Database, None).await;

        assert!(
            dbs.iter().any(|db| db == "analytics"),
            "Expected 'analytics' in databases: {dbs:?}"
        );
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }
}

mod test_list_databases_pagination_traverses_pages {
    use super::*;

    async fn check<B: Fixture>() {
        let source_paged = source::<B>(false, false, 1);
        let source_full = source::<B>(false, false, database::Config::DEFAULT_PAGE_SIZE);

        let collected = all_names(&source_paged, Kind::Database, None).await;

        assert_eq!(
            collected,
            names(&source_full, Kind::Database, None).await,
            "paged traversal must yield identical results (and ordering) to a single full page"
        );
        let unique: std::collections::HashSet<&String> = collected.iter().collect();
        assert_eq!(unique.len(), collected.len(), "no duplicates across pages");
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }
}

mod test_list_databases_respects_configured_page_size {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source::<B>(false, false, 1);
        let first = listed(
            &source,
            Listing {
                kind: Kind::Database,
                ..Default::default()
            },
        )
        .await;
        assert_eq!(first.objects.len(), 1, "page_size=1 must return one database per page");
        assert!(
            first.next_cursor.is_some(),
            "page 1 must emit nextCursor when total > page_size"
        );
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }
}

mod test_objects_kind_database_lists_only_the_pinned_database {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source::<B>(true, true, database::Config::DEFAULT_PAGE_SIZE);
        let request = Listing {
            kind: Kind::Database,
            ..Default::default()
        };
        let response = try_list(&source, request)
            .await
            .expect("pinned source lists its database");
        assert_eq!(response.objects.into_brief().expect("database names"), ["app"]);
        assert!(response.next_cursor.is_none());
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }
}

mod test_objects_kind_database_rejects_database_parameter {
    use super::*;

    async fn check<B: Fixture>()
    where
        for<'a> In<'a, B>: Backend,
    {
        let source = source::<B>(false, false, database::Config::DEFAULT_PAGE_SIZE);
        let request = Listing {
            kind: Kind::Database,
            ..Default::default()
        };
        let error = try_list(&In(&source, "app"), request)
            .await
            .expect_err("kind database must refuse a database argument");
        assert!(error.to_string().contains("omit `database`"), "{error}");
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }
}

mod test_uses_default_pool_for_matching_database {
    use super::*;

    async fn check<B: Fixture>()
    where
        for<'a> In<'a, B>: Backend,
    {
        let source = source::<B>(false, true, database::Config::DEFAULT_PAGE_SIZE);

        let tables = names(&In(&source, "app"), Kind::Table, None).await;

        assert!(
            tables.iter().any(|t| t == "users"),
            "Expected 'users' when explicitly passing default db: {tables:?}"
        );
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }
}

mod test_read_query_pagination_preserves_inner_limit {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source::<B>(false, true, 2);
        let response = read_ok(&source, "SELECT id FROM users ORDER BY id LIMIT 1 OFFSET 1").await;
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
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod test_read_query_pagination_keeps_order_by_desc_when_skipped {
    use super::*;

    async fn check<B: Fixture>(limit: &str) {
        let ids = collect_paged_ids::<B>(&format!("SELECT id FROM users ORDER BY id DESC {limit}")).await;
        assert_eq!(ids, vec![3, 2, 1]);
    }

    // `LIMIT 18446744073709551615` is out of `i64`, so `plan` skips it.
    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>("LIMIT 18446744073709551615").await;
    }

    // `FETCH FIRST` is a `Skip` shape.
    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>("FETCH FIRST 100 ROWS ONLY").await;
    }

    // A subquery limit is a `Skip` shape.
    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>("LIMIT (SELECT 100)").await;
    }
}

mod test_read_query_pagination_duplicate_names_when_skipped {
    use super::*;

    async fn check<B: Fixture>(limit: &str) {
        assert_duplicate_names_page::<B>(&format!("SELECT id, name AS id FROM users ORDER BY users.id {limit}")).await;
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>("LIMIT 18446744073709551615").await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>("FETCH FIRST 100 ROWS ONLY").await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>("LIMIT (SELECT 100)").await;
    }
}

mod test_read_query_pagination_late_error_fails_skipped_page {
    use super::*;

    async fn check<B: Fixture>(limit: &str) {
        let source = source::<B>(false, true, 2);
        let result = try_read(&source, &format!("{} {limit}", B::LATE_ERROR)).await;
        assert!(result.is_err(), "a skipped page reads the whole result: {result:?}");
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>("LIMIT 18446744073709551615").await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>("FETCH FIRST 100 ROWS ONLY").await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>("LIMIT (SELECT 100)").await;
    }
}

mod read_query_response_cap_counts_unpaged_rows_it_drops {
    use super::*;

    async fn check<B: Fixture>(query: &str) {
        // A non-`SELECT` cannot resume, so dropped rows are counted instead.
        let source = source_with_caps::<B>(0, 12, false);
        let response = read_ok(&source, query).await;
        assert_eq!(response.rows.len(), 1);
        assert!(response.truncation.truncated);
        assert!(response.next_cursor.is_none());
        assert!(response.truncation.rows_omitted.is_some_and(|omitted| omitted > 0));
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>("DESCRIBE users").await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>("SHOW ALL").await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>("EXPLAIN SELECT * FROM users").await;
    }
}

mod column_rules_rewrite_each_operator_whole {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source_with_rules::<B>(100);
        let rows = rows(
            &source,
            "SELECT name, email, phone, ssn, credit_card FROM users WHERE id = 1",
        )
        .await;
        let row = &rows[0];
        assert_eq!(row["name"], "Alice Johnson");
        assert!(is_email_token(&row["email"]), "{row}");
        assert_ne!(row["phone"], "+14155552671", "{row}");
        assert_ne!(row["ssn"], "078-05-1123", "{row}");
        assert_eq!(row["credit_card"], "<CREDIT_CARD>", "{row}");
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod column_rules_keys_follow_select_order {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source_with_rules::<B>(100);
        let rows = rows(&source, "SELECT phone, name, email FROM users WHERE id = 1").await;
        assert_eq!(keys(&rows[0]), ["phone", "name", "email"]);
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod column_rules_apply_to_star_and_keep_nulls {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source_with_rules::<B>(100);
        let rows = rows(&source, "SELECT * FROM users WHERE id = 2").await;
        assert!(is_email_token(&rows[0]["email"]), "{}", rows[0]);
        assert_eq!(rows[0]["ssn"], Value::Null);
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod column_rules_hash_one_json_document_to_one_token_in_any_key_order {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source_with_rules::<B>(100);
        let rows = rows(&source, "SELECT doc FROM policy_json ORDER BY id").await;
        crate::rows::assert_json_doc_tokens(&rows);
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod column_rules_hash_token_differs_from_a_literal_hashed_by_global_detection {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source_with_rules::<B>(100);
        let stored = rows(&source, "SELECT email FROM users WHERE id = 1").await[0]["email"].clone();
        let guess = rows(&source, "SELECT 'alice@example.com' AS g").await[0]["g"].clone();
        assert!(is_email_token(&stored), "{stored}");
        assert!(is_email_token(&guess), "{guess}");
        assert_ne!(stored, guess, "a chosen literal must not reproduce a rule token");
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod column_rules_read_min_and_max_as_the_placeholder {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source_with_rules::<B>(100);
        let rows = rows(&source, "SELECT MIN(email) AS lo, MAX(email) AS hi FROM users").await;
        assert_eq!(rows[0]["lo"], "<EMAIL_ADDRESS>", "{}", rows[0]);
        assert_eq!(rows[0]["hi"], "<EMAIL_ADDRESS>", "{}", rows[0]);
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod column_rules_refuse_explaining_ruled_columns_in_conditions {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source_with_rules::<B>(100);
        let error = try_explain(&source, "SELECT id FROM users WHERE email = 'x'")
            .await
            .expect_err("ruled condition");
        assert!(error.to_string().contains("column policy"), "{error}");
        assert!(error.to_string().contains("WHERE"), "{error}");
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod column_rules_refuse_multi_statement_writes {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source_with_rules::<B>(100);
        let error = try_write(
            &source,
            "UPDATE audit SET note = 'a' WHERE id = 1; UPDATE audit SET note = 'ok' WHERE id = 1",
        )
        .await
        .expect_err("multi-statement");
        assert!(error.to_string().contains("column policy"), "{error}");
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod column_rules_refuse_laundering_writes {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source_with_rules::<B>(100);
        let error = try_write(&source, "INSERT INTO audit (note) SELECT email FROM users")
            .await
            .expect_err("laundering");
        assert!(error.to_string().contains("column policy"), "{error}");
        let rows = rows(&source, "SELECT count(*) AS n FROM audit").await;
        assert_eq!(rows[0]["n"], 2);
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod column_rules_refuse_derived_copies_into_hashed_columns {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source_with_rules::<B>(100);
        let query =
            "INSERT INTO policy_hashed_copy (id, email) SELECT 900, lower(email) FROM policy_hashed WHERE id = 1";
        let error = ruled_write(&source, query).await.expect_err(query);
        assert!(
            error
                .to_string()
                .contains("would weaken the rules of its source columns"),
            "{error}"
        );
        assert_eq!(count_id(&source, "policy_hashed_copy", 900).await, 0);
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod column_rules_keep_positions_across_pages {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source_with_rules::<B>(2);
        let query = "SELECT id, email FROM users ORDER BY id";
        let first = read_ok(&source, query).await;
        assert_eq!(first.rows.len(), 2);
        assert!(first.rows.iter().all(|row| is_email_token(&row["email"])));
        let second = source
            .page(ReadRequest {
                query: query.into(),
                cursor: first.next_cursor,
                ..Default::default()
            })
            .await
            .expect("second page");
        assert!(!second.rows.is_empty());
        assert!(second.rows.iter().all(|row| is_email_token(&row["email"])));
        assert_ne!(first.rows[0]["id"], second.rows[0]["id"]);
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod column_rules_refuse_conflicting_rules_in_one_column {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source_with_rules::<B>(100);
        let refusal = ruled_refusal(&source, "SELECT email || phone AS contact FROM users").await;
        assert!(refusal.contains("conflicting"), "{refusal}");
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod column_rules_redact_returning_rows {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source_with_rules::<B>(100);
        let response = write_ok(
            &source,
            "UPDATE policy_hashed SET email = email WHERE id = 2 RETURNING id, email",
        )
        .await;
        assert_eq!(response.rows_affected, 1);
        assert!(is_email_token(&response.rows[0]["email"]), "{}", response.rows[0]);
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod column_rules_refuse_row_counts_that_compare_or_multiply_ruled_values {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source_with_rules::<B>(100);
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
        assert_eq!(rows(&source, query).await.len(), 2);
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod column_rules_keep_hash_on_bare_columns_through_views_ctes_and_unions {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source_with_rules::<B>(100);
        let stored = rows(&source, "SELECT email FROM users WHERE id = 1").await[0]["email"].clone();
        assert!(is_email_token(&stored), "{stored}");
        for query in [
            "SELECT email FROM active_users WHERE id = 1",
            "WITH c AS (SELECT id, email FROM users) SELECT email FROM c WHERE id = 1",
        ] {
            let rows = rows(&source, query).await;
            assert_eq!(rows[0]["email"], stored, "{query}");
        }
        let query = "SELECT email FROM users WHERE id = 1 UNION ALL SELECT NULL";
        let rows = rows(&source, query).await;
        let mut emails: Vec<&Value> = rows.iter().map(|row| &row["email"]).collect();
        emails.sort_by_key(|email| email.is_null());
        assert_eq!(emails, [&stored, &Value::Null], "{query}");
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod column_rules_refuse_ruled_columns_outside_the_output {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source_with_rules::<B>(100);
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
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod column_rules_follow_views_and_refuse_ruled_view_bodies {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source_with_rules::<B>(100);
        let rows = rows(&source, "SELECT email FROM active_users WHERE id = 1").await;
        assert!(is_email_token(&rows[0]["email"]), "{}", rows[0]);
        let refusal = ruled_refusal(&source, "SELECT id FROM users_with_ssn").await;
        assert!(refusal.contains("users_with_ssn"), "{refusal}");
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn sqlite() {
        check::<SqliteSource>().await;
    }
}

mod column_rules_replace_and_drop_views {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source_with_rules::<B>(100);
        for query in [
            "CREATE VIEW policy_audit_view AS SELECT id FROM audit",
            "CREATE OR REPLACE VIEW policy_audit_view AS SELECT id, note FROM audit",
            "DROP VIEW policy_audit_view",
        ] {
            try_write(&source, query).await.expect(query);
        }
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }
}

mod test_read_query_timeout_above_cap_is_rejected {
    use super::*;

    async fn check<B: Fixture>() {
        let source = source_with::<B>(&database::Config {
            query_timeout: 3,
            max_query_timeout: 10,
            ..B::config(true, true)
        });
        let err = source
            .page(ReadRequest {
                query: "SELECT 1".into(),
                timeout: Some(11),
                ..Default::default()
            })
            .await
            .expect_err("above the cap");
        assert_eq!(err.to_string(), "timeout 11s exceeds the maximum of 10s");
        let err = source
            .page(ReadRequest {
                query: "SELECT 1".into(),
                timeout: Some(0),
                ..Default::default()
            })
            .await
            .expect_err("zero");
        assert_eq!(err.to_string(), "timeout must be at least 1 second");
    }

    #[tokio::test]
    async fn mysql() {
        check::<MysqlSource>().await;
    }

    #[tokio::test]
    async fn postgres() {
        check::<PostgresSource>().await;
    }
}

mod test_list_tables_search_filter_returns_only_matches {
    use super::*;

    #[tokio::test]
    async fn postgres() {
        search::<PostgresSource>(
            Kind::Table,
            None,
            &[("order", &[Lists::Exactly(&["erp_orders", "order_items", "orders"])])],
        )
        .await;
    }

    #[tokio::test]
    async fn sqlite() {
        search::<SqliteSource>(
            Kind::Table,
            None,
            &[
                ("post", &[Lists::Exactly(&["post_tags", "posts", "posts_fts"])]),
                ("PoSt", &[Lists::Exactly(&["post_tags", "posts", "posts_fts"])]),
            ],
        )
        .await;
    }
}

mod test_list_tables_search_is_case_insensitive {
    use super::*;

    #[tokio::test]
    async fn mysql() {
        search::<MysqlSource>(
            Kind::Table,
            None,
            &[
                ("POST", &[Lists::SameAs(Some("post"))]),
                ("Post", &[Lists::SameAs(Some("post"))]),
                ("post", &[Lists::Containing("post")]),
            ],
        )
        .await;
    }

    #[tokio::test]
    async fn postgres() {
        search::<PostgresSource>(Kind::Table, None, &[("ORDER", &[Lists::SameAs(Some("order"))])]).await;
    }
}

mod test_list_tables_search_no_match_returns_empty {
    use super::*;

    #[tokio::test]
    async fn postgres() {
        search::<PostgresSource>(Kind::Table, None, &[("nonexistent_concept_xyz", NOTHING)]).await;
    }

    #[tokio::test]
    async fn sqlite() {
        search::<SqliteSource>(Kind::Table, None, &[("zzznosuch", NOTHING)]).await;
    }
}

mod test_list_tables_search_supports_wildcard_semantics {
    use super::*;

    #[tokio::test]
    async fn mysql() {
        search::<MysqlSource>(
            Kind::Table,
            None,
            &[
                ("post_", &[Lists::With(&["post_tags"])]),
                ("%post%", &[Lists::With(&["posts"])]),
            ],
        )
        .await;
    }

    #[tokio::test]
    async fn postgres() {
        search::<PostgresSource>(
            Kind::Table,
            None,
            &[("_rder", &[Lists::Exactly(&["erp_orders", "order_items", "orders"])])],
        )
        .await;
    }

    #[tokio::test]
    async fn sqlite() {
        search::<SqliteSource>(
            Kind::Table,
            None,
            &[("p_sts", &[Lists::With(&["posts"]), Lists::Without(&["post_tags"])])],
        )
        .await;
    }
}

mod test_list_tables_search_sql_meta_payloads_are_safe {
    use super::*;

    #[tokio::test]
    async fn postgres() {
        search::<PostgresSource>(
            Kind::Table,
            None,
            &[("'", NOTHING), (";", NOTHING), ("--", NOTHING), ("\\", NOTHING)],
        )
        .await;
    }

    #[tokio::test]
    async fn sqlite() {
        search::<SqliteSource>(Kind::Table, None, &[("'; DROP TABLE users; --", NOTHING)]).await;
    }
}

mod test_list_tables_search_paginates_filtered_results {
    use super::*;

    #[tokio::test]
    async fn mysql() {
        search::<MysqlSource>(
            Kind::Table,
            Some(1),
            &[(
                "post",
                &[
                    Lists::Containing("post"),
                    Lists::With(&["posts", "post_tags"]),
                    Lists::Distinct,
                ],
            )],
        )
        .await;
    }

    #[tokio::test]
    async fn postgres() {
        search::<PostgresSource>(
            Kind::Table,
            Some(2),
            &[("order", &[Lists::Exactly(&["erp_orders", "order_items", "orders"])])],
        )
        .await;
    }

    #[tokio::test]
    async fn sqlite() {
        search::<SqliteSource>(
            Kind::Table,
            Some(1),
            &[("post", &[Lists::Exactly(&["post_tags", "posts", "posts_fts"])])],
        )
        .await;
    }
}

mod test_list_views_search_filter_returns_only_matches {
    use super::*;

    #[tokio::test]
    async fn mysql() {
        search::<MysqlSource>(
            Kind::View,
            None,
            &[(
                "active",
                &[Lists::Exactly(&[
                    "active_orders",
                    "active_users",
                    "active_users_v2",
                    "active_users_with_check_cascaded",
                    "active_users_with_check_local",
                ])],
            )],
        )
        .await;
    }

    #[tokio::test]
    async fn postgres() {
        search::<PostgresSource>(
            Kind::View,
            None,
            &[("active", &[Lists::Exactly(&["active_orders", "active_users"])])],
        )
        .await;
    }
}

mod test_list_views_search_is_case_insensitive {
    use super::*;

    #[tokio::test]
    async fn mysql() {
        search::<MysqlSource>(Kind::View, None, &[("ActIvE", &[Lists::SameAs(Some("active"))])]).await;
    }

    #[tokio::test]
    async fn postgres() {
        search::<PostgresSource>(Kind::View, None, &[("ACTIVE", &[Lists::SameAs(Some("active"))])]).await;
    }
}

mod test_list_views_search_no_match_returns_empty {
    use super::*;

    #[tokio::test]
    async fn mysql() {
        search::<MysqlSource>(Kind::View, None, &[("nonexistent_view_xyz", NOTHING)]).await;
    }

    #[tokio::test]
    async fn postgres() {
        search::<PostgresSource>(Kind::View, None, &[("nonexistent_view_xyz", NOTHING)]).await;
    }
}

mod test_list_views_search_supports_wildcard_semantics {
    use super::*;

    #[tokio::test]
    async fn mysql() {
        search::<MysqlSource>(
            Kind::View,
            None,
            &[
                ("%users%", &[Lists::With(&["active_users"]), Lists::Containing("users")]),
                ("active\\_%", &[Lists::StartingWith("active_")]),
            ],
        )
        .await;
    }

    #[tokio::test]
    async fn postgres() {
        search::<PostgresSource>(
            Kind::View,
            None,
            &[
                ("active%users", &[Lists::Exactly(&["active_users"])]),
                ("a_chived", &[Lists::With(&["archived_orders"])]),
            ],
        )
        .await;
    }
}

mod test_list_views_search_sql_meta_payloads_are_safe {
    use super::*;

    #[tokio::test]
    async fn mysql() {
        search::<MysqlSource>(
            Kind::View,
            None,
            &[
                ("'", NOTHING),
                (";", NOTHING),
                ("--", NOTHING),
                ("`", NOTHING),
                ("\\", NOTHING),
                ("active'; DROP VIEW bad; --", NOTHING),
            ],
        )
        .await;
    }

    #[tokio::test]
    async fn postgres() {
        search::<PostgresSource>(
            Kind::View,
            None,
            &[("'", NOTHING), (";", NOTHING), ("--", NOTHING), ("\\", NOTHING)],
        )
        .await;
    }
}

mod test_list_views_search_paginates_filtered_results {
    use super::*;

    #[tokio::test]
    async fn postgres() {
        search::<PostgresSource>(Kind::View, Some(1), &[("active", &[])]).await;
    }
}

mod test_list_triggers_search_filter_returns_only_matches {
    use super::*;

    #[tokio::test]
    async fn mysql() {
        search::<MysqlSource>(
            Kind::Trigger,
            None,
            &[(
                "audit",
                &[Lists::Exactly(&[
                    "posts_audit_after_delete",
                    "posts_audit_after_insert",
                    "posts_audit_after_update",
                    "users_audit_after_insert",
                ])],
            )],
        )
        .await;
    }

    #[tokio::test]
    async fn postgres() {
        search::<PostgresSource>(
            Kind::Trigger,
            None,
            &[("audit", &[Lists::Exactly(&["orders_audit_trigger"])])],
        )
        .await;
    }

    #[tokio::test]
    async fn sqlite() {
        search::<SqliteSource>(Kind::Trigger, None, &[("audit", &[Lists::Exactly(AUDIT_TRIGGERS)])]).await;
    }
}

mod test_list_triggers_search_is_case_insensitive {
    use super::*;

    #[tokio::test]
    async fn mysql() {
        search::<MysqlSource>(Kind::Trigger, None, &[("AUDIT", &[Lists::SameAs(Some("audit"))])]).await;
    }

    #[tokio::test]
    async fn postgres() {
        search::<PostgresSource>(Kind::Trigger, None, &[("AUDIT", &[Lists::SameAs(Some("audit"))])]).await;
    }

    #[tokio::test]
    async fn sqlite() {
        search::<SqliteSource>(Kind::Trigger, None, &[("AUDIT", &[Lists::SameAs(Some("audit"))])]).await;
    }
}

mod test_list_triggers_search_no_match_returns_empty {
    use super::*;

    #[tokio::test]
    async fn mysql() {
        search::<MysqlSource>(Kind::Trigger, None, &[("nonexistent_trigger_xyz", NOTHING)]).await;
    }

    #[tokio::test]
    async fn postgres() {
        search::<PostgresSource>(Kind::Trigger, None, &[("nonexistent_trigger_xyz", NOTHING)]).await;
    }

    #[tokio::test]
    async fn sqlite() {
        search::<SqliteSource>(Kind::Trigger, None, &[("nonexistent_xyz", NOTHING)]).await;
    }
}

mod test_list_triggers_search_supports_wildcard_semantics {
    use super::*;

    #[tokio::test]
    async fn mysql() {
        search::<MysqlSource>(Kind::Trigger, None, &[("%audit%", &[Lists::SameAs(Some("audit"))])]).await;
    }

    #[tokio::test]
    async fn postgres() {
        search::<PostgresSource>(Kind::Trigger, None, &[("%audit%", &[Lists::SameAs(Some("audit"))])]).await;
    }

    #[tokio::test]
    async fn sqlite() {
        search::<SqliteSource>(Kind::Trigger, None, &[("%audit%", &[Lists::SameAs(Some("audit"))])]).await;
    }
}

mod test_list_triggers_search_sql_meta_payloads_are_safe {
    use super::*;

    #[tokio::test]
    async fn mysql() {
        search::<MysqlSource>(
            Kind::Trigger,
            None,
            &[
                ("'", NOTHING),
                (";", NOTHING),
                ("--", NOTHING),
                ("\\", NOTHING),
                ("`", NOTHING),
                ("/* */", NOTHING),
            ],
        )
        .await;
    }

    #[tokio::test]
    async fn postgres() {
        search::<PostgresSource>(
            Kind::Trigger,
            None,
            &[("'", NOTHING), (";", NOTHING), ("--", NOTHING), ("\\", NOTHING)],
        )
        .await;
    }

    #[tokio::test]
    async fn sqlite() {
        search::<SqliteSource>(
            Kind::Trigger,
            None,
            &[
                ("'", NOTHING),
                (";", NOTHING),
                ("--", NOTHING),
                ("\"", NOTHING),
                ("/* */", NOTHING),
                ("'; DROP TABLE users; --", NOTHING),
            ],
        )
        .await;
    }
}

mod test_list_triggers_search_paginates_filtered_results {
    use super::*;

    #[tokio::test]
    async fn mysql() {
        search::<MysqlSource>(Kind::Trigger, Some(2), &[("audit", &[])]).await;
    }

    #[tokio::test]
    async fn postgres() {
        search::<PostgresSource>(Kind::Trigger, Some(1), &[("before", &[])]).await;
    }

    #[tokio::test]
    async fn sqlite() {
        search::<SqliteSource>(Kind::Trigger, Some(2), &[("audit", &[Lists::Exactly(AUDIT_TRIGGERS)])]).await;
    }
}

mod test_list_functions_search_filter_returns_only_matches {
    use super::*;

    #[tokio::test]
    async fn mysql() {
        search::<MysqlSource>(
            Kind::Function,
            None,
            &[(
                "order",
                &[Lists::Exactly(&[
                    "calc_order_subtotal",
                    "calc_order_total",
                    "recalc_order_total_v2",
                ])],
            )],
        )
        .await;
    }

    #[tokio::test]
    async fn postgres() {
        search::<PostgresSource>(
            Kind::Function,
            None,
            &[(
                "calc_order",
                &[Lists::Exactly(&[
                    "calc_order_subtotal",
                    "calc_order_total",
                    "calc_order_total",
                ])],
            )],
        )
        .await;
    }
}

mod test_list_functions_search_is_case_insensitive {
    use super::*;

    #[tokio::test]
    async fn mysql() {
        search::<MysqlSource>(Kind::Function, None, &[("ORDER", &[Lists::SameAs(Some("order"))])]).await;
    }

    #[tokio::test]
    async fn postgres() {
        search::<PostgresSource>(
            Kind::Function,
            None,
            &[("CALC_ORDER", &[Lists::SameAs(Some("calc_order"))])],
        )
        .await;
    }
}

mod test_list_functions_search_no_match_returns_empty {
    use super::*;

    #[tokio::test]
    async fn mysql() {
        search::<MysqlSource>(Kind::Function, None, &[("nonexistent_function_xyz", NOTHING)]).await;
    }

    #[tokio::test]
    async fn postgres() {
        search::<PostgresSource>(Kind::Function, None, &[("nonexistent_function_xyz", NOTHING)]).await;
    }
}

mod test_list_functions_search_supports_wildcard_semantics {
    use super::*;

    #[tokio::test]
    async fn mysql() {
        search::<MysqlSource>(Kind::Function, None, &[("%order%", &[Lists::SameAs(Some("order"))])]).await;
    }

    #[tokio::test]
    async fn postgres() {
        search::<PostgresSource>(Kind::Function, None, &[("c_lc", &[Lists::Containing("calc")])]).await;
    }
}

mod test_list_functions_search_sql_meta_payloads_are_safe {
    use super::*;

    #[tokio::test]
    async fn mysql() {
        search::<MysqlSource>(
            Kind::Function,
            None,
            &[
                ("'", NOTHING),
                (";", NOTHING),
                ("--", NOTHING),
                ("\\", NOTHING),
                ("`", NOTHING),
                ("/* */", NOTHING),
                ("'; DROP FUNCTION calc_order_total; --", NOTHING),
            ],
        )
        .await;
    }

    #[tokio::test]
    async fn postgres() {
        search::<PostgresSource>(
            Kind::Function,
            None,
            &[("'", NOTHING), (";", NOTHING), ("--", NOTHING), ("\\", NOTHING)],
        )
        .await;
    }
}

mod test_list_functions_search_paginates_filtered_results {
    use super::*;

    #[tokio::test]
    async fn mysql() {
        search::<MysqlSource>(Kind::Function, Some(2), &[("order", &[])]).await;
    }

    #[tokio::test]
    async fn postgres() {
        search::<PostgresSource>(Kind::Function, Some(1), &[("calc_order", &[])]).await;
    }
}

mod test_list_procedures_search_filter_returns_only_matches {
    use super::*;

    #[tokio::test]
    async fn mysql() {
        search::<MysqlSource>(
            Kind::Procedure,
            None,
            &[(
                "archive",
                &[Lists::Exactly(&[
                    "archive_order",
                    "archive_order_history",
                    "archive_user",
                    "purge_order_archive",
                ])],
            )],
        )
        .await;
    }

    #[tokio::test]
    async fn postgres() {
        search::<PostgresSource>(
            Kind::Procedure,
            None,
            &[(
                "archive_order",
                &[Lists::Exactly(&[
                    "archive_order",
                    "archive_order_history",
                    "archive_order_history",
                ])],
            )],
        )
        .await;
    }
}

mod test_list_procedures_search_is_case_insensitive {
    use super::*;

    #[tokio::test]
    async fn mysql() {
        search::<MysqlSource>(Kind::Procedure, None, &[("ArChIvE", &[Lists::SameAs(Some("archive"))])]).await;
    }

    #[tokio::test]
    async fn postgres() {
        search::<PostgresSource>(
            Kind::Procedure,
            None,
            &[("ARCHIVE_ORDER", &[Lists::SameAs(Some("archive_order"))])],
        )
        .await;
    }
}

mod test_list_procedures_search_no_match_returns_empty {
    use super::*;

    #[tokio::test]
    async fn mysql() {
        search::<MysqlSource>(Kind::Procedure, None, &[("nonexistent_proc_xyz", NOTHING)]).await;
    }

    #[tokio::test]
    async fn postgres() {
        search::<PostgresSource>(Kind::Procedure, None, &[("nonexistent_procedure_xyz", NOTHING)]).await;
    }
}

mod test_list_procedures_search_supports_wildcard_semantics {
    use super::*;

    #[tokio::test]
    async fn mysql() {
        search::<MysqlSource>(
            Kind::Procedure,
            None,
            &[
                ("archive_user", &[Lists::With(&["archive_user"])]),
                ("%", &[Lists::SameAs(None)]),
            ],
        )
        .await;
    }

    #[tokio::test]
    async fn postgres() {
        search::<PostgresSource>(Kind::Procedure, None, &[("a_chive", &[Lists::Containing("archive")])]).await;
    }
}

mod test_list_procedures_search_sql_meta_payloads_are_safe {
    use super::*;

    #[tokio::test]
    async fn mysql() {
        search::<MysqlSource>(
            Kind::Procedure,
            None,
            &[
                ("'", NOTHING),
                (";", NOTHING),
                ("--", NOTHING),
                ("`", NOTHING),
                ("\\", NOTHING),
                ("archive'; DROP PROCEDURE bad; --", NOTHING),
            ],
        )
        .await;
    }

    #[tokio::test]
    async fn postgres() {
        search::<PostgresSource>(
            Kind::Procedure,
            None,
            &[("'", NOTHING), (";", NOTHING), ("--", NOTHING), ("\\", NOTHING)],
        )
        .await;
    }
}

mod test_list_procedures_search_paginates_filtered_results {
    use super::*;

    #[tokio::test]
    async fn postgres() {
        search::<PostgresSource>(Kind::Procedure, Some(1), &[("archive_order", &[])]).await;
    }
}

mod test_list_materialized_views_search_filter_returns_only_matches {
    use super::*;

    #[tokio::test]
    async fn postgres() {
        search::<PostgresSource>(
            Kind::MaterializedView,
            None,
            &[(
                "orders",
                &[Lists::Exactly(&[
                    "mv_archived_orders",
                    "mv_orders_by_region",
                    "mv_recent_orders",
                ])],
            )],
        )
        .await;
    }
}

mod test_list_materialized_views_search_is_case_insensitive {
    use super::*;

    #[tokio::test]
    async fn postgres() {
        search::<PostgresSource>(
            Kind::MaterializedView,
            None,
            &[("ORDERS", &[Lists::SameAs(Some("orders"))])],
        )
        .await;
    }
}

mod test_list_materialized_views_search_no_match_returns_empty {
    use super::*;

    #[tokio::test]
    async fn postgres() {
        search::<PostgresSource>(Kind::MaterializedView, None, &[("zzznomatchxyz", NOTHING)]).await;
    }
}

mod test_list_materialized_views_search_supports_wildcard_semantics {
    use super::*;

    #[tokio::test]
    async fn postgres() {
        search::<PostgresSource>(
            Kind::MaterializedView,
            None,
            &[
                ("mv_orders%region", &[Lists::Exactly(&["mv_orders_by_region"])]),
                ("mv_or_ers_by_region", &[Lists::With(&["mv_orders_by_region"])]),
            ],
        )
        .await;
    }
}

mod test_list_materialized_views_search_sql_meta_payloads_are_safe {
    use super::*;

    #[tokio::test]
    async fn postgres() {
        search::<PostgresSource>(
            Kind::MaterializedView,
            None,
            &[("'", NOTHING), (";", NOTHING), ("--", NOTHING), ("\\", NOTHING)],
        )
        .await;
    }
}

mod test_list_materialized_views_search_paginates_filtered_results {
    use super::*;

    #[tokio::test]
    async fn postgres() {
        search::<PostgresSource>(Kind::MaterializedView, Some(1), &[("orders", &[])]).await;
    }
}
