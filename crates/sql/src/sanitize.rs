//! Identifier-safety primitives shared across SQL backends.

use dbmcp_sql_lineage::Dialect;

/// Quotes `value` as a SQL identifier in `dialect`, doubling every internal quote.
#[must_use]
pub fn quote_ident(value: &str, dialect: Dialect) -> String {
    let quote = match dialect {
        Dialect::Mysql | Dialect::Mariadb => '`',
        Dialect::Postgres | Dialect::Sqlite => '"',
    };
    let mut out = String::with_capacity(value.len() + 2);
    out.push(quote);
    for ch in value.chars() {
        if ch == quote {
            out.push(quote);
        }
        out.push(ch);
    }
    out.push(quote);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quote_ident_quotes_per_dialect() {
        for (dialect, q) in [
            (Dialect::Postgres, '"'),
            (Dialect::Sqlite, '"'),
            (Dialect::Mysql, '`'),
            (Dialect::Mariadb, '`'),
        ] {
            assert_eq!(quote_ident("users", dialect), format!("{q}users{q}"));
            assert_eq!(quote_ident("eu-docker", dialect), format!("{q}eu-docker{q}"));
            assert_eq!(
                quote_ident(&format!("test{q}db"), dialect),
                format!("{q}test{q}{q}db{q}")
            );
        }
    }

    #[test]
    fn quote_ident_only_quote_chars() {
        // Input: "" (2 double-quotes). Each doubled → 4, plus wrapping → 6.
        assert_eq!(quote_ident("\"\"", Dialect::Postgres), "\"\"\"\"\"\"");
        // Input: `` (2 backticks). Each doubled → 4, plus wrapping → 6.
        assert_eq!(quote_ident("``", Dialect::Mysql), "``````");
    }

    #[test]
    fn quote_ident_quote_at_start_and_end() {
        assert_eq!(quote_ident("\"x\"", Dialect::Postgres), "\"\"\"x\"\"\"");
        assert_eq!(quote_ident("`x`", Dialect::Mysql), "```x```");
    }

    #[test]
    fn quote_ident_foreign_quote_passes_through() {
        // Backtick is foreign to ANSI quoting; double-quote is foreign to MySQL.
        assert_eq!(quote_ident("test`db", Dialect::Postgres), "\"test`db\"");
        assert_eq!(quote_ident("test\"db", Dialect::Mysql), "`test\"db`");
    }

    #[test]
    fn quote_ident_empty_string() {
        assert_eq!(quote_ident("", Dialect::Postgres), "\"\"");
        assert_eq!(quote_ident("", Dialect::Mysql), "``");
    }

    #[test]
    fn quote_ident_long_string_completes() {
        let long_name: String = "a".repeat(10_000);
        let quoted = quote_ident(&long_name, Dialect::Postgres);
        assert_eq!(quoted.len(), 10_002);
    }

    #[test]
    fn quote_ident_unicode_untouched() {
        assert_eq!(quote_ident("数据", Dialect::Postgres), "\"数据\"");
        assert_eq!(quote_ident("café", Dialect::Mysql), "`café`");
    }

    #[test]
    fn quote_ident_dot_kept_inside_quotes() {
        assert_eq!(quote_ident("schema.table", Dialect::Postgres), "\"schema.table\"");
        assert_eq!(quote_ident("schema.table", Dialect::Mysql), "`schema.table`");
    }
}
