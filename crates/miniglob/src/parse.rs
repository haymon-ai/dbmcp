//! Splits a key into folded segments.

use crate::segment::{Glob, Segment, Token};

/// Splits `key` on `separator` and checks each segment.
///
/// Returns the key's alternatives, each one segment list, segments folded;
/// a key has one alternative. Segment count is the caller's concern.
///
/// # Errors
///
/// Returns the first segment fault, left to right.
pub fn parse(key: &str, separator: char) -> Result<Vec<Vec<Segment>>, GlobError> {
    let segments = key.split(separator).map(segment).collect::<Result<_, _>>()?;
    Ok(vec![segments])
}

/// Lexes and folds one segment.
fn segment(text: &str) -> Result<Segment, GlobError> {
    if text.is_empty() {
        return Err(GlobError::EmptySegment);
    }
    if text.contains("**") {
        return Err(GlobError::ConsecutiveStars);
    }
    if text.chars().any(char::is_whitespace) {
        return Err(GlobError::Whitespace);
    }
    if text.contains(['"', '`']) {
        return Err(GlobError::Quote);
    }
    if !text.contains('*') {
        return Ok(Segment::Exact(crate::fold(text)));
    }
    let tokens = text
        .chars()
        .flat_map(|c| match c {
            '*' => vec![Token::Star],
            c => c.to_lowercase().map(Token::Char).collect(),
        })
        .collect();
    Ok(Segment::Glob(Glob::new(tokens)))
}

/// A malformed key; texts are value-free.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GlobError {
    /// A segment with no chars.
    #[error("empty segment")]
    EmptySegment,
    /// Two `*` in a row.
    #[error("consecutive * in a segment")]
    ConsecutiveStars,
    /// A whitespace char.
    #[error("whitespace in a segment")]
    Whitespace,
    /// A `"` or `` ` ``.
    #[error("quotes are not supported; write the name as the catalog stores it")]
    Quote,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_folds_each_segment_and_keeps_plain_ones_exact() {
        let [segments] = parse("Shop.*_ID.Ärzte", '.')
            .expect("valid key")
            .try_into()
            .expect("one alternative");
        let exact: Vec<_> = segments.iter().map(Segment::as_exact).collect();
        assert_eq!(exact, [Some("shop"), None, Some("ärzte")]);
        assert!(segments[1].matches("order_id"));
        assert!(!segments[1].matches("order_ID"));
    }

    #[test]
    fn parse_reports_the_first_segment_fault() {
        let cases = [
            ("a..b", "empty segment"),
            (".a", "empty segment"),
            ("a**b.c", "consecutive * in a segment"),
            ("a.* b", "whitespace in a segment"),
            ("a.b\tc", "whitespace in a segment"),
            (
                "a.\"b\"",
                "quotes are not supported; write the name as the catalog stores it",
            ),
            (
                "a.`b`",
                "quotes are not supported; write the name as the catalog stores it",
            ),
            ("a b.c**", "whitespace in a segment"),
        ];
        for (key, text) in cases {
            assert_eq!(parse(key, '.').expect_err(key).to_string(), text, "{key}");
        }
    }
}
