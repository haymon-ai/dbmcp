//! `parse` then `Segment::matches`: one-segment keys against folded names.

use dbmcp_miniglob::{Segment, parse};

/// Parses `pattern` as a one-segment, one-alternative key.
fn segment(pattern: &str) -> Segment {
    let mut alternatives = parse(pattern, '.').expect("valid key");
    assert_eq!(alternatives.len(), 1, "{pattern}");
    let mut segments = alternatives.remove(0);
    assert_eq!(segments.len(), 1, "{pattern}");
    segments.remove(0)
}

fn check(cases: &[(&str, &str, bool)]) {
    for (pattern, name, expected) in cases {
        assert_eq!(segment(pattern).matches(name), *expected, "{pattern} {name}");
    }
}

#[test]
fn a_star_matches_any_run_at_any_position() {
    check(&[
        ("*", "anything", true),
        ("*", "", true),
        ("*_id", "order_id", true),
        ("*_id", "id", false),
        ("tenant_*", "tenant_1", true),
        ("tenant_*", "other_1", false),
        ("*_*_id", "order_user_id", true),
        ("*_*_id", "order_id", false),
        ("pii_*_ssn", "pii_shop_ssn", true),
        ("pii_*_ssn", "pii_ssn", false),
        ("a*b*c", "axxbyyc", true),
        ("a*b*c", "acb", false),
        ("ab*ba", "aba", false),
        ("ab*ba", "abba", true),
        ("ä*ß", "äxyß", true),
        ("exact", "exact", true),
        ("exact", "other", false),
    ]);
}

#[test]
fn a_question_mark_matches_exactly_one_char() {
    check(&[
        ("?", "a", true),
        ("?", "", false),
        ("?", "ab", false),
        ("user?", "users", true),
        ("user?", "user", false),
        ("a?c", "abc", true),
        ("a?c", "ac", false),
        ("?*", "", false),
        ("?*", "x", true),
        ("*?", "xyz", true),
        ("??", "äß", true),
        ("??", "ä", false),
    ]);
}

#[test]
fn a_class_matches_one_char_from_its_set() {
    check(&[
        ("[abc]", "b", true),
        ("[abc]", "d", false),
        ("[abc]", "", false),
        ("[abc]", "ab", false),
        ("user[s0-9]", "users", true),
        ("user[s0-9]", "user7", true),
        ("user[s0-9]", "userx", false),
        ("[a-z0-9_]*", "_tmp", true),
        ("[a-z0-9_]*", "-tmp", false),
        ("[b-d]", "a", false),
        ("[b-d]", "c", true),
        ("[b-d]", "e", false),
        // `]` first and `-` first or last are members.
        ("[]a]", "]", true),
        ("[]a]", "a", true),
        ("[-a]", "-", true),
        ("[a-]", "-", true),
        ("[a-]", "b", false),
        // Any char is a member, separator and metachars included.
        ("a[.]b", "a.b", true),
        ("a[.]b", "axb", false),
        ("full[ ]name", "full name", true),
        ("say[\"]hi", "say\"hi", true),
        ("[`]", "`", true),
        ("[*]", "*", true),
        ("[*]", "x", false),
        ("[?]", "?", true),
        ("[?]", "x", false),
        ("[[]", "[", true),
        ("[{]", "{", true),
        ("[,]", ",", true),
        ("a\\b", "a\\b", true),
    ]);
}

#[test]
fn classes_and_literals_fold_one_char_at_a_time() {
    check(&[
        ("[A-Z]", "q", true),
        ("[A-Z]", "Q", false),
        ("[A-c]", "b", true),
        ("[XY]", "y", true),
        ("[Σ]", "σ", true),
        ("ΟΔΟΣ", "οδοσ", true),
        ("*Σ", "οδοσ", true),
        // `İ` lowercases to two chars; as a literal it stays allowed.
        ("İ", "i\u{307}", true),
        ("??", "i\u{307}", true),
        ("?", "i\u{307}", false),
    ]);
}
