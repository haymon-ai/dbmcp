//! `PostgreSQL`-specific MCP tool request types.

use dbmcp_server::listing::Cursor;
use dbmcp_server::types::non_blank;
use schemars::JsonSchema;
use serde::Deserialize;

pub use dbmcp_server::types::{Detail, ListObjectsResponse, Objects};

/// Kind of database object the `objects` tool lists.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ObjectKind {
    /// Tables in the `public` schema.
    #[default]
    Table,
    /// Views in the `public` schema.
    View,
    /// Materialized views in the `public` schema.
    MaterializedView,
    /// User-defined triggers in the `public` schema.
    Trigger,
    /// User-defined functions in the `public` schema.
    Function,
    /// User-defined procedures in the `public` schema.
    Procedure,
    /// Databases on the server; only the pinned one when a database is pinned.
    Database,
}

/// Request for the `objects` tool on a server pinned to one database.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct PinnedObjectsRequest {
    /// Kind of object to list. Defaults to `table`.
    #[serde(default)]
    pub kind: ObjectKind,
    /// Optional case-insensitive filter on object names. The input is used within an `ILIKE`
    /// clause: `%` matches any sequence of characters and `_` matches any single character.
    #[serde(default, deserialize_with = "non_blank")]
    pub search: Option<String>,
    /// How much metadata to return per object. Defaults to `names`.
    #[serde(default)]
    pub detail: Detail,
    /// Opaque cursor from a prior response's `nextCursor`; omit for the first page.
    #[serde(default)]
    pub cursor: Option<Cursor>,
}

/// Request for the `objects` tool on a server not pinned to one database.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct UnpinnedObjectsRequest {
    /// The arguments every server mode takes.
    #[serde(flatten)]
    pub base: PinnedObjectsRequest,
    /// Database to list objects from. Defaults to the active database.
    #[serde(default, deserialize_with = "non_blank")]
    pub database: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::UnpinnedObjectsRequest;
    use serde_json::json;

    #[test]
    fn objects_request_trims_strings_and_treats_blank_as_unset() {
        let parse = |value: &str| {
            serde_json::from_value::<UnpinnedObjectsRequest>(json!({"database": value, "search": value}))
                .expect("parses")
        };
        let blank = parse("  ");
        assert_eq!((blank.database, blank.base.search), (None, None));
        let padded = parse(" app ");
        assert_eq!(
            (padded.database, padded.base.search),
            (Some("app".into()), Some("app".into()))
        );
    }
}
