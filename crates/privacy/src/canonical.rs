//! Canonical text of JSON documents stored as text.
//!
//! A ruled cell the server returns as a string may hold a JSON object or
//! array (`MariaDB` `JSON`, `SQLite`, any `text` column). [`json_text`] turns it
//! into the text a JSON-typed value of the same document gets: keys sorted at
//! every depth, compact, exactly as `sort_all_objects` then `to_string` print
//! it. Escape spellings (`\u00e9` and `é`, `\/` and `/`) are the same
//! document, so they normalize too.
//!
//! The text is canonicalized only when parsing it loses nothing: a document
//! with a duplicate key at any depth, a number whose printed form has
//! another value than the text (an integer outside `i64`/`u64`, a float with
//! more digits than it keeps), or nesting of 128 levels or more stays as
//! written, so two different documents stored as text never share one
//! canonical form.
//!
//! This matches JSON-typed values in key order and spacing only. A JSON type
//! arrives already normalized by its server (`PostgreSQL` `jsonb` keeps the
//! last of duplicate keys and prints `1e2` as `100`), so a document whose
//! text the server rewrites can still hash differently as text. And a
//! JSON-typed string scalar holding JSON text arrives as the same string a
//! text column gives, so it is canonicalized like that text and shares the
//! token of the object or array it spells.

use serde_json::{Number, Value};

/// Returns the canonical text of a JSON object or array, or `None`.
///
/// `None` keeps the text as written: a JSON scalar, text that is not one
/// JSON document, or a document that would not parse losslessly.
pub(crate) fn json_text(text: &str) -> Option<String> {
    let doc = text.trim_matches(|c| matches!(c, ' ' | '\t' | '\n' | '\r'));
    if !matches!(doc.as_bytes().first(), Some(b'{' | b'[')) {
        return None;
    }
    let mut value: Value = serde_json::from_str(doc).ok()?;
    if !lossless(doc, &value) {
        return None;
    }
    value.sort_all_objects();
    Some(value.to_string())
}

/// Whether `value`, parsed from the valid JSON text `doc`, kept every key and number.
///
/// Counts the keys of `doc` (strings followed by `:`) against the keys
/// `value` holds, since a duplicate key leaves one entry, and checks every
/// number token against its parsed value.
fn lossless(doc: &str, value: &Value) -> bool {
    let bytes = doc.as_bytes();
    let mut keys = 0_usize;
    let mut i = 0;
    while let Some(&byte) = bytes.get(i) {
        match byte {
            b'"' => {
                i = string_end(bytes, i);
                let next = bytes[i..].iter().find(|b| !matches!(b, b' ' | b'\t' | b'\n' | b'\r'));
                if next == Some(&b':') {
                    keys += 1;
                }
            }
            b'-' | b'0'..=b'9' => {
                let start = i;
                while bytes
                    .get(i)
                    .is_some_and(|b| matches!(b, b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9'))
                {
                    i += 1;
                }
                if !number_lossless(&doc[start..i]) {
                    return false;
                }
            }
            _ => i += 1,
        }
    }
    keys == object_keys(value)
}

/// Returns the index just past the string starting at the quote at `start`.
fn string_end(bytes: &[u8], start: usize) -> usize {
    let mut i = start + 1;
    while let Some(&byte) = bytes.get(i) {
        match byte {
            b'\\' => i += 2,
            b'"' => return i + 1,
            _ => i += 1,
        }
    }
    i
}

/// Counts the keys of every object in `value`, at any depth.
fn object_keys(value: &Value) -> usize {
    match value {
        Value::Object(map) => map.len() + map.values().map(object_keys).sum::<usize>(),
        Value::Array(items) => items.iter().map(object_keys).sum(),
        _ => 0,
    }
}

/// Whether the number token `token` prints back with the same decimal value.
fn number_lossless(token: &str) -> bool {
    let Ok(number) = token.parse::<Number>() else {
        return false;
    };
    let printed = number.to_string();
    decimal(token).is_some_and(|value| decimal(&printed) == Some(value))
}

/// The exact decimal value of a JSON number text: sign, digits, exponent.
///
/// The digits have no leading or trailing zeros and the value is
/// `0.digits × 10^exponent`; zero has no digits and exponent `0`.
fn decimal(text: &str) -> Option<(bool, String, i64)> {
    let (negative, unsigned) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let (mantissa, exponent) = match unsigned.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, exponent.parse::<i64>().ok()?),
        None => (unsigned, 0),
    };
    let (integer, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = format!("{integer}{fraction}");
    let leading = digits.len() - digits.trim_start_matches('0').len();
    let significant = digits.trim_matches('0');
    if significant.is_empty() {
        return Some((negative, String::new(), 0));
    }
    let point = i64::try_from(integer.len()).ok()? - i64::try_from(leading).ok()?;
    Some((negative, significant.to_owned(), point.checked_add(exponent)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn objects_and_arrays_sort_keys_at_every_depth_and_compact() {
        assert_eq!(
            json_text(r#" {"b": [ {"d": 1, "c": 2} ], "a": {"z": null, "y": true}} "#).as_deref(),
            Some(r#"{"a":{"y":true,"z":null},"b":[{"c":2,"d":1}]}"#)
        );
        assert_eq!(json_text("\n\t[1, 2]\r\n").as_deref(), Some("[1,2]"));
    }

    #[test]
    fn the_canonical_text_matches_a_sorted_json_value() {
        let text = r#"{"theme": "dark", "alice@example.com": {"note": "call me", "n": -1.5e-3}}"#;
        let mut value: Value = serde_json::from_str(text).expect("parses");
        value.sort_all_objects();
        assert_eq!(json_text(text), Some(value.to_string()));
    }

    #[test]
    fn scalars_and_other_text_stay_as_written() {
        for text in [
            "123",
            r#""abc""#,
            "true",
            "null",
            "plain text",
            "",
            "{",
            r#"{"a":1} x"#,
            "[1] [2]",
        ] {
            assert_eq!(json_text(text), None, "{text}");
        }
    }

    #[test]
    fn duplicate_keys_at_any_depth_stay_as_written() {
        for text in [
            r#"{"a": 1, "a": 2}"#,
            r#"{"x": {"a": 1, "a": 1}}"#,
            r#"[{"a": 1}, {"b": 1, "b": 2}]"#,
            r#"{"a": 1, "\u0061": 2}"#,
        ] {
            assert_eq!(json_text(text), None, "{text}");
        }
    }

    #[test]
    fn strings_holding_colons_quotes_and_digits_are_not_keys_or_numbers() {
        assert_eq!(
            json_text(r#"{"k": "a\":1, \"b", "n": ["99999999999999999999:", "-"]}"#).as_deref(),
            Some(r#"{"k":"a\":1, \"b","n":["99999999999999999999:","-"]}"#)
        );
    }

    #[test]
    fn numbers_that_print_another_value_stay_as_written() {
        for text in [
            "[18446744073709551616]",
            "[-9223372036854775809]",
            "[0.1000000000000000000001]",
            "[1.00000000000000000001]",
            r#"{"a": 123456789012345678901234567890}"#,
        ] {
            assert_eq!(json_text(text), None, "{text}");
        }
    }

    #[test]
    fn numbers_that_print_the_same_value_are_canonicalized() {
        for text in [
            "[0]",
            "[-1]",
            "[0.5]",
            "[1e2]",
            "[1.50]",
            "[-0.0]",
            "[18446744073709551615]",
            "[-9223372036854775808]",
            "[1.7976931348623157e308]",
        ] {
            assert!(json_text(text).is_some(), "{text}");
        }
    }

    #[test]
    fn nesting_of_128_levels_or_more_stays_as_written() {
        let deep = |depth: usize| format!("{}{}", "[".repeat(depth), "]".repeat(depth));
        assert!(json_text(&deep(127)).is_some());
        assert_eq!(json_text(&deep(128)), None);
    }

    #[test]
    fn decimal_reads_the_exact_value() {
        assert_eq!(decimal("100"), Some((false, "1".into(), 3)));
        assert_eq!(decimal("1e2"), Some((false, "1".into(), 3)));
        assert_eq!(decimal("100.0"), Some((false, "1".into(), 3)));
        assert_eq!(decimal("-0.0012"), Some((true, "12".into(), -2)));
        assert_eq!(decimal("1.2E-3"), Some((false, "12".into(), -2)));
        assert_eq!(decimal("0"), Some((false, String::new(), 0)));
        assert_eq!(decimal("-0"), Some((true, String::new(), 0)));
    }
}
