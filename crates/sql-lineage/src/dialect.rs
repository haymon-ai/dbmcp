//! SQL dialects and their identifier rules.

use core::ops::ControlFlow;

use sqlparser::ast::{Expr, FunctionArguments, Ident, Statement, visit_expressions_mut};
use sqlparser::dialect::{MySqlDialect, PostgreSqlDialect, SQLiteDialect};
use sqlparser::parser::{Parser, ParserError};
use sqlparser::tokenizer::{Token, Tokenizer, TokenizerError};

use crate::{expr, functions};

/// The database dialect a statement is written for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Dialect {
    /// `PostgreSQL`.
    Postgres,
    /// `MySQL`.
    Mysql,
    /// `MariaDB`.
    Mariadb,
    /// `SQLite`.
    Sqlite,
}

impl Dialect {
    /// Parses `sql`, with each bare built-in keyword read as the call the server runs.
    ///
    /// The server calls some reserved words written without parentheses, such
    /// as `CURRENT_USER` on `MySQL`; sqlparser reads the bare word as a column.
    /// The rewrite gives the form sqlparser builds for `PostgreSQL`'s `user`.
    pub(crate) fn parse(self, sql: &str) -> Result<Vec<Statement>, ParserError> {
        let mut statements = Parser::parse_sql(self.parser(), sql)?;
        let _: ControlFlow<()> = visit_expressions_mut(&mut statements, |expr| {
            if let Expr::Identifier(id) = expr
                && functions::keyword_call(self, id)
            {
                *expr = expr::call(id.clone(), FunctionArguments::None);
            }
            ControlFlow::Continue(())
        });
        Ok(statements)
    }

    /// Tokenizes `sql` as the parser reads it.
    ///
    /// # Errors
    ///
    /// Returns [`TokenizerError`] if `sql` holds a token that cannot be read.
    pub fn tokenize(self, sql: &str) -> Result<Vec<Token>, TokenizerError> {
        Tokenizer::new(self.parser(), sql).tokenize()
    }

    /// Returns the sqlparser dialect that reads this dialect.
    #[must_use]
    pub fn parser(self) -> &'static dyn sqlparser::dialect::Dialect {
        match self {
            Self::Postgres => &PostgreSqlDialect {},
            Self::Mysql | Self::Mariadb => &MySqlDialect {},
            Self::Sqlite => &SQLiteDialect {},
        }
    }

    /// Returns whether a written identifier names the actual name.
    ///
    /// `PostgreSQL` folds unquoted identifiers to ASCII lowercase and matches
    /// quoted ones exactly. `MySQL` and `MariaDB` compare case-insensitively;
    /// `SQLite` compares ASCII case-insensitively.
    pub(crate) fn matches(self, written: &Ident, actual: &str) -> bool {
        match self {
            Self::Postgres => {
                if written.quote_style.is_some() {
                    written.value == actual
                } else {
                    written.value.bytes().map(|b| b.to_ascii_lowercase()).eq(actual.bytes())
                }
            }
            Self::Mysql | Self::Mariadb => written.value.to_lowercase() == actual.to_lowercase(),
            Self::Sqlite => written.value.eq_ignore_ascii_case(actual),
        }
    }

    /// Returns the name the server gives a written identifier.
    pub(crate) fn normalize(self, ident: &Ident) -> String {
        match self {
            Self::Postgres if ident.quote_style.is_none() => ident.value.to_ascii_lowercase(),
            _ => ident.value.clone(),
        }
    }

    /// Returns whether a name whose first part is `first` reads a system variable.
    ///
    /// `MySQL` and `MariaDB` read an unquoted `@@name`, `@@scope.name` or
    /// `@@scope.component.name` as a system variable; sqlparser reads it as a
    /// column. Quoted, it names a column.
    pub(crate) fn system_variable(self, first: &Ident) -> bool {
        matches!(self, Self::Mysql | Self::Mariadb) && first.quote_style.is_none() && first.value.starts_with("@@")
    }

    /// Returns whether CTE names match only when written identically.
    ///
    /// `MySQL`'s case rules for CTE names versus tables vary with server
    /// settings, so a case-only match is rejected rather than guessed.
    pub(crate) fn strict_cte_case(self) -> bool {
        matches!(self, Self::Mysql | Self::Mariadb)
    }

    /// Returns the server's name for the `index`-th (0-based) `VALUES` column.
    pub(crate) fn values_column(self, index: usize) -> String {
        match self {
            Self::Mysql | Self::Mariadb => format!("column_{index}"),
            Self::Postgres | Self::Sqlite => format!("column{}", index + 1),
        }
    }
}
