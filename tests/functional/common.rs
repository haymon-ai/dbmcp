//! Calls, fixtures and checks the backend suites share, written once against [`Backend`].
//!
//! A check is a generic `async fn` named as the test it backs; [`shared_tests`]
//! gives each suite one `#[tokio::test]` per check.
#![allow(dead_code, reason = "each suite runs a part of the checks")]

use dbmcp_backend::ToolError;
use dbmcp_miniglob::{Segment, parse};
use dbmcp_policy::{Privacy, Process};
use dbmcp_source::listing::Cursor;
use dbmcp_source::types::{
    Detail, ExplainRequest, ExplainResponse, ListObjectsResponse, ReadRequest, ReadResponse, WriteResponse,
};
use dbmcp_source::{Mode, Timeout};
use dbmcp_types::{database, privacy};
use indexmap::IndexMap;
use serde_json::Value;

pub const PRIVACY_TEST_KEY: &str = "0123456789abcdef0123456789abcdef";

/// The object kinds of every backend; a suite lists only the ones its backend has.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Table,
    View,
    MaterializedView,
    Trigger,
    Function,
    Procedure,
    Database,
}

/// An `objects` request in the form every backend shares.
#[derive(Debug, Default)]
pub struct Listing {
    pub kind: Kind,
    pub search: Option<String>,
    pub detail: Detail,
    pub cursor: Option<Cursor>,
}

/// The tools of a source, called in its default database.
pub trait Backend {
    async fn page(&self, request: ReadRequest) -> Result<ReadResponse, ToolError>;

    async fn write(&self, sql: &str) -> Result<WriteResponse, ToolError>;

    async fn explain(&self, request: ExplainRequest) -> Result<ExplainResponse, ToolError>;

    async fn objects(&self, request: Listing) -> Result<ListObjectsResponse, ToolError>;

    async fn read(&self, sql: &str) -> Result<ReadResponse, ToolError> {
        let query = sql.into();
        self.page(ReadRequest {
            query,
            ..Default::default()
        })
        .await
    }
}

/// A source whose calls name the database `.1`; for the backends that have several.
#[derive(Debug)]
pub struct In<'a, S>(pub &'a S, pub &'a str);

/// Builds the sources of one backend over the seeded database.
pub trait Fixture: Backend + Sized {
    /// Settings that reach the seeded database; `SQLite` is always pinned.
    fn config(readonly: bool, pinned: bool) -> database::Config;

    fn build(config: &database::Config, privacy: Privacy, mode: Mode) -> Self;

    /// The rules of [`source_with_rules`].
    fn rules() -> Vec<privacy::ColumnRule>;

    /// A read of five rows that fails at the fourth.
    const LATE_ERROR: &'static str;
}

/// What only the backends with a server have.
pub trait Server: Fixture {
    /// A read that runs far longer than any test timeout, tagged by `marker`.
    fn slow_sql(marker: &str) -> String;

    /// Polls a second connection until no statement tagged `marker` runs.
    async fn assert_statement_gone(marker: &str);
}

pub fn built_privacy(config: Option<&privacy::Config>) -> Privacy {
    let process = Process::new(config).expect("process builds");
    Privacy::new(&process, config).expect("privacy builds")
}

/// Builds the source with the mode `serve` derives from `database` and `privacy`.
pub fn new_source<B: Fixture>(database: &database::Config, privacy: Privacy) -> B {
    let mode = Mode {
        readonly: database.readonly,
        pinned: database.name.is_some(),
        rules: privacy.ruled().is_some(),
        masking: privacy.masks(),
        timeout: Timeout::offered(database.query_timeout, database.max_query_timeout),
    };
    B::build(database, privacy, mode)
}

pub fn source_with<B: Fixture>(database: &database::Config) -> B {
    new_source(database, Privacy::default())
}

pub fn source<B: Fixture>(readonly: bool, pinned: bool, page_size: u16) -> B {
    source_with(&database::Config {
        page_size,
        ..B::config(readonly, pinned)
    })
}

pub fn single_connection_config<B: Fixture>(query_timeout: u64) -> database::Config {
    database::Config {
        query_timeout,
        max_pool_size: 1,
        connection_timeout: Some(5),
        ..B::config(false, true)
    }
}

pub fn single_connection_source<B: Fixture>(query_timeout: u64) -> B {
    source_with(&single_connection_config::<B>(query_timeout))
}

pub fn replace_privacy(on: bool) -> Option<privacy::Config> {
    on.then(|| privacy::Config {
        operator: privacy::Operator::Replace,
        ..privacy::Config::default()
    })
}

pub fn source_with_redaction<B: Fixture>(redact_privacy: bool) -> B {
    new_source(
        &B::config(false, true),
        built_privacy(replace_privacy(redact_privacy).as_ref()),
    )
}

pub fn source_with_operator<B: Fixture>(operator: privacy::Operator) -> B {
    new_source(
        &B::config(false, true),
        built_privacy(Some(&privacy::Config {
            operator,
            key: (operator == privacy::Operator::Hash).then(|| PRIVACY_TEST_KEY.into()),
            ..privacy::Config::default()
        })),
    )
}

pub fn source_with_caps<B: Fixture>(max_cell_chars: usize, max_response_chars: usize, redact_privacy: bool) -> B {
    new_source(
        &database::Config {
            max_cell_chars,
            max_response_chars,
            ..B::config(false, true)
        },
        built_privacy(replace_privacy(redact_privacy).as_ref()),
    )
}

/// A source under `rules`, with the test key.
pub fn ruled_with<B: Fixture>(database: &database::Config, rules: Vec<privacy::ColumnRule>) -> B {
    new_source(
        database,
        built_privacy(Some(&privacy::Config {
            key: Some(PRIVACY_TEST_KEY.into()),
            rules: privacy::Rules::new(rules),
            ..privacy::Config::default()
        })),
    )
}

/// A read-write source under the backend's standard rules.
pub fn source_with_rules<B: Fixture>(page_size: u16) -> B {
    let database = database::Config {
        page_size,
        ..B::config(false, true)
    };
    ruled_with(&database, B::rules())
}

/// Parses a `catalog.schema.table.column` key that may hold `*`.
pub fn glob_key(text: &str) -> [Segment; 4] {
    parse(text, '.')
        .expect("valid key")
        .remove(0)
        .try_into()
        .expect("four segments")
}

pub fn is_email_token(value: &Value) -> bool {
    value.as_str().is_some_and(|v| v.starts_with("<EMAIL_ADDRESS_"))
}

pub fn keys(row: &Value) -> Vec<&str> {
    row.as_object()
        .expect("row object")
        .keys()
        .map(String::as_str)
        .collect()
}

pub async fn read_ok(source: &impl Backend, sql: &str) -> ReadResponse {
    let read = source.read(sql).await;
    read.unwrap_or_else(|error| panic!("{sql}: {error}"))
}

/// The first page of `sql`.
pub async fn rows(source: &impl Backend, sql: &str) -> Vec<Value> {
    read_ok(source, sql).await.rows
}

pub async fn try_read(source: &impl Backend, sql: &str) -> Result<ReadResponse, ToolError> {
    source.read(sql).await
}

/// The message `read` refuses `sql` with.
pub async fn read_err(source: &impl Backend, sql: &str) -> String {
    match source.read(sql).await {
        Ok(response) => panic!("{sql}: expected an error, got {:?}", response.rows),
        Err(error) => error.to_string(),
    }
}

pub async fn write_ok(source: &impl Backend, sql: &str) -> WriteResponse {
    let written = source.write(sql).await;
    written.unwrap_or_else(|error| panic!("{sql}: {error}"))
}

pub async fn try_write(source: &impl Backend, sql: &str) -> Result<WriteResponse, ToolError> {
    source.write(sql).await
}

/// The message `write` refuses `sql` with.
pub async fn write_err(source: &impl Backend, sql: &str) -> String {
    match source.write(sql).await {
        Ok(response) => panic!("{sql}: expected an error, got {response:?}"),
        Err(error) => error.to_string(),
    }
}

/// The plan rows of a plain `explain`.
pub async fn explain_ok(source: &impl Backend, sql: &str) -> Vec<Value> {
    let explained = try_explain(source, sql).await;
    explained.unwrap_or_else(|error| panic!("{sql}: {error}")).rows
}

pub async fn try_explain(source: &impl Backend, sql: &str) -> Result<ExplainResponse, ToolError> {
    let query = sql.into();
    let request = ExplainRequest {
        query,
        ..Default::default()
    };
    source.explain(request).await
}

/// The plan rows of an `explain` that runs the statement.
pub async fn analyze_ok(source: &impl Backend, sql: &str) -> Vec<Value> {
    let explained = try_analyze(source, sql).await;
    explained.unwrap_or_else(|error| panic!("{sql}: {error}")).rows
}

pub async fn try_analyze(source: &impl Backend, sql: &str) -> Result<ExplainResponse, ToolError> {
    let query = sql.into();
    let request = ExplainRequest {
        query,
        analyze: true,
        ..Default::default()
    };
    source.explain(request).await
}

pub async fn listed(source: &impl Backend, request: Listing) -> ListObjectsResponse {
    let context = format!("{request:?}");
    let listed = source.objects(request).await;
    listed.unwrap_or_else(|error| panic!("{context}: {error}"))
}

pub async fn try_list(source: &impl Backend, request: Listing) -> Result<ListObjectsResponse, ToolError> {
    source.objects(request).await
}

/// The first page of names.
pub async fn names(source: &impl Backend, kind: Kind, search: Option<&str>) -> Vec<String> {
    let request = Listing {
        kind,
        search: search.map(str::to_owned),
        ..Default::default()
    };
    listed(source, request).await.objects.into_brief().expect("names")
}

/// The first page of metadata, keyed by name.
pub async fn details(source: &impl Backend, kind: Kind, search: Option<&str>) -> IndexMap<String, Value> {
    let request = Listing {
        kind,
        search: search.map(str::to_owned),
        detail: Detail::Full,
        ..Default::default()
    };
    let objects = listed(source, request).await.objects;
    objects.as_detailed().expect("metadata").clone()
}

/// Collects every page; `page` returns the items of the page at the cursor and the next cursor.
pub async fn paginate<T, P>(mut page: impl FnMut(Option<Cursor>) -> P) -> Vec<T>
where
    P: Future<Output = (Vec<T>, Option<Cursor>)>,
{
    let mut all = Vec::new();
    let mut cursor = None;
    loop {
        let (items, next) = page(cursor).await;
        all.extend(items);
        if next.is_none() {
            return all;
        }
        cursor = next;
    }
}

/// The rows of every page of `sql`.
pub async fn all_rows(source: &impl Backend, sql: &str) -> Vec<Value> {
    paginate(async |cursor| {
        let request = ReadRequest {
            query: sql.into(),
            cursor,
            ..Default::default()
        };
        let read = source.page(request).await;
        let page = read.unwrap_or_else(|error| panic!("{sql}: {error}"));
        (page.rows, page.next_cursor)
    })
    .await
}

/// The names on each page, in page order.
pub async fn name_pages(source: &impl Backend, kind: Kind, search: Option<&str>) -> Vec<Vec<String>> {
    paginate(async |cursor| {
        let request = Listing {
            kind,
            search: search.map(str::to_owned),
            cursor,
            ..Default::default()
        };
        let page = listed(source, request).await;
        (vec![page.objects.into_brief().expect("names")], page.next_cursor)
    })
    .await
}

/// The names on every page.
pub async fn all_names(source: &impl Backend, kind: Kind, search: Option<&str>) -> Vec<String> {
    name_pages(source, kind, search).await.concat()
}

/// The names that key the metadata on each page, in page order.
pub async fn detail_pages(source: &impl Backend, kind: Kind, search: Option<&str>) -> Vec<Vec<String>> {
    paginate(async |cursor| {
        let request = Listing {
            kind,
            search: search.map(str::to_owned),
            detail: Detail::Full,
            cursor,
        };
        let page = listed(source, request).await;
        let objects = page.objects.as_detailed().expect("metadata");
        (vec![objects.keys().cloned().collect()], page.next_cursor)
    })
    .await
}

/// Asserts that `result` is a timeout and the pool serves `SELECT 1` again.
pub async fn assert_timed_out<B: Server, T>(source: &B, result: Result<T, ToolError>, marker: &str) {
    let err = result.map(|_| ()).expect_err("statement times out");
    assert!(
        err.to_string().contains("timed out"),
        "Expected timeout message, got: {err}"
    );
    B::assert_statement_gone(marker).await;
    read_ok(source, "SELECT 1 AS one").await;
}

/// Collected ids of `query` paged two rows at a time.
pub async fn collect_paged_ids<B: Fixture>(query: &str) -> Vec<i64> {
    let source = source::<B>(false, true, 2);
    let rows = all_rows(&source, query).await;
    rows.iter()
        .map(|row| row["id"].as_i64().expect("id is integer"))
        .collect()
}

/// Pages through `query`, whose two output columns are both named `id`.
pub async fn assert_duplicate_names_page<B: Fixture>(query: &str) {
    let source = source::<B>(false, true, 2);
    let rows = all_rows(&source, query).await;
    assert_eq!(rows.len(), 3, "input = {query:?}");
    for row in &rows {
        let keys: Vec<&String> = row.as_object().expect("row is an object").keys().collect();
        assert_eq!(keys, ["id"], "input = {query:?}");
    }
}

pub async fn ruled_read(source: &impl Backend, query: &str) -> Result<Vec<Value>, ToolError> {
    source.read(query).await.map(|response| response.rows)
}

pub async fn ruled_refusal(source: &impl Backend, query: &str) -> String {
    ruled_read(source, query).await.expect_err(query).to_string()
}

pub async fn ruled_write_refusal(source: &impl Backend, query: &str) -> String {
    try_write(source, query).await.expect_err(query).to_string()
}

pub async fn ruled_insert_id(source: &impl Backend, query: &str) -> Option<u64> {
    try_write(source, query).await.expect(query).last_insert_id
}

pub async fn ruled_write(source: &impl Backend, query: &str) -> Result<u64, ToolError> {
    try_write(source, query).await.map(|response| response.rows_affected)
}

pub async fn count_id(source: &impl Backend, table: &str, id: i64) -> Value {
    let query = format!("SELECT count(*) AS n FROM {table} WHERE id = {id}");
    ruled_read(source, &query).await.expect(&query)[0]["n"].clone()
}

pub async fn stored_token(source: &impl Backend, table: &str, id: i64) -> Value {
    let query = format!("SELECT email FROM {table} WHERE id = {id}");
    ruled_read(source, &query).await.expect(&query)[0]["email"].clone()
}

pub async fn masked_rows(source: &impl Backend, table: &str, column: &str) -> Vec<Value> {
    let query = format!("SELECT {column} FROM {table} ORDER BY id");
    let rows = ruled_read(source, &query).await.expect(&query);
    rows.into_iter().map(|row| row[column].clone()).collect()
}

pub async fn count_parent(source: &impl Backend, k: &str) -> Value {
    let query = format!("SELECT count(*) AS n FROM policy_cascade_parent WHERE k = '{k}'");
    ruled_read(source, &query).await.expect(&query)[0]["n"].clone()
}

pub async fn stored_k(source: &impl Backend, table: &str) -> Value {
    let query = format!("SELECT k FROM {table} WHERE id = 1");
    let token = ruled_read(source, &query).await.expect(&query)[0]["k"].clone();
    assert!(is_email_token(&token), "{token}");
    token
}

/// Whether `key` appears in any object at any depth of `value`.
pub fn has_key(value: &Value, key: &str) -> bool {
    match value {
        Value::Object(map) => map.contains_key(key) || map.values().any(|v| has_key(v, key)),
        Value::Array(items) => items.iter().any(|v| has_key(v, key)),
        _ => false,
    }
}

/// Generates one `#[tokio::test]` per check of this module, under the check's name.
macro_rules! shared_tests {
    ($backend:ty, $($name:ident $(($($argument:expr),* $(,)?))?),* $(,)?) => {$(
        #[tokio::test]
        async fn $name() {
            $crate::common::$name::<$backend>($($($argument),*)?).await;
        }
    )*};
}
pub(crate) use shared_tests;

/// What one search of [`search`] lists.
pub enum Lists {
    /// These names and no others, in this order.
    Exactly(&'static [&'static str]),
    /// Each of these names.
    With(&'static [&'static str]),
    /// None of these names.
    Without(&'static [&'static str]),
    /// One name or more, each with this text in it.
    Containing(&'static str),
    /// One name or more, each with this text at its start.
    StartingWith(&'static str),
    /// The names this other search lists; `None` is no search.
    SameAs(Option<&'static str>),
    /// No name twice.
    Distinct,
}

/// No name.
pub const NOTHING: &[Lists] = &[Lists::Exactly(&[])];

/// Generates one `#[tokio::test]` per row; each row is a call of [`search`].
macro_rules! search_tests {
    ($backend:ty, $(($name:ident, $kind:expr, $page_size:expr, $rows:expr $(,)?)),* $(,)?) => {$(
        #[tokio::test]
        async fn $name() {
            $crate::common::search::<$backend>($kind, $page_size, $rows).await;
        }
    )*};
}
pub(crate) use search_tests;

/// Lists the objects of one kind for each search and compares the names with the row.
///
/// With a page size, the pages of that size must also join to the names of the single page.
pub async fn search<B: Fixture>(kind: Kind, page_size: Option<u16>, rows: &[(&str, &[Lists])]) {
    let source = source::<B>(true, true, database::Config::DEFAULT_PAGE_SIZE);
    for &(search, expected) in rows {
        let request = Listing {
            kind,
            search: Some(search.into()),
            ..Default::default()
        };
        let response = try_list(&source, request)
            .await
            .unwrap_or_else(|error| panic!("search {search:?} must not fail: {error:?}"));
        let listed = response.objects.as_brief().expect("brief names");
        if listed.is_empty() {
            assert!(response.next_cursor.is_none(), "search {search:?} lists nothing");
        }
        if let Some(size) = page_size {
            let chunks = name_pages(&self::source::<B>(false, true, size), kind, Some(search)).await;
            for chunk in &chunks {
                assert!(
                    chunk.len() <= usize::from(size),
                    "page exceeds the page size: {chunk:?}"
                );
            }
            assert_eq!(
                chunks.concat(),
                listed,
                "search {search:?}: pages must equal the single page"
            );
        }
        for expectation in expected {
            match *expectation {
                Lists::Exactly(names) => assert_eq!(listed, names, "search {search:?}"),
                Lists::With(names) => {
                    for name in names {
                        assert!(
                            listed.iter().any(|n| n == name),
                            "search {search:?} must list {name}: {listed:?}"
                        );
                    }
                }
                Lists::Without(names) => {
                    for name in names {
                        assert!(
                            !listed.iter().any(|n| n == name),
                            "search {search:?} must not list {name}: {listed:?}"
                        );
                    }
                }
                Lists::Containing(text) => {
                    assert!(!listed.is_empty(), "search {search:?} must list a name");
                    assert!(
                        listed.iter().all(|n| n.contains(text)),
                        "search {search:?} must list only names with {text:?}: {listed:?}"
                    );
                }
                Lists::StartingWith(text) => {
                    assert!(!listed.is_empty(), "search {search:?} must list a name");
                    assert!(
                        listed.iter().all(|n| n.starts_with(text)),
                        "search {search:?} must list only names that start with {text:?}: {listed:?}"
                    );
                }
                Lists::SameAs(other) => {
                    assert_eq!(
                        listed,
                        names(&source, kind, other).await,
                        "search {search:?} must list what {other:?} lists"
                    );
                }
                Lists::Distinct => {
                    let mut unique = listed.to_vec();
                    unique.sort();
                    unique.dedup();
                    assert_eq!(
                        unique.len(),
                        listed.len(),
                        "search {search:?} lists a name twice: {listed:?}"
                    );
                }
            }
        }
    }
    let tables = names(&source, Kind::Table, Some("users")).await;
    assert!(
        tables.iter().any(|name| name == "users"),
        "a search must not change the database: {tables:?}"
    );
}

pub async fn test_write_query_insert_and_verify<B: Fixture>() {
    let source = source::<B>(false, true, database::Config::DEFAULT_PAGE_SIZE);

    write_ok(
        &source,
        "INSERT INTO users (name, email) VALUES ('WriteTest', 'write@test.com')",
    )
    .await;

    let rows = rows(&source, "SELECT name FROM users WHERE email = 'write@test.com'").await;
    let arr = &rows;
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["name"], "WriteTest");

    write_ok(&source, "DELETE FROM users WHERE email = 'write@test.com'").await;
}

pub async fn test_write_query_invalid_sql<B: Fixture>() {
    let source = source::<B>(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = try_write(&source, "NOT VALID SQL AT ALL").await;
    assert!(response.is_err(), "Expected error for invalid SQL in write_query");
}

pub async fn test_write_query_delete<B: Fixture>() {
    let source = source::<B>(false, true, database::Config::DEFAULT_PAGE_SIZE);

    write_ok(
        &source,
        "INSERT INTO users (name, email) VALUES ('Deletable', 'delete@test.com')",
    )
    .await;

    write_ok(&source, "DELETE FROM users WHERE email = 'delete@test.com'").await;

    let rows = rows(&source, "SELECT * FROM users WHERE email = 'delete@test.com'").await;
    let arr = &rows;
    assert!(arr.is_empty(), "Row should be deleted");
}

pub async fn write_query_redacts_when_enabled<B: Fixture>() {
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

pub async fn write_query_response_cap_counts_returned_rows_it_drops<B: Fixture>() {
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

pub async fn test_write_query_update<B: Fixture>() {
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
    let arr = &rows;
    assert_eq!(arr[0]["name"], "After");

    write_ok(&source, "DELETE FROM users WHERE email = 'update@test.com'").await;
}

pub async fn test_explain_query_select<B: Fixture>() {
    let source = source::<B>(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = explain_ok(&source, "SELECT * FROM users").await;
    let plan = &response;
    assert!(!plan.is_empty(), "Expected non-empty execution plan");
}

pub async fn test_executes_sql<B: Fixture>() {
    let source = source::<B>(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = rows(&source, "SELECT * FROM users ORDER BY id").await;
    assert_eq!(response.len(), 3, "Expected 3 users, got {}", response.len());
}

pub async fn test_read_query_with_comments<B: Fixture>() {
    let source = source::<B>(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = rows(&source, "/* fetch users */ SELECT * FROM users ORDER BY id").await;
    let rows = &response;
    assert_eq!(rows.len(), 3, "Comment-prefixed SELECT should work");
}

pub async fn test_read_query_with_line_comment<B: Fixture>() {
    let source = source::<B>(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = rows(&source, "-- get users\nSELECT * FROM users ORDER BY id").await;
    let rows = &response;
    assert_eq!(rows.len(), 3, "Line-comment prefixed SELECT should work");
}

pub async fn test_executes_sql_cross_database<B: Fixture>()
where
    for<'a> In<'a, B>: Backend,
{
    let source = source::<B>(false, false, database::Config::DEFAULT_PAGE_SIZE);

    let response = rows(&In(&source, "analytics"), "SELECT * FROM events ORDER BY id").await;
    assert_eq!(response.len(), 2, "Expected 2 events, got {}", response.len());
}

pub async fn test_explain_query_timeout_above_cap_is_rejected<B: Fixture>() {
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

pub async fn test_server_timeout_stops_slow_read<B: Server>() {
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

pub async fn test_explain_query_analyze_write_blocked<B: Fixture>() {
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

pub async fn test_explain_query_invalid_query<B: Fixture>() {
    let source = source::<B>(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = try_explain(&source, "NOT VALID SQL AT ALL").await;
    assert!(response.is_err(), "Expected error for invalid SQL");
}

pub async fn test_read_query_explain_select_allowed<B: Fixture>() {
    let source = source::<B>(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = rows(&source, "EXPLAIN SELECT * FROM users").await;
    assert!(!response.is_empty(), "Expected a query plan");
}

pub async fn test_write_query_cross_database<B: Fixture>()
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
    let arr = &rows;
    assert!(!arr.is_empty(), "Cross-database write should persist");

    write_ok(
        &In(&source, "analytics"),
        "DELETE FROM events WHERE name = 'cross_test'",
    )
    .await;
}

pub async fn test_read_query_null_values<B: Fixture>() {
    let source = source::<B>(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let response = rows(
        &source,
        "SELECT name, tax_id FROM users WHERE email = 'bob@example.com'",
    )
    .await;
    let rows = &response;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get("tax_id"), Some(&Value::Null));
}

pub async fn test_explain_query_cross_database<B: Fixture>()
where
    for<'a> In<'a, B>: Backend,
{
    let source = source::<B>(false, false, database::Config::DEFAULT_PAGE_SIZE);

    let response = explain_ok(&In(&source, "analytics"), "SELECT * FROM events").await;
    let plan = &response;
    assert!(!plan.is_empty(), "EXPLAIN should work cross-database");
}

pub async fn test_read_query_pagination_traverses_pages<B: Fixture>() {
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

pub async fn test_read_query_pagination_empty_result_no_next_cursor<B: Fixture>() {
    let source = source::<B>(false, true, 2);
    let response = read_ok(&source, "SELECT id FROM users WHERE id = -1").await;
    assert!(&response.rows.is_empty());
    assert!(response.next_cursor.is_none());
}

pub async fn read_query_redacts_email_when_enabled<B: Fixture>() {
    let source = source_with_redaction::<B>(true);
    let rows = rows(&source, "SELECT 'ping me at jane.doe@example.com' AS msg").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["msg"], "ping me at <EMAIL_ADDRESS>");
}

pub async fn read_query_unchanged_when_disabled<B: Fixture>() {
    let source = source_with_redaction::<B>(false);
    let rows = rows(&source, "SELECT 'ping me at jane.doe@example.com' AS msg").await;
    assert_eq!(rows[0]["msg"], "ping me at jane.doe@example.com");
}

pub async fn read_query_applies_each_operator<B: Fixture>() {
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

pub async fn read_query_cuts_long_cells_and_reports_truncation<B: Fixture>() {
    let source = source_with_caps::<B>(4, 0, false);
    let response = read_ok(&source, "SELECT 'abcdefghij' AS s").await;
    assert_eq!(response.rows[0]["s"], "abcd…[truncated, 10 chars total]");
    assert!(response.truncation.truncated);
    assert_eq!(response.truncation.hint, Some(dbmcp_source::truncate::HINT));
}

pub async fn read_query_response_cap_defers_dropped_rows_to_the_next_page<B: Fixture>() {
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

pub async fn read_query_redacts_before_cutting<B: Fixture>() {
    let source = source_with_caps::<B>(14, 0, true);
    let response = rows(&source, "SELECT 'contact jane.doe@example.com now' AS msg").await;
    let msg = response[0]["msg"].as_str().expect("msg is text");
    assert_eq!(msg, "contact <EMAIL…[truncated, 27 chars total]");
}

pub async fn read_query_default_caps_leave_small_results_unchanged<B: Fixture>() {
    let source = source::<B>(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let response = read_ok(&source, "SELECT 'abc' AS s").await;
    assert_eq!(response.rows[0]["s"], "abc");
    assert!(!response.truncation.truncated);
    assert!(response.truncation.hint.is_none());
}

pub async fn test_read_query_pagination_keeps_order_by_desc_when_merged<B: Fixture>() {
    let ids = collect_paged_ids::<B>("SELECT id FROM users ORDER BY id DESC").await;
    assert_eq!(ids, vec![3, 2, 1]);
}

pub async fn test_read_query_pagination_duplicate_names_when_merged<B: Fixture>() {
    assert_duplicate_names_page::<B>("SELECT id, name AS id FROM users ORDER BY users.id").await;
}

pub async fn test_read_query_pagination_late_error_spares_merged_first_page<B: Fixture>() {
    let source = source::<B>(false, true, 2);
    let response = read_ok(&source, &format!("{} LIMIT 100", B::LATE_ERROR)).await;
    assert_eq!(response.rows.len(), 2);
    assert!(response.next_cursor.is_some());
}

pub async fn read_query_keys_follow_select_order<B: Fixture>() {
    let rows = ruled_read(
        &source::<B>(true, true, database::Config::DEFAULT_PAGE_SIZE),
        "SELECT 3 AS c, 1 AS a, 2 AS b",
    )
    .await
    .expect("read");
    assert_eq!(keys(&rows[0]), ["c", "a", "b"]);
}

pub async fn test_lists_tables<B: Fixture>() {
    let source = source::<B>(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let tables = names(&source, Kind::Table, None).await;

    for expected in ["users", "posts", "tags", "post_tags"] {
        assert!(
            tables.iter().any(|t| t == expected),
            "Missing '{expected}' in: {tables:?}"
        );
    }
}

pub async fn test_lists_tables_cross_database<B: Fixture>()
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

pub async fn test_list_tables_omitted_database_falls_back_to_default<B: Fixture>() {
    let source = source::<B>(false, true, database::Config::DEFAULT_PAGE_SIZE);

    let tables = names(&source, Kind::Table, None).await;
    assert!(
        tables.iter().any(|t| t == "users"),
        "expected default-database tables, got {tables:?}",
    );
}

pub async fn test_list_tables_pagination_traverses_pages<B: Fixture>() {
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

pub async fn test_list_tables_respects_configured_page_size<B: Fixture>() {
    let source = source::<B>(false, true, 2);
    let first = listed(&source, Listing::default()).await;
    assert_eq!(first.objects.len(), 2, "configured page_size=2 must cap page 1");
    assert!(
        first.next_cursor.is_some(),
        "page 1 must emit nextCursor when total > page_size"
    );
}

pub async fn test_list_tables_detailed_with_search_only_fetches_filtered_subset<B: Fixture>(
    search: &str,
    tables: &[&str],
) {
    let source = source::<B>(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let objects = details(&source, Kind::Table, Some(search)).await;
    let names: Vec<_> = objects.keys().cloned().collect();
    assert_eq!(names, tables, "detailed search must return only filtered subset");
}

pub async fn test_list_tables_detailed_values_have_no_redundant_name_field<B: Fixture>(search: &str) {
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

pub async fn test_list_tables_detailed_paginates<B: Fixture>(search: &str, tables: &[&str]) {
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

pub async fn test_list_tables_detailed_key_order_matches_brief_order<B: Fixture>(search: &str) {
    let source = source::<B>(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let brief = names(&source, Kind::Table, Some(search)).await;
    let detailed = details(&source, Kind::Table, Some(search)).await;
    let detailed_keys: Vec<String> = detailed.keys().cloned().collect();
    assert_eq!(brief, detailed_keys, "detailed key order must match brief string order");
}

pub async fn test_list_views_returns_seeded_views<B: Fixture>() {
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

pub async fn test_list_views_excludes_base_tables<B: Fixture>() {
    let source = source::<B>(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let names = names(&source, Kind::View, None).await;
    for table in ["users", "posts", "tags", "post_tags", "temporal"] {
        assert!(
            !names.contains(&table.to_string()),
            "base table `{table}` must not appear in listViews, got {names:?}"
        );
    }
}

pub async fn test_list_views_empty_for_view_less_database<B: Fixture>()
where
    for<'a> In<'a, B>: Backend,
{
    let source = source::<B>(true, false, database::Config::DEFAULT_PAGE_SIZE);
    let response = listed(
        &In(&source, "analytics"),
        Listing {
            kind: Kind::View,
            ..Default::default()
        },
    )
    .await;

    assert!(
        response.objects.as_brief().expect("brief").is_empty(),
        "analytics has no views, got {:?}",
        response.objects
    );
}

pub async fn test_list_views_pagination_traverses_pages<B: Fixture>() {
    let source_paged = source::<B>(false, true, 1);
    let source_full = source::<B>(true, true, database::Config::DEFAULT_PAGE_SIZE);

    let all = all_names(&source_paged, Kind::View, None).await;

    let single = listed(
        &source_full,
        Listing {
            kind: Kind::View,
            ..Default::default()
        },
    )
    .await;

    let single_names = single.objects.as_brief().expect("brief").to_vec();
    assert_eq!(all, single_names, "paginated traversal should equal single page");
}

pub async fn test_list_triggers_returns_seeded_triggers<B: Fixture>() {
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

pub async fn test_list_triggers_empty_for_trigger_less_database<B: Fixture>()
where
    for<'a> In<'a, B>: Backend,
{
    let source = source::<B>(true, false, database::Config::DEFAULT_PAGE_SIZE);
    let names = names(&In(&source, "analytics"), Kind::Trigger, None).await;
    assert!(names.is_empty(), "analytics has no triggers, got {names:?}");
}

pub async fn test_list_triggers_detailed_search_narrows_payload<B: Fixture>() {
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

pub async fn test_list_functions_returns_seeded_functions<B: Fixture>() {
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

pub async fn test_list_procedures_returns_seeded_procedures<B: Fixture>() {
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

pub async fn test_lists_databases<B: Fixture>() {
    let source = source::<B>(false, false, database::Config::DEFAULT_PAGE_SIZE);

    let dbs = names(&source, Kind::Database, None).await;

    assert!(dbs.iter().any(|db| db == "app"), "Expected 'app' in: {dbs:?}");
}

pub async fn test_lists_databases_includes_cross_db<B: Fixture>() {
    let source = source::<B>(false, false, database::Config::DEFAULT_PAGE_SIZE);

    let dbs = names(&source, Kind::Database, None).await;

    assert!(
        dbs.iter().any(|db| db == "analytics"),
        "Expected 'analytics' in databases: {dbs:?}"
    );
}

pub async fn test_list_databases_pagination_traverses_pages<B: Fixture>() {
    let source_paged = source::<B>(false, false, 1);
    let source_full = source::<B>(false, false, database::Config::DEFAULT_PAGE_SIZE);

    let collected = all_names(&source_paged, Kind::Database, None).await;

    let single_page = listed(
        &source_full,
        Listing {
            kind: Kind::Database,
            ..Default::default()
        },
    )
    .await;

    assert_eq!(
        collected,
        single_page.objects.into_brief().expect("database names"),
        "paged traversal must yield identical results (and ordering) to a single full page"
    );
    let unique: std::collections::HashSet<&String> = collected.iter().collect();
    assert_eq!(unique.len(), collected.len(), "no duplicates across pages");
}

pub async fn test_list_databases_respects_configured_page_size<B: Fixture>() {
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

pub async fn test_objects_kind_database_lists_only_the_pinned_database<B: Fixture>() {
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

pub async fn test_objects_kind_database_rejects_database_parameter<B: Fixture>()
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

pub async fn test_uses_default_pool_for_matching_database<B: Fixture>()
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

pub async fn test_read_query_pagination_preserves_inner_limit<B: Fixture>() {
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

pub async fn test_read_query_pagination_keeps_order_by_desc_when_skipped<B: Fixture>(limit: &str) {
    let ids = collect_paged_ids::<B>(&format!("SELECT id FROM users ORDER BY id DESC {limit}")).await;
    assert_eq!(ids, vec![3, 2, 1]);
}

pub async fn test_read_query_pagination_duplicate_names_when_skipped<B: Fixture>(limit: &str) {
    assert_duplicate_names_page::<B>(&format!("SELECT id, name AS id FROM users ORDER BY users.id {limit}")).await;
}

pub async fn test_read_query_pagination_late_error_fails_skipped_page<B: Fixture>(limit: &str) {
    let source = source::<B>(false, true, 2);
    let result = try_read(&source, &format!("{} {limit}", B::LATE_ERROR)).await;
    assert!(result.is_err(), "a skipped page reads the whole result: {result:?}");
}

pub async fn read_query_response_cap_counts_unpaged_rows_it_drops<B: Fixture>(query: &str) {
    // A non-`SELECT` cannot resume, so dropped rows are counted instead.
    let source = source_with_caps::<B>(0, 12, false);
    let response = read_ok(&source, query).await;
    assert_eq!(response.rows.len(), 1);
    assert!(response.truncation.truncated);
    assert!(response.next_cursor.is_none());
    assert!(response.truncation.rows_omitted.is_some_and(|omitted| omitted > 0));
}

pub async fn column_rules_rewrite_each_operator_whole<B: Fixture>() {
    let source = source_with_rules::<B>(100);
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

pub async fn column_rules_keys_follow_select_order<B: Fixture>() {
    let source = source_with_rules::<B>(100);
    let rows = ruled_read(&source, "SELECT phone, name, email FROM users WHERE id = 1")
        .await
        .expect("read");
    assert_eq!(keys(&rows[0]), ["phone", "name", "email"]);
}

pub async fn column_rules_apply_to_star_and_keep_nulls<B: Fixture>() {
    let source = source_with_rules::<B>(100);
    let rows = ruled_read(&source, "SELECT * FROM users WHERE id = 2")
        .await
        .expect("read");
    assert!(is_email_token(&rows[0]["email"]), "{}", rows[0]);
    assert_eq!(rows[0]["ssn"], Value::Null);
}

pub async fn column_rules_hash_one_json_document_to_one_token_in_any_key_order<B: Fixture>() {
    let source = source_with_rules::<B>(100);
    let rows = ruled_read(&source, "SELECT doc FROM policy_json ORDER BY id")
        .await
        .expect("policy_json");
    crate::rows::assert_json_doc_tokens(&rows);
}

pub async fn column_rules_hash_token_differs_from_a_literal_hashed_by_global_detection<B: Fixture>() {
    let source = source_with_rules::<B>(100);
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

pub async fn column_rules_read_min_and_max_as_the_placeholder<B: Fixture>() {
    let source = source_with_rules::<B>(100);
    let rows = ruled_read(&source, "SELECT MIN(email) AS lo, MAX(email) AS hi FROM users")
        .await
        .expect("aggregates");
    assert_eq!(rows[0]["lo"], "<EMAIL_ADDRESS>", "{}", rows[0]);
    assert_eq!(rows[0]["hi"], "<EMAIL_ADDRESS>", "{}", rows[0]);
}

pub async fn column_rules_refuse_explaining_ruled_columns_in_conditions<B: Fixture>() {
    let source = source_with_rules::<B>(100);
    let error = try_explain(&source, "SELECT id FROM users WHERE email = 'x'")
        .await
        .expect_err("ruled condition");
    assert!(error.to_string().contains("column policy"), "{error}");
    assert!(error.to_string().contains("WHERE"), "{error}");
}

pub async fn column_rules_refuse_multi_statement_writes<B: Fixture>() {
    let source = source_with_rules::<B>(100);
    let error = try_write(
        &source,
        "UPDATE audit SET note = 'a' WHERE id = 1; UPDATE audit SET note = 'ok' WHERE id = 1",
    )
    .await
    .expect_err("multi-statement");
    assert!(error.to_string().contains("column policy"), "{error}");
}

pub async fn column_rules_refuse_laundering_writes<B: Fixture>() {
    let source = source_with_rules::<B>(100);
    let error = try_write(&source, "INSERT INTO audit (note) SELECT email FROM users")
        .await
        .expect_err("laundering");
    assert!(error.to_string().contains("column policy"), "{error}");
    let rows = ruled_read(&source, "SELECT count(*) AS n FROM audit")
        .await
        .expect("count");
    assert_eq!(rows[0]["n"], 2);
}

pub async fn column_rules_refuse_derived_copies_into_hashed_columns<B: Fixture>() {
    let source = source_with_rules::<B>(100);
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

pub async fn column_rules_keep_positions_across_pages<B: Fixture>() {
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

pub async fn column_rules_refuse_row_counts_that_compare_or_multiply_ruled_values<B: Fixture>() {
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
    assert_eq!(ruled_read(&source, query).await.expect(query).len(), 2);
}

pub async fn column_rules_keep_hash_on_bare_columns_through_views_ctes_and_unions<B: Fixture>() {
    let source = source_with_rules::<B>(100);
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

pub async fn column_rules_refuse_ruled_columns_outside_the_output<B: Fixture>() {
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

pub async fn column_rules_follow_views_and_refuse_ruled_view_bodies<B: Fixture>() {
    let source = source_with_rules::<B>(100);
    let rows = ruled_read(&source, "SELECT email FROM active_users WHERE id = 1")
        .await
        .expect("view");
    assert!(is_email_token(&rows[0]["email"]), "{}", rows[0]);
    let refusal = ruled_refusal(&source, "SELECT id FROM users_with_ssn").await;
    assert!(refusal.contains("users_with_ssn"), "{refusal}");
}

pub async fn column_rules_refuse_conflicting_rules_in_one_column<B: Fixture>() {
    let source = source_with_rules::<B>(100);
    let refusal = ruled_refusal(&source, "SELECT email || phone AS contact FROM users").await;
    assert!(refusal.contains("conflicting"), "{refusal}");
}

pub async fn column_rules_redact_returning_rows<B: Fixture>() {
    let source = source_with_rules::<B>(100);
    let response = write_ok(
        &source,
        "UPDATE policy_hashed SET email = email WHERE id = 2 RETURNING id, email",
    )
    .await;
    assert_eq!(response.rows_affected, 1);
    assert!(is_email_token(&response.rows[0]["email"]), "{}", response.rows[0]);
}

pub async fn column_rules_replace_and_drop_views<B: Fixture>() {
    let source = source_with_rules::<B>(100);
    for query in [
        "CREATE VIEW policy_audit_view AS SELECT id FROM audit",
        "CREATE OR REPLACE VIEW policy_audit_view AS SELECT id, note FROM audit",
        "DROP VIEW policy_audit_view",
    ] {
        try_write(&source, query).await.expect(query);
    }
}

pub async fn test_read_query_timeout_above_cap_is_rejected<B: Fixture>() {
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
