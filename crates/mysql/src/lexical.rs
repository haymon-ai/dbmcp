//! Session settings under which the server lexes SQL unlike the parser.
//!
//! The parser reads quotes and escapes as the server does under the default
//! `sql_mode` and a client charset such as `utf8mb4`. `ANSI_QUOTES` makes
//! `"…"` a name, in which `\` escapes nothing; `NO_BACKSLASH_ESCAPES` ends
//! `'…\'` at its second quote; and in a multibyte charset such as `gbk`, a
//! character may end in a `\` byte. Under any of them, a statement the parser
//! reads as one string can be several statements to the server, which runs
//! them all: sqlx always lets `MySQL` run several statements.

/// `sql_mode` flags under which the server lexes quotes or escapes unlike the parser.
const MODES: &[&str] = &["ANSI_QUOTES", "NO_BACKSLASH_ESCAPES"];

/// Client charsets whose multibyte characters may end in a `\` byte, hiding an escape.
const CHARSETS: &[&str] = &["big5", "cp932", "gb18030", "gbk", "sjis"];

/// Returns why `sql_mode` or `charset` makes the server lex unlike the parser.
///
/// `sql_mode` is the comma-separated flag list the server reads back, in
/// which combination modes such as `ANSI` are already expanded.
pub(crate) fn mismatch(sql_mode: &str, charset: &str) -> Option<String> {
    if let Some(mode) = MODES
        .iter()
        .find(|flag| sql_mode.split(',').any(|set| set.trim().eq_ignore_ascii_case(flag)))
    {
        return Some(format!("sql_mode {mode} is set"));
    }
    CHARSETS
        .iter()
        .any(|unsafe_charset| charset.eq_ignore_ascii_case(unsafe_charset))
        .then(|| format!("client charset {charset}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ansi_quotes_and_no_backslash_escapes_mismatch_the_parser() {
        let mode = |sql_mode| mismatch(sql_mode, "utf8mb4");
        assert_eq!(mode("STRICT_TRANS_TABLES,NO_ENGINE_SUBSTITUTION"), None);
        assert_eq!(
            mode("STRICT_TRANS_TABLES,ANSI_QUOTES"),
            Some("sql_mode ANSI_QUOTES is set".into())
        );
        // `sql_mode = ANSI` reads back expanded.
        assert!(mode("REAL_AS_FLOAT,PIPES_AS_CONCAT,ANSI_QUOTES,IGNORE_SPACE,ONLY_FULL_GROUP_BY,ANSI").is_some());
        assert_eq!(
            mode("NO_BACKSLASH_ESCAPES"),
            Some("sql_mode NO_BACKSLASH_ESCAPES is set".into())
        );
        assert_eq!(mode("ANSI_QUOTESX"), None);
    }

    #[test]
    fn multibyte_client_charsets_mismatch_the_parser() {
        for charset in ["gbk", "SJIS", "big5", "cp932", "gb18030"] {
            assert_eq!(mismatch("", charset), Some(format!("client charset {charset}")));
        }
        assert_eq!(mismatch("", "utf8mb4"), None);
    }
}
