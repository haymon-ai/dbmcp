//! Resolution of a written function name against the dialect's built-in names.

use sqlparser::ast::{Ident, ObjectName};

use super::{mariadb, mysql, postgres, sqlite};
use crate::dialect::Dialect;
use crate::error::LineageError;
use crate::model::{Builtin, Withheld};
use crate::resolve::idents;

/// Returns the dialect's built-in function names.
const fn names(dialect: Dialect) -> &'static [&'static str] {
    match dialect {
        Dialect::Postgres => postgres::NAMES,
        Dialect::Mysql => mysql::NAMES,
        Dialect::Mariadb => mariadb::NAMES,
        Dialect::Sqlite => sqlite::NAMES,
    }
}

/// Returns the dialect's built-in set-returning function names.
const fn set_returning(dialect: Dialect) -> &'static [&'static str] {
    match dialect {
        Dialect::Postgres => postgres::SET_RETURNING,
        Dialect::Sqlite => sqlite::SET_RETURNING,
        Dialect::Mysql | Dialect::Mariadb => &[],
    }
}

/// Returns the dialect's built-ins that report the server or the connection.
const fn session(dialect: Dialect) -> &'static [&'static str] {
    match dialect {
        Dialect::Postgres => postgres::SESSION,
        Dialect::Mysql => mysql::SESSION,
        Dialect::Mariadb => mariadb::SESSION,
        Dialect::Sqlite => sqlite::SESSION,
    }
}

/// Returns the dialect's built-ins refused by name.
const fn withheld(dialect: Dialect) -> &'static [(&'static str, Withheld)] {
    match dialect {
        Dialect::Postgres => postgres::WITHHELD,
        Dialect::Mysql => mysql::WITHHELD,
        Dialect::Mariadb => mariadb::WITHHELD,
        Dialect::Sqlite => sqlite::WITHHELD,
    }
}

/// Returns the dialect's built-ins the server also calls without parentheses.
const fn keywords(dialect: Dialect) -> &'static [&'static str] {
    match dialect {
        Dialect::Mysql => mysql::KEYWORDS,
        Dialect::Mariadb => mariadb::KEYWORDS,
        Dialect::Postgres => postgres::KEYWORDS,
        Dialect::Sqlite => &[],
    }
}

/// Whether the bare name `ident` is a call to a built-in written without parentheses.
///
/// Only an unquoted name counts: the listed names are reserved words, so an
/// unquoted one never names a column, and a quoted one always does.
pub(crate) fn keyword_call(dialect: Dialect, ident: &Ident) -> bool {
    ident.quote_style.is_none() && keywords(dialect).iter().any(|k| k.eq_ignore_ascii_case(&ident.value))
}

/// Returns a function or type name part case-folded the way the server resolves it.
fn fold(dialect: Dialect, ident: &Ident) -> String {
    match dialect {
        Dialect::Postgres => dialect.normalize(ident),
        Dialect::Mysql | Dialect::Mariadb | Dialect::Sqlite => ident.value.to_lowercase(),
    }
}

/// Resolves a called function to its recorded name, its class, and its set-returning flag.
///
/// Classed by the table that lists the unqualified (or, on `PostgreSQL`,
/// `pg_catalog.`-qualified) name, [`Builtin::Unlisted`] when none does.
/// Matching is by name only, so a same-named user function is classed as
/// the built-in. A session built-in counts only when written unquoted:
/// several exist only as grammar, so a quoted name calls a user function.
///
/// # Errors
///
/// Returns [`LineageError::Unsupported`] if a name part is not an identifier.
pub(crate) fn resolve(dialect: Dialect, name: &ObjectName) -> Result<(String, Builtin, bool), LineageError> {
    let (recorded, bare, quoted) = folded(dialect, name)?;
    let bare = bare.as_deref();
    let rows = bare.is_some_and(|bare| set_returning(dialect).contains(&bare));
    let listed = bare.is_some_and(|bare| names(dialect).contains(&bare) || !quoted && session(dialect).contains(&bare));
    let builtin = if rows || listed {
        Builtin::Listed
    } else if let Some(&(_, reason)) = withheld(dialect).iter().find(|(listed, _)| Some(*listed) == bare) {
        Builtin::Withheld(reason)
    } else {
        Builtin::Unlisted
    };
    Ok((recorded, builtin, rows))
}

/// Looks up a written name in `table`, returning its recorded name and whether it is listed.
///
/// # Errors
///
/// Returns [`LineageError::Unsupported`] if a name part is not an identifier.
pub(crate) fn lookup(dialect: Dialect, name: &ObjectName, table: &[&str]) -> Result<(String, bool), LineageError> {
    let (recorded, bare, _) = folded(dialect, name)?;
    Ok((recorded, bare.is_some_and(|bare| table.contains(&bare.as_str()))))
}

/// Folds a written name per dialect into its recorded name and the name the tables list.
///
/// The listed name is the unqualified (or, on `PostgreSQL`,
/// `pg_catalog.`-qualified) name; `None` for any other qualified name. The
/// flag tells whether the last part is quoted.
fn folded(dialect: Dialect, name: &ObjectName) -> Result<(String, Option<String>, bool), LineageError> {
    let idents = idents(name)?;
    let quoted = idents.last().is_some_and(|id| id.quote_style.is_some());
    let mut parts: Vec<String> = idents.iter().map(|p| fold(dialect, p)).collect();
    let recorded = parts.join(".");
    let bare = match parts.as_slice() {
        [_] => parts.pop(),
        [schema, _] if dialect == Dialect::Postgres && schema == "pg_catalog" => parts.pop(),
        _ => None,
    };
    Ok((recorded, bare, quoted))
}

/// Returns the `OUT` column names of a called `PostgreSQL` built-in that returns a record.
///
/// `None` for any other function or dialect. Matching is as in [`lookup`].
///
/// # Errors
///
/// Returns [`LineageError::Unsupported`] if a name part is not an identifier.
pub(crate) fn record(dialect: Dialect, name: &ObjectName) -> Result<Option<&'static [&'static str]>, LineageError> {
    if dialect != Dialect::Postgres {
        return Ok(None);
    }
    for &(listed, fields) in postgres::RECORDS {
        if lookup(dialect, name, &[listed])?.1 {
            return Ok(Some(fields));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIALECTS: [Dialect; 4] = [Dialect::Postgres, Dialect::Mysql, Dialect::Mariadb, Dialect::Sqlite];

    #[test]
    fn names_are_lowercase_and_unique_per_dialect() {
        for dialect in DIALECTS {
            let withheld = withheld(dialect).iter().map(|(name, _)| *name);
            let mut names: Vec<_> = [names(dialect), set_returning(dialect), session(dialect)].concat();
            names.extend(withheld);
            for name in &names {
                assert_eq!(*name, name.to_lowercase(), "{dialect:?}: {name}");
            }
            for keyword in keywords(dialect) {
                assert!(session(dialect).contains(keyword), "{dialect:?}: {keyword}");
            }
            let total = names.len();
            names.sort_unstable();
            names.dedup();
            assert_eq!(names.len(), total, "{dialect:?}: duplicate name");
        }
    }

    /// Built-ins that expose values, by dialect; none may be listed.
    const ABSENT: &[(Dialect, &[&str])] = &[
        (
            Dialect::Postgres,
            &[
                "query_to_xml",
                "table_to_xml",
                "cursor_to_xml",
                "schema_to_xml",
                "database_to_xml",
                "xmlelement",
                "xpath",
                "ts_stat",
                "ts_rewrite",
                "lo_get",
                "loread",
                "current_setting",
                "set_config",
                "pg_read_file",
                "pg_sleep",
                "random",
                "setseed",
                "uuidv7",
                "nextval",
                "dblink",
                "parse_ident",
                "to_date",
                "to_timestamp",
                "decode",
                "convert_from",
                "convert_to",
                "unistr",
                "to_number",
                "pg_size_bytes",
                "jsonb_path_query",
                "jsonb_path_exists",
                "json_value",
                "json_query",
                "json_exists",
                "jsonb_set",
                "jsonb_insert",
                "to_tsquery",
                "plainto_tsquery",
                "setweight",
                "ts_filter",
                "ts_headline",
                "json_object_agg_unique",
                "json_objectagg",
                "date_trunc",
                "date_part",
                "timezone",
                "make_date",
                "chr",
                "get_byte",
                "regexp_replace",
                "regexp_matches",
                "format",
                "encode",
                "length",
                "percentile_cont",
                "power",
            ],
        ),
        (
            Dialect::Mysql,
            &[
                "extractvalue",
                "updatexml",
                "load_file",
                "sleep",
                "benchmark",
                "gtid_subset",
                "uuid_short",
                "last_insert_id",
                "uuid",
                "rand",
                "uuid_to_bin",
                "bin_to_uuid",
            ],
        ),
        (
            Dialect::Mariadb,
            &[
                "extractvalue",
                "updatexml",
                "load_file",
                "sleep",
                "benchmark",
                "nextval",
                "lastval",
                "rand",
                "uuid",
                "uuid_short",
            ],
        ),
        (
            Dialect::Sqlite,
            &[
                "load_extension",
                "sqlite_offset",
                "changes",
                "last_insert_rowid",
                "readfile",
            ],
        ),
    ];

    /// Resolves a name written as `parts`, returning its recorded name and verdict.
    fn call(dialect: Dialect, parts: &[Ident]) -> (String, bool) {
        let (name, builtin, _) = resolve(dialect, &ObjectName::from(parts.to_vec())).expect("resolve");
        (name, builtin == Builtin::Listed)
    }

    #[test]
    fn value_exposing_built_ins_are_absent() {
        for (dialect, names) in ABSENT {
            for name in *names {
                assert!(!super::names(*dialect).contains(name), "{dialect:?}: {name}");
                assert!(!set_returning(*dialect).contains(name), "{dialect:?}: {name}");
                assert!(!session(*dialect).contains(name), "{dialect:?}: {name}");
            }
        }
    }

    #[test]
    fn only_pg_catalog_qualifies_a_built_in() {
        let lower = Ident::new("lower");
        assert_eq!(
            call(Dialect::Postgres, &[Ident::new("PG_CATALOG"), lower.clone()]),
            ("pg_catalog.lower".to_string(), true)
        );
        assert_eq!(
            call(Dialect::Postgres, &[Ident::new("public"), lower.clone()]),
            ("public.lower".to_string(), false)
        );
        assert_eq!(
            call(Dialect::Mysql, &[Ident::new("pg_catalog"), lower]),
            ("pg_catalog.lower".to_string(), false)
        );
    }

    #[test]
    fn tables_are_per_dialect() {
        let cases = [
            (Dialect::Mysql, "nvl", false),
            (Dialect::Mariadb, "nvl", true),
            (Dialect::Mysql, "json_schema_validation_report", true),
            (Dialect::Mariadb, "json_schema_validation_report", false),
            (Dialect::Postgres, "json_value", false),
            (Dialect::Mysql, "json_value", true),
            (Dialect::Sqlite, "printf", true),
            (Dialect::Postgres, "printf", false),
        ];
        for (dialect, name, known) in cases {
            assert_eq!(call(dialect, &[Ident::new(name)]).1, known, "{dialect:?}: {name}");
        }
    }

    #[test]
    fn other_qualifiers_are_unknown() {
        let lower = Ident::new("lower");
        let cases = [
            (
                Dialect::Postgres,
                vec![Ident::with_quote('"', "pg_catalog"), Ident::with_quote('"', "lower")],
                true,
            ),
            (
                Dialect::Postgres,
                vec![Ident::with_quote('"', "PG_CATALOG"), lower.clone()],
                false,
            ),
            (
                Dialect::Postgres,
                vec![Ident::new("db"), Ident::new("pg_catalog"), lower.clone()],
                false,
            ),
            (Dialect::Mysql, vec![Ident::new("app"), lower.clone()], false),
            (Dialect::Mariadb, vec![Ident::new("pg_catalog"), lower], false),
        ];
        for (dialect, parts, known) in cases {
            assert_eq!(call(dialect, &parts).1, known, "{dialect:?}: {parts:?}");
        }
    }

    #[test]
    fn quoted_name_folds_per_dialect() {
        assert_eq!(
            call(Dialect::Postgres, &[Ident::new("LOWER")]),
            ("lower".to_string(), true)
        );
        assert_eq!(
            call(Dialect::Postgres, &[Ident::with_quote('"', "LOWER")]),
            ("LOWER".to_string(), false)
        );
        assert_eq!(
            call(Dialect::Mysql, &[Ident::with_quote('`', "LOWER")]),
            ("lower".to_string(), true)
        );
    }
}
