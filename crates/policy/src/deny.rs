//! Relations and statements denied while column rules exist.
//!
//! They expose values outside the columns lineage tracks: column statistics,
//! statement text of other sessions, locked key values, binary logs, raw
//! pages, large objects, server settings and state, work counters, table
//! checksums and sizes, and `SQLite` virtual and shadow tables. `MySQL`
//! `SHOW` forms are allowlisted instead. Names compare ASCII
//! case-insensitively.

use dbmcp_sql_lineage::{Dialect, Lineage, RelationKind, Show, SourceRef, StatementKind, WrittenName};

use crate::error::Rejection;
use crate::plan::relation_name;
use crate::relation::RelationRef;

/// How a deny entry matches a relation name.
enum Name {
    /// Every relation in the schema.
    Any,
    /// Exactly this name.
    Is(&'static str),
    /// Names starting with this prefix.
    Prefix(&'static str),
}

/// `PostgreSQL` relations denied in any schema (`pg_stat_statements` lives in
/// whichever schema the extension was installed into).
const POSTGRES: &[&str] = &[
    "pg_statistic",
    "pg_stats",
    "pg_stats_ext",
    "pg_stats_ext_exprs",
    "pg_statistic_ext_data",
    "pg_stat_activity",
    "pg_stat_statements",
    "pg_largeobject",
    "pg_largeobject_metadata",
    "pg_settings",
    "pg_file_settings",
    "pg_db_role_setting",
];

/// `MySQL` and `MariaDB` relations denied, by schema.
const MYSQL: &[(&str, Name)] = &[
    ("information_schema", Name::Is("column_statistics")),
    ("information_schema", Name::Is("processlist")),
    // Open transactions, locked key values, words of `FULLTEXT`-indexed
    // columns, and counters of buffer pool reads and row operations.
    ("information_schema", Name::Prefix("innodb_")),
    // Replication errors quote row values.
    ("information_schema", Name::Is("slave_status")),
    // Status counters grow with the work a statement does, and session
    // variables such as `warning_count` and `last_insert_id` change with its
    // result, both readable inside the statement.
    ("information_schema", Name::Is("session_status")),
    ("information_schema", Name::Is("global_status")),
    ("information_schema", Name::Is("session_variables")),
    ("information_schema", Name::Is("system_variables")),
    ("information_schema", Name::Is("profiling")),
    // `MariaDB` `userstat` and plugin counters of rows read and query times.
    ("information_schema", Name::Is("table_statistics")),
    ("information_schema", Name::Is("index_statistics")),
    ("information_schema", Name::Is("user_statistics")),
    ("information_schema", Name::Is("client_statistics")),
    ("information_schema", Name::Prefix("query_response_time")),
    ("information_schema", Name::Prefix("thread_pool_")),
    // Statement text, locks, and counters of waits, stages, and row reads:
    // nearly every table measures work, so the schema is denied whole, and
    // `sys` with it, whose views read it.
    ("performance_schema", Name::Any),
    ("sys", Name::Any),
    ("mysql", Name::Any),
];

/// `MySQL` and `MariaDB` columns denied, by schema and relation.
///
/// Exact for `MyISAM` and Aria tables: the live checksum of the row data, and
/// sizes that follow the lengths of the stored values.
const MYSQL_COLUMNS: &[(&str, &[&str], &[&str])] = &[(
    "information_schema",
    &["tables", "partitions"],
    &["checksum", "avg_row_length", "data_length", "index_length", "data_free"],
)];

/// `SQLite` relations denied in any schema, besides every virtual table.
const SQLITE: &[&str] = &[
    "sqlite_stat1",
    "sqlite_stat2",
    "sqlite_stat3",
    "sqlite_stat4",
    "sqlite_dbpage",
];

/// Rejects the first missing name whose reading the deny tables name.
///
/// # Errors
///
/// Returns [`Rejection::DeniedRelation`] with the name as written.
pub(crate) fn names(dialect: Dialect, names: &[(WrittenName, RelationRef)]) -> Result<(), Rejection> {
    let Some((name, _)) = names
        .iter()
        .find(|(_, reference)| named(dialect, reference.schema.as_deref(), &reference.name))
    else {
        return Ok(());
    };
    let parts: Vec<&str> = name.parts.iter().map(|part| part.value.as_str()).collect();
    Err(Rejection::DeniedRelation {
        relation: parts.join("."),
    })
}

/// Rejects a denied relation in `lineage`, then a denied column, then a denied `SHOW` form.
///
/// Every `SQLite` virtual table is denied. Every `PostgreSQL` `SHOW` reads
/// a setting; `MySQL` and `MariaDB` allow the listed [`Show`] forms that
/// replay no values and read no status counters, session variables, or
/// table checksums and sizes.
///
/// # Errors
///
/// Returns [`Rejection::DeniedRelation`] with the relation as `schema.name`,
/// [`Rejection::DeniedColumn`] with the column as `schema.table.column`,
/// [`Rejection::SessionVariables`], or [`Rejection::DeniedStatement`].
pub(crate) fn lineage(dialect: Dialect, lineage: &Lineage) -> Result<(), Rejection> {
    if let Some(relation) = lineage.relations.iter().find(|relation| {
        (dialect == Dialect::Sqlite && relation.kind == RelationKind::Virtual)
            || named(dialect, Some(&relation.id.schema), &relation.id.name)
    }) {
        return Err(Rejection::DeniedRelation {
            relation: relation_name(&relation.id),
        });
    }
    if matches!(dialect, Dialect::Mysql | Dialect::Mariadb)
        && let Some(source) = lineage
            .columns
            .iter()
            .flat_map(|column| &column.sources)
            .chain(lineage.references.iter().map(|reference| &reference.source))
            .chain(lineage.writes.iter().flat_map(|write| &write.sources))
            .find(|source| denied_column(source))
    {
        return Err(Rejection::DeniedColumn {
            column: format!("{}.{}.{}", source.relation.schema, source.relation.name, source.column),
        });
    }
    let mut statement = &lineage.statement;
    while let StatementKind::Explain(_, inner) = statement {
        statement = inner;
    }
    let StatementKind::Show(show) = statement else {
        return Ok(());
    };
    let denied = match dialect {
        Dialect::Postgres => true,
        Dialect::Mysql | Dialect::Mariadb if *show == Show::Variables => return Err(Rejection::SessionVariables),
        Dialect::Mysql | Dialect::Mariadb => {
            matches!(show, Show::Unsupported | Show::Status | Show::TableStatus) || show.replays_values()
        }
        Dialect::Sqlite => false,
    };
    if denied {
        Err(Rejection::DeniedStatement)
    } else {
        Ok(())
    }
}

/// Reports whether [`MYSQL_COLUMNS`] names `source`.
fn denied_column(source: &SourceRef) -> bool {
    MYSQL_COLUMNS.iter().any(|(schema, relations, columns)| {
        source.relation.schema.eq_ignore_ascii_case(schema)
            && relations
                .iter()
                .any(|name| source.relation.name.eq_ignore_ascii_case(name))
            && columns.iter().any(|column| source.column.eq_ignore_ascii_case(column))
    })
}

/// Reports whether the deny tables name `schema.name` on `dialect`.
///
/// `PostgreSQL` and `SQLite` deny names in any schema; `MySQL` and
/// `MariaDB` only names in a known schema.
fn named(dialect: Dialect, schema: Option<&str>, name: &str) -> bool {
    match dialect {
        Dialect::Postgres => POSTGRES.iter().any(|denied| name.eq_ignore_ascii_case(denied)),
        Dialect::Mysql | Dialect::Mariadb => {
            let Some(schema) = schema else {
                return false;
            };
            let lower = name.to_ascii_lowercase();
            MYSQL.iter().any(|(denied, entry)| {
                schema.eq_ignore_ascii_case(denied)
                    && match entry {
                        Name::Any => true,
                        Name::Is(denied) => lower == *denied,
                        Name::Prefix(prefix) => lower.starts_with(prefix),
                    }
            })
        }
        Dialect::Sqlite => SQLITE.iter().any(|denied| name.eq_ignore_ascii_case(denied)),
    }
}
