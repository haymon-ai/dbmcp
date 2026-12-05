//! `shadowed` and `first_match` over parsed keys.

use dbmcp_miniglob::{Segment, first_match, parse, shadowed};

/// Parses a one-alternative key.
fn key(text: &str) -> Vec<Segment> {
    let mut alternatives = parse(text, '.').expect("valid key");
    assert_eq!(alternatives.len(), 1, "{text}");
    alternatives.remove(0)
}

fn keys(texts: &[&str]) -> Vec<Vec<Segment>> {
    texts.iter().map(|text| key(text)).collect()
}

#[test]
fn shadowed_checks_the_later_key_against_the_union_of_earlier_keys() {
    let cases: &[(&str, &[&str], bool)] = &[
        ("a.b.c.d", &[], false),
        // An equal key, exact or wildcard.
        ("a.b.c.d", &["a.b.c.d"], true),
        ("a.b.*.d", &["a.b.*.d"], true),
        // Folding: keys compare folded.
        ("A.B.C.D", &["a.b.c.d"], true),
        ("a.b.c.d", &["a.b.c.e"], false),
        // One earlier wildcard.
        ("a.b.c.ssn", &["*.*.*.ssn"], true),
        ("*.tenant_*.users.ssn", &["*.*.*.ssn"], true),
        ("*.*.*.*", &["a.*.*.*"], false),
        ("*.*.*.*_user_id", &["*.*.*.*_id"], true),
        ("*.*.*.tenant_*_x", &["*.*.*.tenant_*"], true),
        ("*.*.*.*", &["*.*.*.*_*"], false),
        // Overlap without cover.
        ("*.*.*.user_*", &["*.*.*.*_id"], false),
        // An exact earlier key never shadows a wildcard.
        ("a.b.c.*", &["a.b.c.ssn"], false),
        // Segments stay apart: a star never spans a separator.
        ("a.b.c.d", &["*.c.d.*"], false),
        // Several earlier keys: one of them shadows.
        ("a.b.c.ssn", &["a.b.c.email", "*.*.*.ssn"], true),
        ("*.*.t.c", &["a.*.t.c", "*.*.t.c"], true),
        ("*.*.t.c", &["*.a*.t.c", "*.*.t.*"], true),
        // Several earlier keys, each covering part of the later one only.
        ("a.b.c.*", &["a.b.c.a*", "a.b.c.b*"], false),
        ("a.b.c.x*", &["a.b.c.x*y", "a.b.c.x"], false),
        ("*.*.t.c", &["a*.*.t.c", "*b.*.t.c"], false),
        ("a.b.*.*", &["a.b.t.*", "a.b.*.c"], false),
    ];
    for (later, earlier, expected) in cases {
        assert_eq!(
            shadowed(&key(later), &keys(earlier)),
            *expected,
            "{later} by {earlier:?}"
        );
    }
}

#[test]
fn shadowed_needs_the_later_key_to_match_some_name() {
    // An empty segment matches no name, so nothing shadows the key.
    let empty = vec![Segment::exact(""), Segment::exact("b")];
    assert!(!shadowed(&empty, &keys(&["*.*"])));
}

#[test]
fn first_match_finds_a_name_the_candidate_wins() {
    let cases: &[(&str, &str, &[&str], bool)] = &[
        ("a.b.c.d", "a.b.c.d", &[], true),
        ("A.b.c.d", "a.B.c.d", &[], true),
        ("a.b.c.d", "a.b.c.e", &[], false),
        ("a.b.c.ssn", "*.*.*.ssn", &[], true),
        ("*.*.*.*_id", "*.*.*.user_*", &[], true),
        ("*.*.*.a*", "*.*.*.b*", &[], false),
        ("*.*.*.*a", "*.*.*.a*", &[], true),
        ("*.*.*.x*y", "*.*.*.x", &[], false),
        // A star never spans a separator.
        ("a.b.*", "a.*.c.d", &[], false),
        ("*.c.d.*", "a.b.c.d", &[], false),
        // An earlier key wins what it matches first.
        ("a.b.c.user_id", "*.*.*.*", &["*.*.*.*_id"], false),
        ("*.*.*.s*", "*.*.*.*", &["*.*.*.ssn"], true),
        ("*.*.*.s*", "*.*.*.*", &["*.*.*.ssn", "*.*.*.s*"], false),
    ];
    for (key_text, candidate, earlier, expected) in cases {
        assert_eq!(
            first_match(&key(key_text), &key(candidate), &keys(earlier)),
            *expected,
            "{key_text} {candidate} after {earlier:?}"
        );
    }
}

#[test]
fn shadowed_reads_question_marks_and_classes() {
    let cases: &[(&str, &[&str], bool)] = &[
        // Segment names are never empty, so `?*` covers `*`.
        ("t.*", &["t.?*"], true),
        ("t.*", &["t.??*"], false),
        ("t.?", &["t.*"], true),
        ("t.a?", &["t.?b"], false),
        ("t.ab", &["t.?b"], true),
        // Class unions.
        ("t.[a-z]*", &["t.[a-m]*", "t.[n-z]*"], true),
        ("t.[a-z]*", &["t.[a-m]*", "t.[o-z]*"], false),
        ("t.[a-z]*", &["t.[a-m]*", "t.n*", "t.[o-z]*"], true),
        ("t.[a-z0-9]", &["t.[0-9]", "t.[a-z]"], true),
        ("t.[a-z0-9]", &["t.[0-8]", "t.[a-z]"], false),
        ("t.?", &["t.[a-z]"], false),
        ("t.?", &["t.[a-z]", "t.[0-9]", "t.[_]"], false),
        ("t.[A-Z]", &["t.[a-z]"], true),
        ("t.x", &["t.[w-y]"], true),
        ("t.[.]", &["t.?"], true),
        ("t.[a-c]", &["t.a", "t.b", "t.c"], true),
        ("t.[a-c]", &["t.a", "t.c"], false),
        ("t.[0-9]*", &["t.[0-4]*", "t.[5-9]?*", "t.[5-9]"], true),
    ];
    for (later, earlier, expected) in cases {
        assert_eq!(
            shadowed(&key(later), &keys(earlier)),
            *expected,
            "{later} by {earlier:?}"
        );
    }
}

#[test]
fn first_match_reads_question_marks_and_classes() {
    let cases: &[(&str, &str, &[&str], bool)] = &[
        ("t.*", "t.?", &[], true),
        ("t.[a-c]*", "t.[c-e]", &[], true),
        ("t.[a-c]*", "t.[d-e]", &[], false),
        ("t.[a-c]", "t.?", &["t.[a-b]"], true),
        ("t.[a-c]", "t.?", &["t.[a-b]", "t.c"], false),
    ];
    for (key_text, candidate, earlier, expected) in cases {
        assert_eq!(
            first_match(&key(key_text), &key(candidate), &keys(earlier)),
            *expected,
            "{key_text} {candidate} after {earlier:?}"
        );
    }
}
