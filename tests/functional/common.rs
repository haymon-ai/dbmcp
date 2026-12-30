//! Calls and fixtures the backend suites share, written once against [`Backend`].

use dbmcp_backend::ToolError;
use dbmcp_miniglob::{Segment, parse};
use dbmcp_policy::{Privacy, Process};
use dbmcp_source::listing::Cursor;
use dbmcp_source::types::{
    Detail, ExplainRequest, ExplainResponse, ListObjectsResponse, ReadRequest, ReadResponse, WriteResponse,
};
use dbmcp_source::{Mode, Timeout};
use dbmcp_testing::PRIVACY_KEY;
use dbmcp_types::{database, privacy};
use indexmap::IndexMap;
use serde_json::Value;

/// Object kinds across every backend.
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

/// The four tools of a source.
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

/// A source whose calls name the database `.1`.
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
            key: (operator == privacy::Operator::Hash).then(|| PRIVACY_KEY.into()),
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
            key: Some(PRIVACY_KEY.into()),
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

pub async fn rows(source: &impl Backend, sql: &str) -> Vec<Value> {
    read_ok(source, sql).await.rows
}

pub async fn try_read(source: &impl Backend, sql: &str) -> Result<ReadResponse, ToolError> {
    source.read(sql).await
}

pub async fn write_ok(source: &impl Backend, sql: &str) -> WriteResponse {
    let written = source.write(sql).await;
    written.unwrap_or_else(|error| panic!("{sql}: {error}"))
}

pub async fn try_write(source: &impl Backend, sql: &str) -> Result<WriteResponse, ToolError> {
    source.write(sql).await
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

/// Collects every page, following the cursor.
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

/// The names on each page.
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

pub async fn all_names(source: &impl Backend, kind: Kind, search: Option<&str>) -> Vec<String> {
    name_pages(source, kind, search).await.concat()
}

/// The names that key the metadata on each page.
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
    write_ok(source, query).await.last_insert_id
}

pub async fn ruled_write(source: &impl Backend, query: &str) -> Result<u64, ToolError> {
    try_write(source, query).await.map(|response| response.rows_affected)
}

pub async fn count_id(source: &impl Backend, table: &str, id: i64) -> Value {
    let query = format!("SELECT count(*) AS n FROM {table} WHERE id = {id}");
    rows(source, &query).await[0]["n"].clone()
}

pub async fn stored_token(source: &impl Backend, table: &str, id: i64) -> Value {
    let query = format!("SELECT email FROM {table} WHERE id = {id}");
    rows(source, &query).await[0]["email"].clone()
}

pub async fn masked_rows(source: &impl Backend, table: &str, column: &str) -> Vec<Value> {
    let query = format!("SELECT {column} FROM {table} ORDER BY id");
    let rows = rows(source, &query).await;
    rows.into_iter().map(|row| row[column].clone()).collect()
}

pub async fn count_parent(source: &impl Backend, k: &str) -> Value {
    let query = format!("SELECT count(*) AS n FROM policy_cascade_parent WHERE k = '{k}'");
    rows(source, &query).await[0]["n"].clone()
}

pub async fn stored_k(source: &impl Backend, table: &str) -> Value {
    let query = format!("SELECT k FROM {table} WHERE id = 1");
    let token = rows(source, &query).await[0]["k"].clone();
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

pub const NOTHING: &[Lists] = &[Lists::Exactly(&[])];

/// Lists one kind per search and checks the names; with a page size, the pages must join to the single page.
pub async fn search<B: Fixture>(kind: Kind, page_size: Option<u16>, rows: &[(&str, &[Lists])]) {
    let source = source::<B>(true, true, database::Config::DEFAULT_PAGE_SIZE);
    let paged = page_size.map(|size| (size, self::source::<B>(false, true, size)));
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
        if let Some((size, paged)) = &paged {
            let size = *size;
            let chunks = name_pages(paged, kind, Some(search)).await;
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
