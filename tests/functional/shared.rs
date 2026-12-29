//! Calls and fixtures the backend suites share, written once against [`Backend`].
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
