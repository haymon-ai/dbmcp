//! `SQLite` built-in functions.
//!
//! Seeded from `pragma_function_list` on the bundled `SQLite` 3.51.3, which
//! has no math or percentile functions.

use crate::model::Withheld;

/// The `SQLite` built-in function names, lowercase.
pub(super) const NAMES: &[&str] = &[
    // Core.
    "abs",
    "char",
    "coalesce",
    "concat",
    "concat_ws",
    "format",
    "glob",
    "hex",
    "if",
    "ifnull",
    "iif",
    "instr",
    "length",
    "like",
    "likelihood",
    "likely",
    "lower",
    "ltrim",
    "max",
    "min",
    "nullif",
    "octet_length",
    "printf",
    "quote",
    "replace",
    "round",
    "rtrim",
    "sign",
    "soundex",
    "subtype",
    "typeof",
    "unhex",
    "unicode",
    "unistr",
    "unistr_quote",
    "unlikely",
    "upper",
    "zeroblob",
    // Date and time.
    "current_date",
    "current_time",
    "current_timestamp",
    "date",
    "datetime",
    "julianday",
    "strftime",
    "time",
    "timediff",
    "unixepoch",
    // JSON.
    "json",
    "json_array",
    "json_array_length",
    "json_error_position",
    "json_extract",
    "json_insert",
    "json_object",
    "json_patch",
    "json_pretty",
    "json_quote",
    "json_remove",
    "json_replace",
    "json_set",
    "json_type",
    "json_valid",
    "jsonb",
    "jsonb_array",
    "jsonb_extract",
    "jsonb_insert",
    "jsonb_object",
    "jsonb_patch",
    "jsonb_remove",
    "jsonb_replace",
    "jsonb_set",
    // Aggregate functions.
    "avg",
    "count",
    "group_concat",
    "json_group_array",
    "json_group_object",
    "jsonb_group_array",
    "jsonb_group_object",
    "string_agg",
    "sum",
    "total",
    // Window functions.
    "cume_dist",
    "dense_rank",
    "first_value",
    "lag",
    "last_value",
    "lead",
    "nth_value",
    "ntile",
    "percent_rank",
    "rank",
    "row_number",
];

/// The `SQLite` built-in table-valued functions, lowercase.
pub(super) const SET_RETURNING: &[&str] = &["json_each", "json_tree", "jsonb_each", "jsonb_tree"];

/// Built-ins that report the server or the connection, lowercase.
///
/// Listed only when the name is written unquoted: a quoted name can call
/// a same-named user function where the built-in is grammar only.
pub(super) const SESSION: &[&str] = &["sqlite_source_id", "sqlite_version"];

/// Built-ins refused by name, with the reason, lowercase.
pub(super) const WITHHELD: &[(&str, Withheld)] = &[
    ("changes", Withheld::State),
    ("last_insert_rowid", Withheld::State),
    ("sqlite_compileoption_get", Withheld::State),
    ("sqlite_compileoption_used", Withheld::State),
    ("total_changes", Withheld::State),
];
