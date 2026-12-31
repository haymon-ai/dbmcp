//! AST-based SQL validation for the read, write and explain query tools.

use crate::SqlError;
use std::ops::ControlFlow;

use dbmcp_sql_lineage::{Dialect, ExplainForm, Show};
use sqlparser::ast::{
    AccessExpr, Expr, Function, Ident, ObjectName, Query, Select, Statement, TableFactor, Value, ValueWithSpan, Visit,
    Visitor,
};
use sqlparser::keywords::Keyword;
use sqlparser::parser::Parser;
use sqlparser::tokenizer::{Token, TokenizerError, Whitespace};

/// Classifies a validated read-only statement for pagination dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatementKind {
    /// `SELECT`, `WITH ... SELECT`, or compound queries (`UNION`/`INTERSECT`/`EXCEPT`).
    /// Composable inside a subquery wrap with an appended `LIMIT` / `OFFSET`.
    Select,
    /// `SHOW`, `DESC` / `DESCRIBE`, `EXPLAIN`, or a `SQLite` `PRAGMA` — read-only but not
    /// composable as a subquery source. Returned in a single response.
    NonSelect,
}

/// Validates that a SQL query is read-only and classifies it for pagination.
///
/// Parses the query using the given dialect and checks:
/// 1. Exactly one statement (multi-statement injection blocked)
/// 2. Statement type is read-only (SELECT, SHOW, DESCRIBE, EXPLAIN); `USE`
///    is rejected because it would leak to later queries on a pooled connection;
///    `SHOW WARNINGS` / `SHOW ERRORS` are rejected because warnings quote values
/// 3. The statement wrapped by `EXPLAIN` is itself read-only
/// 4. No data-modifying CTEs, `SELECT ... INTO` or row-locking clauses
///    (`FOR UPDATE`, `FOR SHARE`; allowed under `EXPLAIN` without `ANALYZE`);
///    checks 4 and 5 cover `SHOW ... WHERE` filters too
/// 5. No dangerous functions (file access, large objects, sequences, extensions,
///    session locks, backend signalling, server administration, SQL-text runners),
///    on `PostgreSQL` also called through attribute notation (`(x).name`, `rel.name`)
///    and on `MySQL` / `MariaDB` no `s.nextval` (a sequence call under `sql_mode=ORACLE`)
/// 6. No INTO OUTFILE/DUMPFILE clauses
/// 7. On `MySQL` / `MariaDB`, no executable comments (`/*! … */`, `/*M! … */`)
///    and no characters the tokenizer cannot read
/// 8. On `SQLite`, a `PRAGMA` only in a listed read form, and no Tcl variable
///    with a `(…)` or `::` part (`$a(…)`, `@a::b`), which the tokenizer splits otherwise
/// 9. On `SQLite` / `PostgreSQL`, no NUL byte; on `PostgreSQL`, no `U&"…"` identifier
///
/// # Errors
///
/// Returns [`SqlError`] if the query is not allowed in read-only mode.
pub fn validate_read(sql: &str, dialect: Dialect) -> Result<StatementKind, SqlError> {
    let trimmed = sql.trim();
    if trimmed.is_empty() {
        return Err(SqlError::ReadonlyViolation);
    }
    if has_nul(sql, dialect) {
        return Err(SqlError::UnreadableCharacter);
    }

    // Pre-check for INTO OUTFILE/DUMPFILE — sqlparser may not parse MySQL-specific syntax
    let upper = trimmed.to_uppercase();
    if upper.contains("INTO OUTFILE") || upper.contains("INTO DUMPFILE") {
        return Err(SqlError::IntoOutfileBlocked);
    }

    if dialect == Dialect::Sqlite
        && let Some(pragma) = sqlite_pragma(trimmed)
    {
        return pragma;
    }

    let stmt = parse_single(trimmed, dialect)?.ok_or(SqlError::ReadonlyViolation)?;

    classify(&stmt, trimmed, dialect, true)
}

/// `SQLite` pragmas `read` runs in bare form, where they only report.
const PRAGMA_READS: &[&str] = &[
    // Database header
    "user_version",
    "application_id",
    "schema_version",
    "data_version",
    "freelist_count",
    "page_count",
    "page_size",
    "encoding",
    "journal_mode",
    "foreign_keys",
    "auto_vacuum",
    // Lists
    "database_list",
    "collation_list",
    "function_list",
    "module_list",
    "pragma_list",
    "compile_options",
    "table_list",
];

/// `SQLite` pragmas `read` runs with one name argument, where they only report.
const PRAGMA_NAME_READS: &[&str] = &[
    "table_info",
    "table_xinfo",
    "index_info",
    "index_xinfo",
    "index_list",
    "foreign_key_list",
    "table_list",
];

/// Checks a `SQLite` `PRAGMA` against the read allowlist; `None` if `sql` is no `PRAGMA`.
///
/// Matches tokens, since the parser rejects an identifier argument. Only
/// `PRAGMA [schema.]name` with a name from [`PRAGMA_READS`], or
/// `PRAGMA [schema.]name(arg)` with one from [`PRAGMA_NAME_READS`] and a
/// name or string `arg`, passes; `SQLite` reads `name = arg` as `name(arg)`.
fn sqlite_pragma(sql: &str) -> Option<Result<StatementKind, SqlError>> {
    if !sql
        .as_bytes()
        .windows(6)
        .any(|word| word.eq_ignore_ascii_case(b"PRAGMA"))
    {
        return None;
    }
    let tokens = Dialect::Sqlite.tokenize(sql).ok()?;
    let words: Vec<&Token> = tokens
        .iter()
        .filter(|token| !matches!(token, Token::Whitespace(_)))
        .collect();
    let [Token::Word(pragma), rest @ ..] = words.as_slice() else {
        return None;
    };
    if pragma.keyword != Keyword::PRAGMA {
        return None;
    }
    let rest = rest.strip_suffix(&[&Token::SemiColon]).unwrap_or(rest);
    if rest.contains(&&Token::SemiColon) {
        return Some(Err(SqlError::MultiStatement));
    }
    let rest = match rest {
        [Token::Word(_), Token::Period, rest @ ..] => rest,
        _ => rest,
    };
    let listed = |list: &[&str], name: &str| list.iter().any(|read| name.eq_ignore_ascii_case(read));
    Some(match rest {
        [Token::Word(name)] if listed(PRAGMA_READS, &name.value) => Ok(StatementKind::NonSelect),
        [
            Token::Word(name),
            Token::LParen,
            Token::Word(_) | Token::SingleQuotedString(_) | Token::DoubleQuotedString(_),
            Token::RParen,
        ] if listed(PRAGMA_NAME_READS, &name.value) => Ok(StatementKind::NonSelect),
        _ => Err(SqlError::PragmaBlocked),
    })
}

/// Checks that `stmt`, parsed from `sql`, is read-only and classifies it.
///
/// `runs` is false for a statement only planned, by `EXPLAIN` without `ANALYZE`.
fn classify(stmt: &Statement, sql: &str, dialect: Dialect, runs: bool) -> Result<StatementKind, SqlError> {
    match stmt {
        Statement::Query(_) => {
            check_data_modifying_queries(stmt, runs)?;
            check_dangerous_functions(stmt, dialect)?;
            Ok(StatementKind::Select)
        }
        // `EXPLAIN ANALYZE` executes the wrapped statement, so it must be read-only too.
        Statement::Explain { statement, .. } => {
            let analyzes = ExplainForm::of(dialect, stmt) == ExplainForm::Analyze;
            classify(statement, sql, dialect, analyzes)?;
            Ok(StatementKind::NonSelect)
        }
        Statement::ShowVariable { .. }
        | Statement::ShowFunctions { .. }
        | Statement::ShowStatus { .. }
        | Statement::ShowVariables { .. }
        | Statement::ShowCreate { .. }
        | Statement::ShowColumns { .. }
        | Statement::ShowCatalogs { .. }
        | Statement::ShowDatabases { .. }
        | Statement::ShowProcessList { .. }
        | Statement::ShowSchemas { .. }
        | Statement::ShowCharset(_)
        | Statement::ShowObjects(_)
        | Statement::ShowTables { .. }
        | Statement::ShowViews { .. }
        | Statement::ShowCollation { .. } => {
            if matches!(stmt, Statement::ShowVariable { variable } if is_diagnostics(variable))
                || Show::classify(sql, dialect).replays_values()
            {
                Err(SqlError::DiagnosticsBlocked)
            } else {
                // `SHOW ... WHERE` runs its filter, subqueries included.
                check_data_modifying_queries(stmt, runs)?;
                check_dangerous_functions(stmt, dialect)?;
                Ok(StatementKind::NonSelect)
            }
        }
        Statement::ExplainTable { .. } => Ok(StatementKind::NonSelect),
        Statement::Use(_) => Err(SqlError::UseBlocked),
        Statement::Pragma { .. } => Err(SqlError::PragmaBlocked),
        _ => Err(SqlError::ReadonlyViolation),
    }
}

/// Reports whether parsed `SHOW` words are `[COUNT] WARNINGS` or `[COUNT] ERRORS`.
///
/// Backs up [`Show::classify`], which reads tokens instead of parsed words.
fn is_diagnostics(variable: &[Ident]) -> bool {
    let list = |part: &Ident| part.value.eq_ignore_ascii_case("warnings") || part.value.eq_ignore_ascii_case("errors");
    match variable {
        [count, part, ..] if count.value.eq_ignore_ascii_case("count") => list(part),
        [part, ..] => list(part),
        [] => false,
    }
}

/// Validates SQL for the write tool, rejecting `USE`, `ATTACH`, `DETACH`, `VACUUM INTO` and NUL bytes.
///
/// On `PostgreSQL`, only a NUL byte is rejected.
///
/// `USE` would change the database of a pooled connection for later
/// queries. `SQLite`'s `ATTACH` opens any file the process can reach, and
/// its `VACUUM INTO` writes a copy of the database to any file the process
/// can write.
/// The SQL is not parsed, so the database reports its own error for
/// syntax the parser does not know (e.g. `MySQL` routine bodies, `DO`).
/// Instead the tokens, executable comments (`/*! … */`, `/*M! … */`)
/// expanded, are split at `;` and any part starting with a refused keyword
/// is refused; the server refuses `USE` inside stored programs anyway. Only
/// `MySQL` and `MariaDB` have `USE`, only `SQLite` has `ATTACH` and
/// `VACUUM INTO`. Comments, characters and `SQLite` variables the server
/// reads otherwise are rejected first, so they cannot hide a refused statement.
///
/// # Errors
///
/// Returns [`SqlError::Parse`] for SQL the tokenizer cannot read,
/// [`SqlError::UnreadableCharacter`] for a NUL byte or SQL the server reads
/// otherwise, [`SqlError::UseBlocked`] if any statement starts with `USE`,
/// [`SqlError::AttachBlocked`] if one starts with `ATTACH` or `DETACH`, or
/// [`SqlError::VacuumIntoBlocked`] for a `VACUUM` with `INTO`.
pub fn validate_write(sql: &str, dialect: Dialect) -> Result<(), SqlError> {
    if has_nul(sql, dialect) {
        return Err(SqlError::UnreadableCharacter);
    }
    let parse_error = |e: TokenizerError| SqlError::Parse(format!("SQL parse error: {e}"));
    let any_starts_with = |tokens: &[Token], keywords: &[Keyword]| {
        tokens
            .split(|token| *token == Token::SemiColon)
            .any(|statement| starts_with(statement, keywords))
    };
    match dialect {
        Dialect::Postgres => Ok(()),
        Dialect::Sqlite => {
            let tokens = dialect.tokenize(sql).map_err(parse_error)?;
            if tokens.iter().any(is_sqlite_space) || has_tcl_variable(&tokens) {
                return Err(SqlError::UnreadableCharacter);
            }
            if any_starts_with(&tokens, &[Keyword::ATTACH, Keyword::DETACH]) {
                return Err(SqlError::AttachBlocked);
            }
            if tokens.split(|token| *token == Token::SemiColon).any(is_vacuum_into) {
                return Err(SqlError::VacuumIntoBlocked);
            }
            Ok(())
        }
        Dialect::Mysql | Dialect::Mariadb => {
            let tokens = dialect.tokenize(sql).map_err(parse_error)?;
            let tokens = expand_mariadb_hints(tokens, dialect).map_err(parse_error)?;
            if tokens.iter().any(is_unreadable) || tokens.windows(2).any(is_cut_comment) {
                return Err(SqlError::UnreadableCharacter);
            }
            if any_starts_with(&tokens, &[Keyword::USE]) {
                return Err(SqlError::UseBlocked);
            }
            Ok(())
        }
    }
}

/// Reports, per `;`-separated statement, whether it is an `INSERT`, `REPLACE`
/// or `DELETE` with `RETURNING`; `None` if the SQL does not tokenize.
///
/// Reads tokens, so it finds a clause the parser cannot place
/// (`DELETE … LIMIT n RETURNING`). Executable comments are expanded whatever
/// their version: the caller must check that the server ran the clause.
#[must_use]
pub fn returning_writes(sql: &str, dialect: Dialect) -> Option<Vec<bool>> {
    let tokens = expand_mariadb_hints(dialect.tokenize(sql).ok()?, dialect).ok()?;
    let keyword = |token: &Token| match token {
        Token::Word(word) => Some(word.keyword),
        _ => None,
    };
    let statements = tokens
        .split(|token| *token == Token::SemiColon)
        .filter_map(|statement| {
            let mut tokens = statement.iter().filter(|token| !matches!(token, Token::Whitespace(_)));
            let first = keyword(tokens.next()?);
            Some(
                matches!(first, Some(Keyword::INSERT | Keyword::REPLACE | Keyword::DELETE))
                    && tokens.any(|token| keyword(token) == Some(Keyword::RETURNING)),
            )
        });
    Some(statements.collect())
}

/// Replaces each `/*M! … */` comment with its tokens, as the tokenizer does for `/*! … */`.
fn expand_mariadb_hints(tokens: Vec<Token>, dialect: Dialect) -> Result<Vec<Token>, TokenizerError> {
    let mut expanded = Vec::with_capacity(tokens.len());
    for token in tokens {
        if let Token::Whitespace(Whitespace::MultiLineComment(comment)) = &token
            && let Some(hint) = comment.strip_prefix("M!").or_else(|| comment.strip_prefix("m!"))
        {
            expanded.extend(dialect.tokenize(hint.trim_start_matches(|c: char| c.is_ascii_digit()))?);
        } else {
            expanded.push(token);
        }
    }
    Ok(expanded)
}

/// Reports whether `pair` is a `#` or `--` comment that an executable comment's `*/` ended.
///
/// The server ends such a comment only at a newline, so it reads past the `*/`.
fn is_cut_comment(pair: &[Token]) -> bool {
    matches!(pair, [Token::Whitespace(Whitespace::SingleLineComment { .. }), next] if *next != Token::Whitespace(Whitespace::Newline))
}

/// Reports whether the first token of `statement` that is not whitespace is one of `keywords`.
fn starts_with(statement: &[Token], keywords: &[Keyword]) -> bool {
    matches!(
        statement.iter().find(|token| !matches!(token, Token::Whitespace(_))),
        Some(Token::Word(word)) if keywords.contains(&word.keyword)
    )
}

/// Reports whether `token` is a word holding a character `SQLite` reads as a space.
///
/// `SQLite` skips U+FEFF and sqlx trims Unicode spaces off the SQL, but the
/// tokenizer reads both as letters, which hides the keyword after them.
fn is_sqlite_space(token: &Token) -> bool {
    let space = |c: char| c == '\u{feff}' || c.is_whitespace();
    matches!(token, Token::Word(word) if word.quote_style.is_none() && word.value.contains(space))
}

/// Reports whether `statement` is a `VACUUM` with `INTO`, which writes a copy of the database to a file.
fn is_vacuum_into(statement: &[Token]) -> bool {
    starts_with(statement, &[Keyword::VACUUM])
        && statement.iter().any(
            |token| matches!(token, Token::Word(word) if word.quote_style.is_none() && word.keyword == Keyword::INTO),
        )
}

/// Reports whether `tokens` hold a `SQLite` Tcl variable with a `(…)` or `::` part.
///
/// `SQLite` reads `$`, `@`, `:` or `#` and a name as one variable, and a
/// `(` after the name continues it up to the next `)` or space, quotes
/// included; `::` joins further name parts. The tokenizer ends the variable
/// at either, so a quote inside `(…)` starts a string that can hide the next
/// statement. No parameter is bound, so such a variable is always `NULL`.
fn has_tcl_variable(tokens: &[Token]) -> bool {
    (0..tokens.len()).any(|start| {
        let rest = match &tokens[start..] {
            [Token::Placeholder(p), rest @ ..] if !p.starts_with('?') => rest,
            [Token::AtSign | Token::Colon | Token::Sharp, rest @ ..] => rest,
            _ => return false,
        };
        let name = |token: &Token| match token {
            Token::Word(word) => word.quote_style.is_none(),
            Token::Number(..) | Token::Placeholder(_) => true,
            _ => false,
        };
        matches!(
            rest.iter().find(|token| !name(token)),
            Some(Token::LParen | Token::DoubleColon)
        )
    })
}

/// Validates that a SQL string contains exactly one statement.
///
/// Unlike [`validate_read`], any statement type is accepted.
///
/// # Errors
///
/// Returns [`SqlError::MultiStatement`] if the input holds more than one
/// statement, [`SqlError::Parse`] if it is empty or fails to parse, and
/// [`SqlError::ExecutableCommentBlocked`] or [`SqlError::UnreadableCharacter`]
/// for SQL the server may read otherwise.
pub fn validate_single_statement(sql: &str, dialect: Dialect) -> Result<(), SqlError> {
    parse_one(sql, dialect).map(drop)
}

/// Validates the query the explain tool wraps in `EXPLAIN [ANALYZE]`.
///
/// `ANALYZE` runs the query, so it must be read-only; a plan alone needs
/// one statement that is not a `PRAGMA`.
///
/// # Errors
///
/// Returns the error of [`validate_read`] or [`validate_single_statement`],
/// [`SqlError::UnreadableCharacter`] for a NUL byte on `SQLite` or
/// `PostgreSQL`, or [`SqlError::PragmaBlocked`] for a `PRAGMA`.
pub fn validate_explain(sql: &str, dialect: Dialect, analyze: bool) -> Result<(), SqlError> {
    if analyze {
        return validate_read(sql, dialect).map(drop);
    }
    if has_nul(sql, dialect) {
        return Err(SqlError::UnreadableCharacter);
    }
    if dialect == Dialect::Sqlite && sqlite_pragma(sql).is_some() {
        return Err(SqlError::PragmaBlocked);
    }
    match parse_one(sql, dialect)? {
        Statement::Pragma { .. } => Err(SqlError::PragmaBlocked),
        _ => Ok(()),
    }
}

fn parse_one(sql: &str, dialect: Dialect) -> Result<Statement, SqlError> {
    parse_single(sql.trim(), dialect)?.ok_or_else(|| SqlError::Parse("Query must contain a statement".into()))
}

/// Parses `sql` and returns its only statement, `None` if it has none.
///
/// First rejects SQL the server may read differently: on `MySQL`/`MariaDB`,
/// executable comments (matched on raw text, string literals included); on
/// every dialect, tokens the server reads otherwise (see [`unreadable`]).
fn parse_single(sql: &str, dialect: Dialect) -> Result<Option<Statement>, SqlError> {
    if has_hints(dialect) && ["/*!", "/*M!", "/*m!"].iter().any(|p| sql.contains(p)) {
        return Err(SqlError::ExecutableCommentBlocked);
    }
    if unreadable(sql, dialect).map_err(|e| SqlError::Parse(format!("SQL parse error: {e}")))? {
        return Err(SqlError::UnreadableCharacter);
    }

    let mut statements =
        Parser::parse_sql(dialect.parser(), sql).map_err(|e| SqlError::Parse(format!("SQL parse error: {e}")))?;

    if statements.len() > 1 {
        return Err(SqlError::MultiStatement);
    }
    Ok(statements.pop())
}

/// Reports whether `sql` holds a NUL byte on `SQLite` or `PostgreSQL`.
///
/// `SQLite` stops reading at the NUL, and sqlx then prepares the rest again
/// forever; `PostgreSQL` refuses the whole query.
fn has_nul(sql: &str, dialect: Dialect) -> bool {
    matches!(dialect, Dialect::Postgres | Dialect::Sqlite) && sql.contains('\0')
}

/// Reports whether `dialect`'s server runs executable comments (`/*! … */`).
fn has_hints(dialect: Dialect) -> bool {
    matches!(dialect, Dialect::Mysql | Dialect::Mariadb)
}

/// Reports whether `sql` holds tokens the server reads otherwise than the parser.
fn unreadable(sql: &str, dialect: Dialect) -> Result<bool, TokenizerError> {
    match dialect {
        Dialect::Mysql | Dialect::Mariadb => Ok(dialect.tokenize(sql)?.iter().any(is_unreadable)),
        // The server reads `U&"` only with no space between.
        Dialect::Postgres if sql.contains("&\"") => Ok(dialect.tokenize(sql)?.windows(3).any(is_unicode_ident)),
        Dialect::Sqlite if sql.contains(['$', '@', ':', '#']) => Ok(has_tcl_variable(&dialect.tokenize(sql)?)),
        Dialect::Postgres | Dialect::Sqlite => Ok(false),
    }
}

/// Reports whether `tokens` start a `PostgreSQL` Unicode-escaped identifier (`U&"…"`).
///
/// The parser leaves its escapes undecoded, so the name it checks is not the
/// one the server runs.
fn is_unicode_ident(tokens: &[Token]) -> bool {
    matches!(tokens, [Token::Word(u), Token::Ampersand, Token::Word(name)]
        if u.quote_style.is_none() && u.value.eq_ignore_ascii_case("u") && name.quote_style == Some('"'))
}

/// Reports whether `token` holds text the `MySQL` server reads otherwise.
///
/// The server starts a `--` comment only at an ASCII space or control
/// character (the tokenizer also at a Unicode space such as `U+00A0`), and
/// ends a `--` or `#` comment at a NUL byte. A character the tokenizer
/// cannot read (`Token::Char`), such as a control character that starts a
/// `--` comment on the server only, is rejected too.
fn is_unreadable(token: &Token) -> bool {
    match token {
        Token::Char(_) => true,
        Token::Whitespace(Whitespace::SingleLineComment { prefix, comment }) => {
            let server_comment = |ch: char| ch.is_ascii_whitespace() || ch.is_ascii_control();
            comment.contains('\0') || (prefix == "--" && !comment.starts_with(server_comment))
        }
        _ => false,
    }
}

/// Rejects data-modifying CTEs, `SELECT ... INTO` and, if `stmt` runs, row-locking clauses anywhere inside it.
fn check_data_modifying_queries(stmt: &Statement, runs: bool) -> Result<(), SqlError> {
    match stmt.visit(&mut DataModifyingQueryChecker { nested: false, runs }) {
        ControlFlow::Break(err) => Err(err),
        ControlFlow::Continue(()) => Ok(()),
    }
}

struct DataModifyingQueryChecker {
    /// The checked statement itself was visited; later statements are nested in it.
    nested: bool,
    runs: bool,
}

impl Visitor for DataModifyingQueryChecker {
    type Break = SqlError;

    fn pre_visit_statement(&mut self, stmt: &Statement) -> ControlFlow<Self::Break> {
        // Nested statements (e.g. `WITH x AS (DELETE ... RETURNING *)`) must be queries.
        if !std::mem::replace(&mut self.nested, true) || matches!(stmt, Statement::Query(_)) {
            ControlFlow::Continue(())
        } else {
            ControlFlow::Break(SqlError::ReadonlyViolation)
        }
    }

    fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<Self::Break> {
        // MySQL and MariaDB read-only transactions let shared locks through.
        if query.locks.is_empty() || !self.runs {
            ControlFlow::Continue(())
        } else {
            ControlFlow::Break(SqlError::LockClauseBlocked)
        }
    }

    fn pre_visit_select(&mut self, select: &Select) -> ControlFlow<Self::Break> {
        // `SELECT ... INTO new_table` creates a table on PostgreSQL.
        if select.into.is_some() {
            return ControlFlow::Break(SqlError::ReadonlyViolation);
        }
        ControlFlow::Continue(())
    }
}

/// Functions that read or write server files, mutate state, reach the network, or run SQL text.
///
/// Matched case-insensitively against the last segment of the function name.
/// Only direct calls are seen, not calls made inside user-defined functions.
const DANGEROUS_FUNCTIONS: &[&str] = &[
    // MySQL / MariaDB
    "load_file",
    "get_lock",
    // PostgreSQL
    "pg_cancel_backend",
    "pg_terminate_backend",
    "pg_reload_conf",
    "pg_rotate_logfile",
    "pg_switch_wal",
    "pg_promote",
    "pg_log_backend_memory_contexts",
    "pg_logical_emit_message",
    "pg_read_file",
    "pg_read_binary_file",
    "pg_stat_file",
    "pg_stat_statements_reset",
    "lo_import",
    "lo_export",
    // Large-object writes: PostgreSQL before 16 runs them in read-only transactions.
    "lo_creat",
    "lo_create",
    "lo_from_bytea",
    "lo_put",
    "lowrite",
    "lo_truncate",
    "lo_truncate64",
    "lo_unlink",
    // Sequence writes
    "nextval",
    "setval",
    // Run SQL the validator never sees: passed as text, or an open cursor's
    "query_to_xml",
    "query_to_xmlschema",
    "query_to_xml_and_xmlschema",
    "cursor_to_xml",
    "cursor_to_xmlschema",
    "ts_stat",
    "ts_rewrite", // every overload, the safe `tsquery` form included
    "connectby",
    "xpath_table",
    "crosstab",
    "crosstab2",
    "crosstab3",
    "crosstab4",
    "set_config",
    // SQLite (CLI / extension functions)
    "readfile",
    "writefile",
    "load_extension",
    "pragma_optimize", // runs ANALYZE
];

/// Function name prefixes blocked in addition to [`DANGEROUS_FUNCTIONS`].
const DANGEROUS_FUNCTION_PREFIXES: &[&str] = &[
    // Run SQL in another session, outside the read-only transaction
    "dblink",
    "pg_background",
    // PostgreSQL server files: directory listings and adminpack
    "pg_ls_",
    "pg_file_",
    // PostgreSQL session locks
    "pg_advisory",
    "pg_try_advisory",
    // PostgreSQL server administration (restore points, replication slots, statistics)
    "pg_create_",
    "pg_drop_",
    "pg_copy_",
    "pg_replication_",
    "pg_stat_reset",
    "pg_wal_replay_",
    "pg_backup_",
];

/// SQL value functions PostgreSQL parses from a bare keyword, in `FROM` too.
const VALUE_FUNCTIONS: &[&str] = &[
    "current_catalog",
    "current_date",
    "current_role",
    "current_schema",
    "current_time",
    "current_timestamp",
    "current_user",
    "localtime",
    "localtimestamp",
    "session_user",
    "system_user",
    "user",
];

fn check_dangerous_functions(stmt: &Statement, dialect: Dialect) -> Result<(), SqlError> {
    let scalar_rows = dialect == Dialect::Postgres && stmt.visit(&mut ScalarRows).is_break();
    match stmt.visit(&mut DangerousFunctionChecker { dialect, scalar_rows }) {
        ControlFlow::Break(err) => Err(err),
        ControlFlow::Continue(()) => Ok(()),
    }
}

fn dangerous_function(name: &ObjectName) -> Option<SqlError> {
    // Match the last segment so quoting (`LOAD_FILE`) or schema prefixes (pg_catalog.) don't evade it.
    let last = name.0.last()?;
    match last.as_ident() {
        Some(ident) => dangerous_name(&ident.value),
        None => dangerous_name(&last.to_string()),
    }
}

fn dangerous_name(func: &str) -> Option<SqlError> {
    let func = func.to_ascii_lowercase();
    if func == "load_file" {
        return Some(SqlError::LoadFileBlocked);
    }
    blocked(&func).then_some(SqlError::DangerousFunctionBlocked(func))
}

/// Refuses attribute notation `.name` for a dangerous `name`.
fn attribute_call(name: &Ident) -> Option<SqlError> {
    let func = Dialect::Postgres.normalize(name);
    blocked(&func).then_some(SqlError::AttributeNotationBlocked(func))
}

/// The last name of a dotted `expr`: `s.nextval`, or `"s"."nextval"`, whose
/// double-quoted names the parser reads as strings.
fn last_dotted_name(expr: &Expr) -> Option<&str> {
    match expr {
        Expr::CompoundIdentifier(parts) if let [_, .., last] = parts.as_slice() => Some(&last.value),
        Expr::CompoundFieldAccess { access_chain, .. } => match access_chain.last()? {
            AccessExpr::Dot(
                Expr::Identifier(Ident { value, .. })
                | Expr::Value(ValueWithSpan {
                    value: Value::DoubleQuotedString(value),
                    ..
                }),
            ) => Some(value),
            _ => None,
        },
        _ => None,
    }
}

fn blocked(func: &str) -> bool {
    DANGEROUS_FUNCTIONS.contains(&func)
        || DANGEROUS_FUNCTION_PREFIXES
            .iter()
            .any(|prefix| func.starts_with(prefix))
}

fn stop(found: Option<SqlError>) -> ControlFlow<SqlError> {
    found.map_or(ControlFlow::Continue(()), ControlFlow::Break)
}

struct DangerousFunctionChecker {
    dialect: Dialect,
    /// A `FROM` item's row may be a scalar.
    scalar_rows: bool,
}

impl Visitor for DangerousFunctionChecker {
    type Break = SqlError;

    fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<Self::Break> {
        match expr {
            Expr::Function(Function { name, .. }) => stop(dangerous_function(name)),
            // `PostgreSQL` attribute notation: `(x).name` calls `name(x)` unless `x` has a field `name`.
            Expr::CompoundFieldAccess { access_chain, .. } if self.dialect == Dialect::Postgres => {
                stop(access_chain.iter().find_map(|access| match access {
                    AccessExpr::Dot(Expr::Identifier(name)) => attribute_call(name),
                    _ => None,
                }))
            }
            // `rel.name` calls `name(rel)` unless `rel` has a column `name`. Scopes
            // are not tracked: one scalar row anywhere refuses every `rel.name`.
            Expr::CompoundIdentifier(parts)
                if let [_, name] = parts.as_slice()
                    && self.scalar_rows =>
            {
                stop(attribute_call(name))
            }
            // MariaDB under `sql_mode=ORACLE` runs `s.nextval`, `db.s.nextval` and, with its
            // `ANSI_QUOTES`, `"s"."nextval"` as `NEXTVAL(…)`, before any column lookup. The
            // session's mode is unknown, and a `mysql` backend may reach a MariaDB server.
            _ if matches!(self.dialect, Dialect::Mysql | Dialect::Mariadb)
                && last_dotted_name(expr).is_some_and(|name| name.eq_ignore_ascii_case("nextval")) =>
            {
                ControlFlow::Break(SqlError::SequenceNotationBlocked)
            }
            _ => ControlFlow::Continue(()),
        }
    }

    fn pre_visit_table_factor(&mut self, table_factor: &TableFactor) -> ControlFlow<Self::Break> {
        // Set-returning calls in FROM, e.g. `SELECT * FROM pg_ls_dir('/')`.
        match table_factor {
            TableFactor::Table {
                name, args: Some(_), ..
            }
            | TableFactor::Function { name, .. } => stop(dangerous_function(name)),
            // `SQLite` also runs a pragma function without parentheses.
            TableFactor::Table { name, args: None, .. } if self.dialect == Dialect::Sqlite => stop(
                dangerous_function(name)
                    .filter(|error| matches!(error, SqlError::DangerousFunctionBlocked(f) if f.starts_with("pragma_"))),
            ),
            _ => ControlFlow::Continue(()),
        }
    }
}

/// Breaks at the first `FROM` item whose row may be a scalar.
///
/// Only a provable composite row is safe: no dangerous function takes one.
struct ScalarRows;

impl Visitor for ScalarRows {
    type Break = ();

    fn pre_visit_table_factor(&mut self, table_factor: &TableFactor) -> ControlFlow<Self::Break> {
        match table_factor {
            TableFactor::Table { name, args: None, .. } if !is_value_function(name) => ControlFlow::Continue(()),
            // A join's own items are visited one by one.
            TableFactor::Derived { .. }
            | TableFactor::NestedJoin { .. }
            | TableFactor::XmlTable { .. }
            | TableFactor::JsonTable { .. } => ControlFlow::Continue(()),
            _ => ControlFlow::Break(()),
        }
    }
}

fn is_value_function(name: &ObjectName) -> bool {
    matches!(
        name.0.as_slice(),
        [part] if part.as_ident().is_some_and(|ident| ident.quote_style.is_none()
            && VALUE_FUNCTIONS.iter().any(|kw| ident.value.eq_ignore_ascii_case(kw)))
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    // === Statement classification ===

    #[test]
    fn classifies_select_vs_non_select() {
        assert_eq!(
            validate_read("SELECT 1", Dialect::Mysql).expect("query is valid"),
            StatementKind::Select,
        );
        assert_eq!(
            validate_read("WITH x AS (SELECT 1) SELECT * FROM x", Dialect::Mysql).expect("query is valid"),
            StatementKind::Select,
        );
        assert_eq!(
            validate_read("SELECT 1 UNION SELECT 2", Dialect::Mysql).expect("query is valid"),
            StatementKind::Select,
        );

        for sql in ["DESCRIBE users", "DESC users"] {
            assert_eq!(
                validate_read(sql, Dialect::Mysql).expect("query is valid"),
                StatementKind::NonSelect,
                "{sql}"
            );
        }
        assert_eq!(
            validate_read("EXPLAIN SELECT 1", Dialect::Mysql).expect("query is valid"),
            StatementKind::NonSelect,
        );
    }

    // === SHOW and MySQL lexical guards ===

    #[test]
    fn every_parsed_show_passes() {
        for sql in [
            "SHOW DATABASES",
            "SHOW TABLES",
            "SHOW CHARSET",
            "SHOW CHARACTER SET",
            "SHOW PROCESSLIST",
            "SHOW FULL PROCESSLIST",
            "SHOW CATALOGS",
        ] {
            assert_eq!(
                validate_read(sql, Dialect::Mysql).ok(),
                Some(StatementKind::NonSelect),
                "{sql}"
            );
        }
    }

    #[test]
    fn postgres_show_databases_not_a_write() {
        assert!(
            !matches!(
                validate_read("SHOW DATABASES", Dialect::Postgres),
                Err(SqlError::ReadonlyViolation)
            ),
            "SHOW DATABASES should not be classified as a write"
        );
    }

    #[test]
    fn diagnostics_are_blocked() {
        for sql in [
            "SHOW WARNINGS",
            "show warnings",
            "SHOW WARNINGS LIMIT 5",
            "SHOW ERRORS",
            "SHOW ERRORS LIMIT 1, 2",
            "SHOW COUNT(*) WARNINGS",
            "SHOW COUNT(*) ERRORS",
            "show count(*) errors",
            "SHOW COUNT ( * ) WARNINGS",
            "SHOW /*x*/ WARNINGS",
            "SHOW\nWARNINGS",
            "SHOW WARNINGS LIMIT 1 OFFSET 2",
        ] {
            assert_matches!(
                validate_read(sql, Dialect::Mysql),
                Err(SqlError::DiagnosticsBlocked),
                "{sql}"
            );
        }
        assert_matches!(
            validate_read("SHOW WARNINGS", Dialect::Postgres),
            Err(SqlError::DiagnosticsBlocked)
        );
        assert_matches!(
            validate_read("SHOW WARNINGS", Dialect::Sqlite),
            Err(SqlError::DiagnosticsBlocked)
        );
        assert!(validate_read("SHOW VARIABLES", Dialect::Mysql).is_ok());
        assert!(validate_read("SHOW INDEX FROM errors", Dialect::Mysql).is_ok());
        assert!(validate_read("SHOW COLUMNS FROM errors", Dialect::Mysql).is_ok());
        assert!(validate_read("SHOW VARIABLES LIKE 'warnings'", Dialect::Mysql).is_ok());
        assert!(validate_read("SHOW WARNINGS_X", Dialect::Mysql).is_ok());
        assert!(validate_read("SHOW TABLE STATUS FROM warnings", Dialect::Mysql).is_ok());
        assert!(validate_read("SHOW search_path", Dialect::Postgres).is_ok());
        // A quoted word is no keyword, but the parsed word still names WARNINGS.
        assert_matches!(
            validate_read("SHOW `WARNINGS`", Dialect::Mysql),
            Err(SqlError::DiagnosticsBlocked)
        );
        assert_matches!(
            validate_read("SHOW WARNINGS", Dialect::Mariadb),
            Err(SqlError::DiagnosticsBlocked)
        );
        assert_matches!(
            validate_read("EXPLAIN SHOW WARNINGS", Dialect::Mysql),
            Err(SqlError::DiagnosticsBlocked)
        );
    }

    #[test]
    fn show_filters_are_checked() {
        for (sql, expected) in [
            (
                "SHOW DATABASES WHERE LOAD_FILE('/etc/passwd') IS NOT NULL",
                SqlError::LoadFileBlocked,
            ),
            (
                "SHOW VARIABLES WHERE GET_LOCK('a', 1)",
                SqlError::DangerousFunctionBlocked("get_lock".into()),
            ),
            (
                "SHOW TABLES WHERE NEXTVAL(s) > 0",
                SqlError::DangerousFunctionBlocked("nextval".into()),
            ),
            ("SHOW TABLES WHERE s.nextval > 0", SqlError::SequenceNotationBlocked),
            (
                "SHOW COLUMNS FROM t WHERE 1 IN (SELECT id FROM t FOR SHARE)",
                SqlError::LockClauseBlocked,
            ),
            (
                "SHOW STATUS WHERE 1 IN (SELECT LOAD_FILE('/etc/passwd'))",
                SqlError::LoadFileBlocked,
            ),
        ] {
            for dialect in [Dialect::Mysql, Dialect::Mariadb] {
                let result = validate_read(sql, dialect);
                assert_eq!(
                    result.as_ref().map_err(ToString::to_string),
                    Err(expected.to_string()),
                    "{dialect:?} {sql:?}"
                );
            }
        }
        for sql in [
            "SHOW TABLES WHERE Tables_in_app LIKE 'a%'",
            "SHOW VARIABLES WHERE Variable_name = 'version'",
            "SHOW COLUMNS FROM t WHERE Field IN (SELECT name FROM u)",
        ] {
            assert_matches!(
                validate_read(sql, Dialect::Mysql),
                Ok(StatementKind::NonSelect),
                "{sql:?}"
            );
        }
    }

    /// Asserts that both `MySQL` dialects and the single-statement check refuse `sql`.
    fn assert_unreadable(sql: &str) {
        for dialect in [Dialect::Mysql, Dialect::Mariadb] {
            assert_matches!(
                validate_read(sql, dialect),
                Err(SqlError::UnreadableCharacter),
                "{sql:?}"
            );
        }
        assert_matches!(
            validate_single_statement(sql, Dialect::Mysql),
            Err(SqlError::UnreadableCharacter),
            "{sql:?}"
        );
    }

    #[test]
    fn control_characters_are_blocked_on_mysql() {
        // The server starts a `--` comment at a control character; the parser does not.
        for sql in [
            "SHOW --\x01\nWARNINGS",
            "SHOW --\x7f\nERRORS",
            "SHOW --\x00\nWARNINGS",
            "SHOW --\x1f\nCOUNT(*) WARNINGS",
            "SHOW\x01WARNINGS",
            "SHOW COUNT(*) --\x01\nWARNINGS",
            "SHOW --\x01\nTABLES",
            "SELECT 1 --\x01\n",
        ] {
            assert_unreadable(sql);
        }
        assert!(validate_read("SHOW -- x\nTABLES", Dialect::Mysql).is_ok());
        assert!(validate_read("SELECT '\x01'", Dialect::Mysql).is_ok());
    }

    #[test]
    fn unicode_space_comments_are_blocked_on_mysql() {
        // The parser starts a `--` comment at a Unicode space; the server does not.
        for space in ['\u{a0}', '\u{85}', '\u{2000}', '\u{2028}', '\u{3000}'] {
            assert_unreadable(&format!("SELECT 1 --{space};SELECT 2"));
            assert_unreadable(&format!("SHOW --{space}\nWARNINGS"));
        }
        for sql in [
            "SELECT 1 -- \u{a0}x",
            "SELECT 1 --\t\u{a0}x",
            "SELECT 1 # \u{a0}x",
            "SELECT '--\u{a0}'",
            "SELECT 1 /* --\u{a0} */",
        ] {
            assert!(validate_read(sql, Dialect::Mysql).is_ok(), "{sql:?}");
        }
        assert!(validate_read("SELECT 1 --\u{a0}", Dialect::Postgres).is_ok());
    }

    #[test]
    fn nul_in_line_comments_is_blocked_on_mysql() {
        // The server ends a `--` or `#` comment at a NUL byte; the parser does not.
        for sql in [
            "SELECT 1 AS a -- \0, 2 AS b",
            "SELECT 1 AS a # \0, 2 AS b",
            "SELECT 1 AS a -- x\0\n, 2 AS b",
        ] {
            assert_unreadable(sql);
        }
        for sql in ["SELECT 1 AS a /* \0 */, 2 AS b", "SELECT '\0' AS a"] {
            assert!(validate_read(sql, Dialect::Mysql).is_ok(), "{sql:?}");
        }
    }

    #[test]
    fn nul_is_blocked_on_sqlite_and_postgres() {
        for dialect in [Dialect::Sqlite, Dialect::Postgres] {
            for sql in ["SELECT 1 AS a -- x\0y", "SELECT 1\0y", "PRAGMA user_version -- x\0y"] {
                assert_matches!(
                    validate_read(sql, dialect),
                    Err(SqlError::UnreadableCharacter),
                    "read {dialect:?} {sql:?}"
                );
                assert_matches!(
                    validate_explain(sql, dialect, false),
                    Err(SqlError::UnreadableCharacter),
                    "explain {dialect:?} {sql:?}"
                );
                assert_matches!(
                    validate_explain(sql, dialect, true),
                    Err(SqlError::UnreadableCharacter),
                    "analyze {dialect:?} {sql:?}"
                );
                assert_matches!(
                    validate_write(sql, dialect),
                    Err(SqlError::UnreadableCharacter),
                    "write {dialect:?} {sql:?}"
                );
            }
            assert!(validate_read("SELECT X'00'", dialect).is_ok(), "{dialect:?}");
            assert!(
                validate_write("INSERT INTO t VALUES (X'00')", dialect).is_ok(),
                "{dialect:?}"
            );
        }
    }

    #[test]
    fn write_rejects_comments_the_server_reads_otherwise() {
        for sql in [
            "INSERT INTO t VALUES (1) --\u{a0}; USE mydb",
            "INSERT INTO t VALUES (1) # \0; USE mydb",
            "INSERT INTO t VALUES (1) --\x01; USE mydb",
        ] {
            assert_matches!(
                validate_write(sql, Dialect::Mysql),
                Err(SqlError::UnreadableCharacter),
                "{sql:?}"
            );
        }
        assert!(validate_write("INSERT INTO t VALUES (1) -- \u{a0}x", Dialect::Mysql).is_ok());
        assert!(validate_write("INSERT INTO t VALUES (1) --\u{a0}x", Dialect::Sqlite).is_ok());
    }

    #[test]
    fn hint_guards_key_on_the_mysql_family() {
        let comment = "SELECT 1 /*!99999 , 2 */";
        let unreadable = "INSERT INTO t VALUES (1) --\u{a0}x";
        for dialect in [Dialect::Mysql, Dialect::Mariadb] {
            assert_matches!(
                validate_single_statement(comment, dialect),
                Err(SqlError::ExecutableCommentBlocked),
                "{dialect:?}"
            );
            assert_matches!(
                validate_write(unreadable, dialect),
                Err(SqlError::UnreadableCharacter),
                "{dialect:?}"
            );
        }
        for dialect in [Dialect::Postgres, Dialect::Sqlite] {
            assert!(
                !matches!(
                    validate_single_statement(comment, dialect),
                    Err(SqlError::ExecutableCommentBlocked)
                ),
                "{dialect:?}"
            );
            assert!(validate_write(unreadable, dialect).is_ok(), "{dialect:?}");
        }
    }

    #[test]
    fn executable_comments_are_blocked_on_mysql() {
        for sql in [
            "SELECT 1 /*M!100000 ; DELETE FROM users */",
            "SELECT 1 /*m!100000 , 2 */",
            "SHOW /*!99999 TABLES */ WARNINGS",
            "SELECT '/*!'",
        ] {
            assert_matches!(
                validate_read(sql, Dialect::Mysql),
                Err(SqlError::ExecutableCommentBlocked),
                "{sql}"
            );
        }
        assert_matches!(
            validate_single_statement("SELECT 1 /*M!100000 ; DELETE FROM users */", Dialect::Mysql),
            Err(SqlError::ExecutableCommentBlocked)
        );
        assert!(validate_read("SELECT 1 /* plain */", Dialect::Mysql).is_ok());
        assert!(validate_read("SELECT /*+ MAX_EXECUTION_TIME(1) */ 1", Dialect::Mysql).is_ok());
        assert!(validate_read("SELECT '/*!'", Dialect::Postgres).is_ok());
        assert!(validate_read("SELECT '/*M!'", Dialect::Sqlite).is_ok());
    }

    #[test]
    fn write_rejects_attach_and_detach_on_sqlite() {
        for sql in [
            "ATTACH DATABASE 'other.db' AS other",
            "attach 'other.db' as other",
            "DETACH DATABASE other",
            "detach other",
            "INSERT INTO t VALUES (1); ATTACH 'other.db' AS other",
            "INSERT INTO t VALUES (1);\n/* x */ -- y\n\tATTACH 'other.db' AS other",
            "SELECT ';'; ATTACH 'other.db' AS other",
        ] {
            assert_matches!(
                validate_write(sql, Dialect::Sqlite),
                Err(SqlError::AttachBlocked),
                "{sql:?}"
            );
        }
        for sql in [
            "INSERT INTO t VALUES ('ATTACH')",
            "INSERT INTO t VALUES (1); SELECT '; ATTACH ''other.db'' AS other'",
            "INSERT INTO t VALUES (1) /* ; ATTACH 'other.db' AS other */",
            "INSERT INTO t VALUES (1) -- ; ATTACH 'other.db' AS other",
            "CREATE TABLE attach (detach INTEGER)",
            "INSERT INTO \"attach\" VALUES (1)",
            "EXPLAIN SELECT 1",
        ] {
            assert!(validate_write(sql, Dialect::Sqlite).is_ok(), "{sql:?}");
        }
    }

    #[test]
    fn write_rejects_what_sqlite_reads_otherwise() {
        for sql in [
            "\u{feff}ATTACH 'other.db' AS other",
            "\u{3000}ATTACH 'other.db' AS other",
            "INSERT INTO t VALUES (1);\u{feff}ATTACH 'other.db' AS other",
        ] {
            assert_matches!(
                validate_write(sql, Dialect::Sqlite),
                Err(SqlError::UnreadableCharacter),
                "{sql:?}"
            );
        }
        assert!(validate_write("INSERT INTO t VALUES ('\u{feff}\u{3000}')", Dialect::Sqlite).is_ok());
    }

    #[test]
    fn sqlite_tcl_variables_are_blocked() {
        for sql in [
            "SELECT $a(');ATTACH ':memory:' AS o;--'",
            "SELECT @a(\");ATTACH ':memory:' AS o;--\"",
            "SELECT :a(');ATTACH ':memory:' AS o;--'",
            "SELECT #a(');ATTACH ':memory:' AS o;--'",
            "SELECT $x::a(');ATTACH \":memory:\" AS o;--')",
            "SELECT $::a(');ATTACH ':memory:' AS o;--'",
            "SELECT :1a(');ATTACH ':memory:' AS o;--'",
            "SELECT $a\u{3000}(');ATTACH ':memory:' AS o;--'",
            "SELECT $a$b(x)",
            "SELECT $a::b",
        ] {
            assert_matches!(
                validate_write(sql, Dialect::Sqlite),
                Err(SqlError::UnreadableCharacter),
                "{sql:?}"
            );
            assert_matches!(
                validate_read(sql, Dialect::Sqlite),
                Err(SqlError::UnreadableCharacter),
                "{sql:?}"
            );
            assert_matches!(
                validate_explain(sql, Dialect::Sqlite, false),
                Err(SqlError::UnreadableCharacter),
                "{sql:?}"
            );
        }
        for sql in [
            "SELECT $a, @b, :c, ?1, ?",
            "SELECT $a + (1)",
            "SELECT @a.b",
            "SELECT a$b(1)",
            "SELECT '$a(', \"@a::b\"",
            "SELECT 1 -- $a(",
        ] {
            assert!(validate_write(sql, Dialect::Sqlite).is_ok(), "{sql:?}");
            assert!(validate_read(sql, Dialect::Sqlite).is_ok(), "{sql:?}");
        }
    }

    #[test]
    fn write_rejects_vacuum_into_on_sqlite() {
        for sql in [
            "VACUUM INTO '/tmp/copy.db'",
            "vacuum main into '/tmp/copy.db'",
            "INSERT INTO t VALUES (1); VACUUM INTO '/tmp/copy.db'",
        ] {
            assert_matches!(
                validate_write(sql, Dialect::Sqlite),
                Err(SqlError::VacuumIntoBlocked),
                "{sql:?}"
            );
        }
        for sql in [
            "VACUUM",
            "VACUUM main",
            "VACUUM \"into\"",
            "INSERT INTO t VALUES (1); VACUUM",
        ] {
            assert!(validate_write(sql, Dialect::Sqlite).is_ok(), "{sql:?}");
        }
    }

    #[test]
    fn test_use_blocked() {
        assert_matches!(validate_read("USE mydb", Dialect::Mysql), Err(SqlError::UseBlocked));
        assert_matches!(validate_write("USE mydb", Dialect::Mysql), Err(SqlError::UseBlocked));
        assert_matches!(
            validate_write("INSERT INTO t VALUES (1); USE mydb", Dialect::Mysql),
            Err(SqlError::UseBlocked)
        );
        assert!(validate_write("INSERT INTO t VALUES (1)", Dialect::Mysql).is_ok());
        assert!(validate_write("SET @x = 1", Dialect::Mysql).is_ok());
        assert!(
            validate_write("DO 1", Dialect::Mysql).is_ok(),
            "unparseable SQL passes through"
        );
    }

    #[test]
    fn write_rejects_use_beside_unparseable_statements() {
        for sql in [
            "DO 1; USE other",
            "USE other; DO 1",
            "DO 1;\n  -- note\n  use `other`",
            "DO 1; /*!50000 USE other */",
        ] {
            assert_matches!(
                validate_write(sql, Dialect::Mysql),
                Err(SqlError::UseBlocked),
                "{sql:?}"
            );
        }
        assert_matches!(
            validate_write("DO 1; USE other; SELECT 'unterminated", Dialect::Mysql),
            Err(SqlError::Parse(_))
        );
        assert!(validate_write("DO 1; SELECT 'USE other'", Dialect::Mysql).is_ok());
        assert!(validate_write("DO 1; /* USE other */ SELECT 1", Dialect::Mysql).is_ok());
        assert!(validate_write("DO 1; SELECT `use` FROM t", Dialect::Mysql).is_ok());
    }

    #[test]
    fn write_rejects_use_in_mariadb_executable_comments() {
        for dialect in [Dialect::Mysql, Dialect::Mariadb] {
            for sql in [
                "DO 1; /*M! USE other */",
                "INSERT INTO t VALUES (1); /*M!100100 use other */",
                "DO 1; /* plain */ /*m! USE other */",
            ] {
                assert_matches!(validate_write(sql, dialect), Err(SqlError::UseBlocked), "{sql:?}");
            }
            assert!(validate_write("/*M!999999\\- enable the sandbox mode */ DO 1", dialect).is_ok());
        }
    }

    #[test]
    fn returning_writes_reads_each_statement() {
        let returning = |sql| returning_writes(sql, Dialect::Mariadb);
        assert_eq!(returning("INSERT INTO t (a) VALUES (1) RETURNING id"), Some(vec![true]));
        assert_eq!(
            returning("REPLACE INTO t (a) VALUES (1) RETURNING id;"),
            Some(vec![true])
        );
        assert_eq!(
            returning("DELETE LOW_PRIORITY QUICK FROM t ORDER BY id LIMIT 2 RETURNING id"),
            Some(vec![true])
        );
        assert_eq!(
            returning("INSERT INTO t (a) VALUES (1) /*M!100500 RETURNING id */; DO 1"),
            Some(vec![true, false])
        );
        assert_eq!(
            returning("INSERT INTO t (a) VALUES (1) /*!99999 RETURNING id */"),
            Some(vec![true])
        );
        assert_eq!(
            returning("SELECT returning FROM t; UPDATE t SET a = 'RETURNING'; INSERT INTO t SELECT `returning` FROM u"),
            Some(vec![false, false, false])
        );
        assert_eq!(returning("INSERT INTO t VALUES ('unterminated"), None);
    }

    #[test]
    fn write_rejects_line_comments_cut_by_executable_comments() {
        for dialect in [Dialect::Mysql, Dialect::Mariadb] {
            for sql in [
                "SELECT 1 /*M! # */ , 'x\n*/; USE other; -- '",
                "SELECT 1 /*!50000 -- */ , 'x\n*/; USE other; -- '",
            ] {
                assert_matches!(
                    validate_write(sql, dialect),
                    Err(SqlError::UnreadableCharacter),
                    "{sql:?}"
                );
            }
            assert!(validate_write("DO 1 /*M! # x\n */ -- end", dialect).is_ok());
        }
    }

    // === Comment bypass attacks ===

    #[test]
    fn test_comment_bypass_single_line() {
        // The comment ends at the newline, so `DELETE` is the alias of `1` in one SELECT.
        let result = validate_read("SELECT 1 -- \nDELETE FROM users", Dialect::Mysql);
        assert_matches!(result, Ok(StatementKind::Select), "{result:?}");
    }

    // === MySQL file access ===

    #[test]
    fn load_file_blocked() {
        for sql in [
            "SELECT LOAD_FILE('/etc/passwd')",
            "SELECT load_file('/etc/passwd')",
            "SELECT LOAD_FILE ('/etc/passwd')",
            "SELECT `LOAD_FILE`('/etc/passwd')",
            "SELECT mysql.LOAD_FILE('/etc/passwd')",
        ] {
            assert_matches!(
                validate_read(sql, Dialect::Mysql),
                Err(SqlError::LoadFileBlocked),
                "expected LoadFileBlocked for {sql:?}"
            );
        }
    }

    #[test]
    fn into_outfile_or_dumpfile_blocked() {
        for sql in [
            "SELECT * FROM users INTO OUTFILE '/tmp/out'",
            "SELECT * FROM users INTO DUMPFILE '/tmp/out'",
        ] {
            assert_matches!(
                validate_read(sql, Dialect::Mysql),
                Err(SqlError::IntoOutfileBlocked),
                "expected IntoOutfileBlocked for {sql:?}"
            );
        }
    }

    #[test]
    fn test_load_file_in_string_allowed() {
        // LOAD_FILE inside a string literal is NOT a function call in the AST
        assert!(validate_read("SELECT 'LOAD_FILE(/etc/passwd)' FROM dual", Dialect::Mysql).is_ok());
    }

    // === Other statements ===

    #[test]
    fn test_set_statement_blocked() {
        assert_matches!(
            validate_read("SET @var = 1", Dialect::Mysql),
            Err(SqlError::ReadonlyViolation)
        );
    }

    #[test]
    fn test_malformed_sql_rejected() {
        let result = validate_read("SELEC * FORM users", Dialect::Mysql);
        assert_matches!(result, Err(SqlError::Parse(_)), "{result:?}");
    }

    // === Every dialect ===

    #[test]
    fn select_allowed_all_dialects() {
        for sql in [
            "SELECT * FROM users",
            "select * from users",
            "SELECT 1",
            "SELECT COUNT(*) FROM t",
            "SELECT * FROM users WHERE id = 1",
            "SELECT * FROM (SELECT 1) AS t",
        ] {
            for dialect in [Dialect::Mysql, Dialect::Postgres, Dialect::Sqlite] {
                assert!(validate_read(sql, dialect).is_ok(), "{dialect:?} should allow {sql:?}");
            }
        }
    }

    #[test]
    fn readonly_violation_all_dialects() {
        for sql in [
            "INSERT INTO users VALUES (1)",
            "UPDATE users SET name = 'x'",
            "DELETE FROM users",
            "DROP TABLE users",
            "CREATE TABLE test (id INT)",
            "/* SELECT */ DELETE FROM users",
            "",
            "   ",
            "-- just a comment",
        ] {
            for dialect in [Dialect::Mysql, Dialect::Postgres, Dialect::Sqlite] {
                let result = validate_read(sql, dialect);
                assert_matches!(
                    result,
                    Err(SqlError::ReadonlyViolation),
                    "{dialect:?} should refuse {sql:?}: {result:?}"
                );
            }
        }
    }

    // === Single-statement guard (explain) ===

    fn assert_single_statement_rules(dialect: Dialect) {
        for sql in [
            "SELECT 1",
            "SELECT 1;",
            "INSERT INTO t (a) VALUES (1)",
            "DELETE FROM t WHERE a = 1",
        ] {
            assert!(
                validate_single_statement(sql, dialect).is_ok(),
                "expected {sql:?} to be accepted"
            );
        }
        for sql in [
            "SELECT 1; CREATE TABLE readonly_probe(i int)",
            "SELECT 1; /* x */ DROP TABLE t",
            "INSERT INTO t (a) VALUES (1); DELETE FROM t",
        ] {
            assert_matches!(
                validate_single_statement(sql, dialect),
                Err(SqlError::MultiStatement),
                "expected MultiStatement for {sql:?}"
            );
        }
    }

    #[test]
    fn single_statement_rules_all_dialects() {
        assert_single_statement_rules(Dialect::Mysql);
        assert_single_statement_rules(Dialect::Postgres);
        assert_single_statement_rules(Dialect::Sqlite);
    }

    #[test]
    fn single_statement_rejects_empty_input() {
        for sql in ["", "   ", ";"] {
            assert_matches!(
                validate_single_statement(sql, Dialect::Postgres),
                Err(SqlError::Parse(_)),
                "expected error for {sql:?}"
            );
        }
    }

    #[test]
    fn multi_statement_blocked_all_dialects() {
        for sql in ["SELECT 1; DROP TABLE x", "SELECT 1; SELECT 2"] {
            for dialect in [Dialect::Mysql, Dialect::Postgres, Dialect::Sqlite] {
                let result = validate_read(sql, dialect);
                assert_matches!(
                    result,
                    Err(SqlError::MultiStatement),
                    "{dialect:?} should refuse {sql:?}: {result:?}"
                );
            }
        }
    }

    // === PostgreSQL only ===

    #[test]
    fn postgres_copy_blocked() {
        for sql in ["COPY users TO '/tmp/out.csv'", "COPY users FROM '/tmp/in.csv'"] {
            let result = validate_read(sql, Dialect::Postgres);
            assert_matches!(
                result,
                Err(SqlError::ReadonlyViolation),
                "Postgres should refuse {sql:?}: {result:?}"
            );
        }
    }

    // === Unicode separators ===

    #[test]
    fn unicode_cyrillic_semicolon_not_misclassified() {
        let sql = "SELECT 1\u{037E} DROP TABLE users";
        let result = validate_read(sql, Dialect::Mysql);
        assert!(
            result.is_err(),
            "SQL with Cyrillic question mark should not silently succeed as single SELECT"
        );
    }

    #[test]
    fn unicode_fullwidth_semicolon_not_a_separator() {
        let sql = "SELECT 1\u{FF1B} DROP TABLE users";
        assert!(
            validate_read(sql, Dialect::Mysql).is_err(),
            "SQL with a fullwidth semicolon should not silently succeed as single SELECT"
        );
    }

    // === Dangerous function deny list ===

    #[test]
    fn dangerous_functions_blocked_all_dialects() {
        for sql in [
            "SELECT pg_read_file('/etc/passwd')",
            "SELECT pg_read_binary_file('/etc/passwd')",
            "SELECT * FROM pg_ls_dir('/')",
            "SELECT pg_ls_dir('/')",
            "SELECT pg_stat_file('/etc/passwd')",
            "SELECT lo_import('/etc/passwd')",
            "SELECT lo_export(1, '/tmp/x')",
            "SELECT lo_creat(-1)",
            "SELECT lo_create(0)",
            "SELECT lo_from_bytea(0, 'x'::bytea)",
            "SELECT pg_catalog.lo_from_bytea(0, 'x'::bytea)",
            "SELECT lo_put(1, 0, 'x'::bytea)",
            "SELECT lowrite(lo_open(1, 131072), 'x'::bytea)",
            "SELECT lo_truncate(lo_open(1, 131072), 0)",
            "SELECT lo_truncate64(lo_open(1, 131072), 0)",
            "SELECT lo_unlink(1)",
            "SELECT setval('s', 1)",
            "SELECT dblink_connect('host=attacker.example')",
            "SELECT * FROM dblink('host=x', 'SELECT 1') AS t(a int)",
            "SELECT readfile('/etc/passwd')",
            "SELECT writefile('/tmp/x', 'data')",
            "SELECT load_extension('/tmp/evil.so')",
            "SELECT PG_READ_FILE('/etc/passwd')",
            "SELECT pg_catalog.pg_read_file('/etc/passwd')",
            "SELECT \"pg_read_file\"('/etc/passwd')",
            "SELECT \"PG_READ_FILE\"('/etc/passwd')",
            "SELECT 1 FROM users WHERE id IN (SELECT setval('s', 1))",
            "WITH c AS (SELECT setval('s', 1)) SELECT * FROM c",
            "SELECT * FROM users, LATERAL pg_ls_dir('/')",
            "SELECT GET_LOCK('x', 10)",
            "SELECT pg_cancel_backend(1)",
            "SELECT pg_terminate_backend(1)",
            "SELECT pg_catalog.pg_terminate_backend(1)",
            "SELECT pg_advisory_lock(1)",
            "SELECT pg_advisory_xact_lock_shared(1)",
            "SELECT pg_try_advisory_lock(1)",
            "SELECT pg_reload_conf()",
            "SELECT pg_switch_wal()",
            "SELECT pg_create_restore_point('x')",
            "SELECT pg_create_physical_replication_slot('s')",
            "SELECT pg_drop_replication_slot('s')",
            "SELECT pg_stat_reset()",
            "SELECT pg_log_backend_memory_contexts(1)",
        ] {
            for (name, result) in [
                ("MySQL", validate_read(sql, Dialect::Mysql)),
                ("Postgres", validate_read(sql, Dialect::Postgres)),
                ("SQLite", validate_read(sql, Dialect::Sqlite)),
            ] {
                // Some dialects can't parse every form; a parse error is also a rejection.
                assert!(result.is_err(), "{name} should block {sql:?}, got {result:?}");
                assert!(
                    !matches!(result, Err(SqlError::ReadonlyViolation)),
                    "{name} should flag the function in {sql:?}"
                );
            }
        }
        assert_matches!(
            validate_read("SELECT pg_read_file('/etc/passwd')", Dialect::Postgres),
            Err(SqlError::DangerousFunctionBlocked(f)) if f == "pg_read_file"
        );
    }

    #[test]
    fn postgres_sql_text_and_server_file_functions_blocked() {
        for (sql, func) in [
            ("SELECT query_to_xml('SELECT 1', true, false, '')", "query_to_xml"),
            (
                "SELECT query_to_xmlschema('SELECT 1', true, false, '')",
                "query_to_xmlschema",
            ),
            (
                "SELECT query_to_xml_and_xmlschema('SELECT 1', true, false, '')",
                "query_to_xml_and_xmlschema",
            ),
            ("SELECT cursor_to_xml('c', 1, true, false, '')", "cursor_to_xml"),
            (
                "SELECT cursor_to_xmlschema('c', true, false, '')",
                "cursor_to_xmlschema",
            ),
            ("SELECT ts_stat('SELECT 1')", "ts_stat"),
            ("SELECT * FROM ts_stat('SELECT 1')", "ts_stat"),
            (
                "SELECT ts_rewrite('a & b'::tsquery, 'a'::tsquery, 'c'::tsquery)",
                "ts_rewrite",
            ),
            ("SELECT * FROM crosstab('SELECT 1') AS ct(a text, b int)", "crosstab"),
            ("SELECT * FROM crosstab2('SELECT 1')", "crosstab2"),
            ("SELECT * FROM crosstab4('SELECT 1')", "crosstab4"),
            (
                "SELECT * FROM connectby('t', 'id', 'parent', '1', 0) AS c(id text, parent text, level int)",
                "connectby",
            ),
            (
                "SELECT * FROM xpath_table('id', 'doc', 't', '/a', 'true') AS x(id int, a text)",
                "xpath_table",
            ),
            ("SELECT set_config('work_mem', '1MB', false)", "set_config"),
            ("SELECT pg_background_launch('DELETE FROM t')", "pg_background_launch"),
            ("SELECT * FROM pg_ls_dir('/')", "pg_ls_dir"),
            ("SELECT pg_file_write('/tmp/x', 'data', false)", "pg_file_write"),
            ("SELECT pg_stat_statements_reset()", "pg_stat_statements_reset"),
        ] {
            assert_matches!(
                validate_read(sql, Dialect::Postgres),
                Err(SqlError::DangerousFunctionBlocked(f)) if f == func,
                "{sql:?}"
            );
        }
    }

    #[test]
    fn nextval_blocked() {
        for sql in [
            "SELECT nextval('s')",
            "SELECT * FROM nextval('s')",
            "EXPLAIN ANALYZE SELECT nextval('s')",
        ] {
            assert_matches!(
                validate_read(sql, Dialect::Postgres),
                Err(SqlError::DangerousFunctionBlocked(f)) if f == "nextval",
                "{sql:?}"
            );
        }
        assert_matches!(
            validate_read("SELECT ('s').nextval", Dialect::Postgres),
            Err(SqlError::AttributeNotationBlocked(f)) if f == "nextval"
        );
        assert_matches!(
            validate_read("SELECT NEXTVAL(s)", Dialect::Mariadb),
            Err(SqlError::DangerousFunctionBlocked(f)) if f == "nextval"
        );
        for sql in [
            "SELECT currval('s')",
            "SELECT lastval()",
            "SELECT pg_sequence_last_value('s')",
        ] {
            assert_matches!(validate_read(sql, Dialect::Postgres), Ok(_), "{sql:?}");
        }
    }

    #[test]
    fn oracle_mode_nextval_blocked() {
        for sql in [
            "SELECT s.nextval",
            "SELECT s.NEXTVAL FROM dual",
            "SELECT db.s.nextval",
            "SELECT `s`.`NextVal`",
            "SELECT s . nextval",
            "SELECT s./* c */nextval",
            "SELECT * FROM t WHERE id = s.nextval",
            "SELECT 1 FROM t ORDER BY s.nextval",
            "SELECT CAST(s.nextval AS CHAR)",
            "EXPLAIN ANALYZE SELECT s.nextval",
            // `ANSI_QUOTES`, part of `ORACLE`, makes `"s"` an identifier.
            "SELECT \"s\".nextval",
            "SELECT \"s\".\"nextval\"",
            "SELECT \"db\".\"s\".\"NEXTVAL\"",
        ] {
            for dialect in [Dialect::Mariadb, Dialect::Mysql] {
                assert_matches!(
                    validate_read(sql, dialect),
                    Err(SqlError::SequenceNotationBlocked),
                    "{dialect:?} {sql:?}"
                );
            }
        }
        // Not a sequence call: `currval`, another last name, an unqualified column.
        for sql in [
            "SELECT s.currval",
            "SELECT t.nextval_x FROM t",
            "SELECT s.nextval.x",
            "SELECT nextval FROM t",
        ] {
            assert_matches!(validate_read(sql, Dialect::Mariadb), Ok(_), "{sql:?}");
        }
        for dialect in [Dialect::Postgres, Dialect::Sqlite] {
            assert_matches!(validate_read("SELECT t.nextval FROM t", dialect), Ok(_), "{dialect:?}");
        }
    }

    #[test]
    fn dangerous_function_names_in_strings_or_columns_allowed() {
        for sql in [
            "SELECT 'pg_read_file(/etc/passwd)'",
            "SELECT setval_count FROM users",
            "SELECT * FROM generate_series(1, 10)",
            "SELECT nextval_hint, upper(name) FROM users",
            "SELECT current_setting('work_mem')",
            "SELECT crosstab_total FROM t",
            "SELECT crosstab_sales(1)",
            "SELECT * FROM pg_file_settings",
        ] {
            assert!(
                validate_read(sql, Dialect::Postgres).is_ok(),
                "expected {sql:?} to be allowed"
            );
        }
    }

    #[test]
    fn postgres_attribute_notation_calls_blocked() {
        for (sql, func) in [
            ("SELECT (12345).pg_terminate_backend", "pg_terminate_backend"),
            ("SELECT ('/etc/passwd').pg_read_file", "pg_read_file"),
            ("SELECT (16400::oid).lo_unlink", "lo_unlink"),
            ("SELECT (1).pg_advisory_lock", "pg_advisory_lock"),
            ("SELECT ((1)).PG_ADVISORY_LOCK", "pg_advisory_lock"),
            ("SELECT ('/etc/passwd').\"pg_read_file\"", "pg_read_file"),
            // After a subscript or a field, and with a chain after the call.
            ("SELECT a[1].lo_unlink FROM t", "lo_unlink"),
            ("SELECT (t).x.pg_read_file FROM t", "pg_read_file"),
            ("SELECT (x).lo_unlink.y FROM t", "lo_unlink"),
            ("SELECT (t.*).pg_read_file FROM t", "pg_read_file"),
            // The whole row of a function in `FROM` is its scalar result.
            (
                "SELECT g.pg_advisory_lock FROM generate_series(7, 7) AS g",
                "pg_advisory_lock",
            ),
            (
                "SELECT G.pg_advisory_lock FROM pg_catalog.generate_series(7, 7) g",
                "pg_advisory_lock",
            ),
            (
                "SELECT generate_series.pg_advisory_lock FROM generate_series(7, 7)",
                "pg_advisory_lock",
            ),
            ("SELECT u.lo_unlink FROM unnest(ARRAY[16400]::oid[]) AS u", "lo_unlink"),
            ("SELECT unnest.lo_unlink FROM unnest(ARRAY[16400]::oid[])", "lo_unlink"),
            (
                "SELECT 1 FROM t, generate_series(1, 1) g WHERE g.pg_advisory_lock IS NULL",
                "pg_advisory_lock",
            ),
            (
                "SELECT (SELECT g.pg_advisory_lock) FROM generate_series(7, 7) g",
                "pg_advisory_lock",
            ),
            ("EXPLAIN SELECT (1).pg_advisory_lock", "pg_advisory_lock"),
            ("SELECT ('select 1').ts_stat", "ts_stat"),
            // SQL value functions in `FROM` yield a scalar, not a table's row.
            ("SELECT x.pg_read_file FROM CURRENT_USER x", "pg_read_file"),
            // Any other `FROM` item, e.g. `CAST(…)` or `COALESCE(…)`, may be a scalar too.
            (
                "SELECT text.pg_read_file FROM CAST('/etc/passwd' AS text)",
                "pg_read_file",
            ),
            (
                "SELECT coalesce.pg_read_file FROM COALESCE('/etc/passwd')",
                "pg_read_file",
            ),
            // Fail closed: no scope tracking, so a table beside a function is refused too.
            ("SELECT t.pg_read_file FROM t, generate_series(1, 1) g", "pg_read_file"),
            (
                "SELECT s.pg_read_file FROM (SELECT * FROM generate_series(1, 1)) s",
                "pg_read_file",
            ),
            // Case, comment and whitespace variants.
            ("SELECT ('/etc/passwd') . PG_READ_FILE", "pg_read_file"),
            ("SELECT ('/etc/passwd')./*c*/pg_read_file", "pg_read_file"),
            ("SELECT x.\nPg_Read_File FROM current_user x", "pg_read_file"),
            ("SELECT (x).\"pg_read_file\" FROM t", "pg_read_file"),
            ("SELECT g.\"pg_read_file\" FROM generate_series(1, 1) g", "pg_read_file"),
        ] {
            assert_matches!(
                validate_read(sql, Dialect::Postgres),
                Err(SqlError::AttributeNotationBlocked(f)) if f == func,
                "{sql:?}"
            );
        }
        for keyword in VALUE_FUNCTIONS {
            let sql = format!("SELECT x.pg_read_file FROM {keyword} x");
            assert_matches!(
                validate_read(&sql, Dialect::Postgres),
                Err(SqlError::AttributeNotationBlocked(f)) if f == "pg_read_file",
                "{sql:?}"
            );
        }
    }

    #[test]
    fn postgres_unicode_escaped_identifiers_blocked() {
        for sql in [
            r#"SELECT U&"\0070g_read_file"('/etc/passwd')"#,
            r#"SELECT ('/etc/passwd').u&"\0070g_read_file""#,
            r#"SELECT g.U&"\0070g_advisory_lock" FROM generate_series(7, 7) AS g"#,
            r#"SELECT U&"!0070g_read_file" UESCAPE '!'('/etc/passwd')"#,
            r#"EXPLAIN SELECT U&"\0070g_read_file"('/etc/passwd')"#,
        ] {
            assert_matches!(
                validate_read(sql, Dialect::Postgres),
                Err(SqlError::UnreadableCharacter),
                "{sql:?}"
            );
        }
        assert_matches!(
            validate_single_statement(r#"SELECT U&"\0070g_read_file"('/etc/passwd')"#, Dialect::Postgres),
            Err(SqlError::UnreadableCharacter)
        );
        // `&` with spaces is the operator; `U&'…'` strings are decoded by the parser.
        for sql in [r#"SELECT u & "x" FROM t"#, r"SELECT U&'\0041'"] {
            assert_matches!(validate_read(sql, Dialect::Postgres), Ok(_), "{sql:?}");
        }
    }

    #[test]
    fn attribute_notation_of_allowed_names_passes() {
        for sql in [
            "SELECT (x).upper FROM t",
            "SELECT (r).city, a[1].city FROM t",
            "SELECT t.setval_count FROM t",
            // The whole row of a table, subquery or CTE is a composite, which
            // no blocked function takes; and a column always wins over a call.
            "SELECT c.dblink_url, o.setval FROM conns c JOIN o ON true",
            "SELECT t.pg_read_file FROM t",
            "SELECT public.t.lo_unlink FROM public.t",
            "SELECT s.pg_advisory_lock FROM (SELECT 1) s",
            "WITH w AS (SELECT 1) SELECT w.pg_advisory_lock FROM w",
            // Only the last name of a dotted name can be a call.
            "SELECT pg_read_file.a FROM pg_read_file",
            "SELECT lo_unlink.t.a FROM lo_unlink.t",
            // A whole-row reference, not a call.
            "SELECT (c).relname FROM (SELECT c FROM pg_class c) s",
            // A quoted name keeps its case, so it names no blocked function.
            "SELECT (x).\"PG_READ_FILE\" FROM t",
            "SELECT g.\"Pg_Read_File\" FROM generate_series(1, 1) g",
            // Quoted or qualified, these name relations, not SQL value functions.
            "SELECT x.pg_read_file FROM \"current_user\" x",
            "SELECT x.pg_read_file FROM public.current_user x",
            // Joins, XMLTABLE and JSON_TABLE yield composite rows.
            "SELECT j.pg_read_file FROM (a JOIN b ON true) j",
            "SELECT x.pg_read_file FROM XMLTABLE('/r' PASSING '<r/>' COLUMNS a int) x",
            "SELECT x.pg_read_file FROM JSON_TABLE('[]', '$[*]' COLUMNS (a int PATH '$')) x",
            // The workarounds the error suggests.
            "SELECT pg_read_file FROM t, generate_series(1, 1) g",
            "SELECT to_jsonb(x) ->> 'pg_read_file' FROM t",
            // Allowed names stay allowed over any `FROM` item.
            "SELECT g.upper FROM generate_series(1, 1) g",
        ] {
            assert_matches!(validate_read(sql, Dialect::Postgres), Ok(_), "{sql:?}");
        }
        // Only PostgreSQL reads a dotted name as a call.
        for dialect in [Dialect::Mysql, Dialect::Mariadb, Dialect::Sqlite] {
            assert_matches!(
                validate_read("SELECT t.lo_unlink FROM t", dialect),
                Ok(_),
                "{dialect:?}"
            );
        }
    }

    // === EXPLAIN wraps (GHSA-mw95-r87r-7ggf) ===

    #[test]
    fn explain_of_write_blocked_all_dialects() {
        for sql in [
            "EXPLAIN DELETE FROM users",
            "EXPLAIN ANALYZE DELETE FROM users",
            "EXPLAIN ANALYZE INSERT INTO users VALUES (1)",
            "EXPLAIN ANALYZE UPDATE users SET admin = true",
            "EXPLAIN ANALYZE DROP TABLE users",
        ] {
            for result in [
                validate_read(sql, Dialect::Mysql),
                validate_read(sql, Dialect::Postgres),
                validate_read(sql, Dialect::Sqlite),
            ] {
                assert!(result.is_err(), "expected {sql:?} to be blocked, got {result:?}");
            }
        }
    }

    #[test]
    fn postgres_explain_options_of_write_blocked() {
        for sql in [
            "EXPLAIN (ANALYZE) UPDATE users SET admin = true",
            "EXPLAIN (ANALYZE TRUE, FORMAT JSON) DELETE FROM users",
            "EXPLAIN ANALYZE WITH x AS (DELETE FROM users RETURNING *) SELECT * FROM x",
            "EXPLAIN ANALYZE SELECT * INTO evil FROM users",
        ] {
            assert_matches!(
                validate_read(sql, Dialect::Postgres),
                Err(SqlError::ReadonlyViolation),
                "expected ReadonlyViolation for {sql:?}"
            );
        }
    }

    #[test]
    fn explain_of_read_allowed() {
        for sql in ["EXPLAIN SELECT 1", "EXPLAIN ANALYZE SELECT * FROM users"] {
            assert_eq!(
                validate_read(sql, Dialect::Mysql).expect("query is valid"),
                StatementKind::NonSelect
            );
            assert_eq!(
                validate_read(sql, Dialect::Postgres).expect("query is valid"),
                StatementKind::NonSelect
            );
        }
        assert_eq!(
            validate_read("EXPLAIN (ANALYZE, FORMAT JSON) SELECT 1", Dialect::Postgres).expect("query is valid"),
            StatementKind::NonSelect,
        );
        assert_eq!(
            validate_read("EXPLAIN QUERY PLAN SELECT 1", Dialect::Sqlite).expect("query is valid"),
            StatementKind::NonSelect,
        );
    }

    #[test]
    fn explain_checks_dangerous_functions() {
        assert_matches!(
            validate_read("EXPLAIN ANALYZE SELECT LOAD_FILE('/etc/passwd')", Dialect::Mysql),
            Err(SqlError::LoadFileBlocked)
        );
    }

    // === explain tool ===

    #[test]
    fn explain_analyze_rejects_writes() {
        for dialect in [Dialect::Mysql, Dialect::Mariadb, Dialect::Postgres] {
            for sql in ["DELETE FROM users", "UPDATE users SET admin = true", "DROP TABLE users"] {
                assert_matches!(
                    validate_explain(sql, dialect, true),
                    Err(SqlError::ReadonlyViolation),
                    "{dialect:?}: {sql:?}"
                );
            }
            validate_explain("SELECT * FROM users", dialect, true).expect("query is valid");
        }
    }

    #[test]
    fn explain_without_analyze_allows_writes() {
        for dialect in [Dialect::Mysql, Dialect::Mariadb, Dialect::Postgres, Dialect::Sqlite] {
            for sql in ["DELETE FROM users", "UPDATE users SET admin = true", "SELECT 1"] {
                validate_explain(sql, dialect, false).unwrap_or_else(|e| panic!("{dialect:?}: {sql:?}: {e}"));
            }
        }
    }

    #[test]
    fn explain_without_analyze_rejects_pragmas() {
        for dialect in [Dialect::Mysql, Dialect::Mariadb, Dialect::Postgres, Dialect::Sqlite] {
            for sql in [
                "PRAGMA case_sensitive_like=1",
                "pragma hard_heap_limit = 123456789",
                "PRAGMA query_only(0)",
                "PRAGMA main.cache_size = 77",
                "PRAGMA table_info('users')",
                "PRAGMA user_version",
                "/* c */ PRAGMA foreign_keys = 1",
            ] {
                assert_matches!(
                    validate_explain(sql, dialect, false),
                    Err(SqlError::PragmaBlocked),
                    "{dialect:?}: {sql:?}"
                );
            }
        }
    }

    #[test]
    fn sqlite_read_allows_bare_pragma_reads() {
        for name in [
            "user_version",
            "application_id",
            "schema_version",
            "data_version",
            "freelist_count",
            "page_count",
            "page_size",
            "encoding",
            "journal_mode",
            "foreign_keys",
            "auto_vacuum",
            "database_list",
            "collation_list",
            "function_list",
            "module_list",
            "pragma_list",
            "compile_options",
            "table_list",
            "main.user_version;",
        ] {
            let sql = format!("PRAGMA {name}");
            assert_eq!(
                validate_read(&sql, Dialect::Sqlite).ok(),
                Some(StatementKind::NonSelect),
                "{sql:?}"
            );
        }
    }

    #[test]
    fn sqlite_read_allows_pragma_reads_of_a_name() {
        for sql in [
            "PRAGMA table_info(users)",
            "PRAGMA table_info('users')",
            "PRAGMA table_info(\"users\")",
            "PRAGMA table_info([users])",
            "PRAGMA table_info(`users`)",
            "PRAGMA main.table_info(users)",
            "pragma Index_List ( users ) ;",
            "/* columns */ PRAGMA foreign_key_list(orders) -- done",
            "PRAGMA table_list(users)",
            "PRAGMA table_xinfo(users)",
            "PRAGMA index_info(idx_users_email)",
            "PRAGMA index_xinfo(idx_users_email)",
        ] {
            assert_eq!(
                validate_read(sql, Dialect::Sqlite).ok(),
                Some(StatementKind::NonSelect),
                "{sql:?}"
            );
        }
    }

    #[test]
    fn sqlite_read_refuses_malformed_pragma_reads() {
        for sql in [
            "PRAGMA table_info(1)",
            "PRAGMA table_info(users, orders)",
            "PRAGMA table_info()",
            "PRAGMA table_info(users) users",
            "PRAGMA table_info = users",
            "PRAGMA a.b.user_version",
        ] {
            assert_matches!(
                validate_read(sql, Dialect::Sqlite),
                Err(SqlError::PragmaBlocked),
                "{sql:?}"
            );
        }
        assert_matches!(
            validate_read("PRAGMA user_version; DROP TABLE users", Dialect::Sqlite),
            Err(SqlError::MultiStatement)
        );
    }

    #[test]
    fn sqlite_read_refuses_pragma_optimize_function() {
        for sql in [
            "SELECT * FROM pragma_optimize(0x10002)",
            "SELECT * FROM pragma_optimize",
            "SELECT * FROM main.PRAGMA_OPTIMIZE",
            "SELECT 1 WHERE EXISTS (SELECT * FROM pragma_optimize)",
        ] {
            assert_matches!(
                validate_read(sql, Dialect::Sqlite),
                Err(SqlError::DangerousFunctionBlocked(name)) if name == "pragma_optimize",
                "{sql:?}"
            );
        }
        for sql in [
            "SELECT * FROM pragma_table_info('users')",
            "SELECT * FROM dblink_targets",
            "SELECT * FROM load_file",
            "WITH setval AS (SELECT 1) SELECT * FROM setval",
        ] {
            assert_eq!(
                validate_read(sql, Dialect::Sqlite).ok(),
                Some(StatementKind::Select),
                "{sql:?}"
            );
        }
    }

    #[test]
    fn sqlite_read_refuses_other_pragmas() {
        for sql in [
            "PRAGMA user_version = 5",
            "PRAGMA user_version(5)",
            "PRAGMA query_only(0)",
            "PRAGMA journal_mode(WAL)",
            "PRAGMA foreign_keys = ON",
            "PRAGMA hard_heap_limit = 1",
            "PRAGMA case_sensitive_like = 1",
            "PRAGMA optimize",
            "PRAGMA wal_checkpoint(TRUNCATE)",
            "PRAGMA shrink_memory",
            "PRAGMA integrity_check",
            "PRAGMA nosuch",
            "PRAGMA table_info",
            "PRAGMA",
            "EXPLAIN PRAGMA user_version",
            "EXPLAIN QUERY PLAN PRAGMA user_version",
        ] {
            assert_matches!(
                validate_read(sql, Dialect::Sqlite),
                Err(SqlError::PragmaBlocked),
                "{sql:?}"
            );
        }
    }

    #[test]
    fn sqlite_explain_rejects_pragmas_the_parser_cannot_read() {
        assert_matches!(
            validate_explain("PRAGMA table_info(users)", Dialect::Sqlite, false),
            Err(SqlError::PragmaBlocked)
        );
    }

    #[test]
    fn lock_clauses_blocked() {
        for sql in [
            "SELECT * FROM t FOR UPDATE",
            "select * from t for update",
            "SELECT * FROM t\nFOR/* c */SHARE",
            "SELECT * FROM t FOR SHARE NOWAIT",
            "SELECT * FROM t FOR UPDATE SKIP LOCKED",
            "SELECT * FROM t FOR UPDATE OF t",
            "SELECT * FROM t LIMIT 1 FOR UPDATE",
            "SELECT * FROM t FOR UPDATE FOR SHARE",
            "(SELECT * FROM t) FOR UPDATE",
            // A locking clause in a subquery or CTE locks rows too.
            "SELECT * FROM (SELECT * FROM t FOR UPDATE) s",
            "WITH c AS (SELECT * FROM t FOR SHARE) SELECT * FROM c",
            "SELECT * FROM t WHERE id IN (SELECT id FROM u FOR UPDATE)",
            "SELECT 1 UNION SELECT * FROM (SELECT 1 FROM t FOR SHARE) s",
            "EXPLAIN ANALYZE SELECT * FROM t FOR UPDATE",
        ] {
            for dialect in [Dialect::Postgres, Dialect::Mysql, Dialect::Mariadb] {
                assert_matches!(
                    validate_read(sql, dialect),
                    Err(SqlError::LockClauseBlocked),
                    "{dialect:?} {sql:?}"
                );
            }
        }
        // Plain `EXPLAIN` plans the query without running it, so it takes no lock.
        for dialect in [Dialect::Postgres, Dialect::Mysql, Dialect::Mariadb] {
            assert_matches!(
                validate_read("EXPLAIN SELECT * FROM (SELECT * FROM t FOR UPDATE) s", dialect),
                Ok(StatementKind::NonSelect),
                "{dialect:?}"
            );
        }
        assert_matches!(
            validate_read("EXPLAIN (FORMAT JSON) SELECT * FROM t FOR SHARE", Dialect::Postgres),
            Ok(StatementKind::NonSelect)
        );
        for sql in [
            "EXPLAIN (ANALYZE) SELECT * FROM t FOR UPDATE",
            "EXPLAIN (FORMAT JSON, analyze true) SELECT * FROM t FOR UPDATE",
        ] {
            assert_matches!(
                validate_read(sql, Dialect::Postgres),
                Err(SqlError::LockClauseBlocked),
                "{sql:?}"
            );
        }
        // Words that only look like a lock clause.
        for sql in ["SELECT 'FOR UPDATE'", "SELECT \"for update\" FROM t"] {
            assert_matches!(validate_read(sql, Dialect::Postgres), Ok(_), "{sql:?}");
        }
    }

    #[test]
    fn postgres_data_modifying_query_blocked() {
        for sql in [
            "WITH x AS (DELETE FROM users RETURNING *) SELECT * FROM x",
            "WITH x AS (UPDATE users SET a = 1 RETURNING *) SELECT * FROM x",
            "WITH x AS (INSERT INTO users VALUES (1) RETURNING *) SELECT 1",
            "SELECT * FROM (WITH x AS (DELETE FROM users RETURNING *) SELECT * FROM x) AS t",
            "SELECT * INTO evil FROM users",
        ] {
            assert_matches!(
                validate_read(sql, Dialect::Postgres),
                Err(SqlError::ReadonlyViolation),
                "expected ReadonlyViolation for {sql:?}"
            );
        }
    }
}
