//! `parse` brace expansion: order, kind of segment, and the alternatives cap.

use dbmcp_miniglob::{MAX_ALTERNATIVES, parse};

/// Renders each alternative's segments, exact text as is and patterns as `<glob>`.
fn expanded(key: &str) -> Vec<String> {
    parse(key, '.')
        .expect(key)
        .iter()
        .map(|segments| {
            segments
                .iter()
                .map(|segment| segment.as_exact().unwrap_or("<glob>"))
                .collect::<Vec<_>>()
                .join(".")
        })
        .collect()
}

#[test]
fn braces_expand_in_bash_order() {
    assert_eq!(expanded("users.{email,mail}"), ["users.email", "users.mail"]);
    assert_eq!(
        expanded("{a,b}.{c,d}"),
        ["a.c", "a.d", "b.c", "b.d"],
        "segments left to right"
    );
    assert_eq!(
        expanded("{b,a}x{d,c}"),
        ["bxd", "bxc", "axd", "axc"],
        "alternatives as written"
    );
    assert_eq!(expanded("Shop.{Users,ORDERS}.e"), ["shop.users.e", "shop.orders.e"]);
    assert_eq!(expanded("t.{a,a}"), ["t.a", "t.a"], "repeats are kept");
}

#[test]
fn a_brace_only_segment_stays_exact_and_any_pattern_makes_a_glob() {
    assert_eq!(expanded("t.{a,b*}"), ["t.a", "t.<glob>"]);
    assert_eq!(expanded("t.{a?,b}"), ["t.<glob>", "t.b"]);
    assert_eq!(expanded("t.{[ab],b}"), ["t.<glob>", "t.b"]);
}

#[test]
fn a_one_char_class_escapes_and_stays_exact() {
    assert_eq!(expanded("t.{[.],b}"), ["t..", "t.b"]);
    assert_eq!(expanded("t.{[{],[,]}"), ["t.{", "t.,"]);
    assert_eq!(expanded("t.a[*]B[ ]c"), ["t.a*b c"]);
    assert_eq!(expanded("t.[a-a]"), ["t.a"]);
    assert_eq!(expanded("t.[ab]*"), ["t.<glob>"]);
}

#[test]
fn alternatives_inside_braces_match_like_any_segment() {
    let alternatives = parse("t.{a*,[0-9]?}", '.').expect("valid key");
    let matches = |at: usize, name: &str| alternatives[at][1].matches(name);
    assert!(matches(0, "abc"));
    assert!(!matches(0, "1x"));
    assert!(matches(1, "1x"));
    assert!(!matches(1, "1"));
}

#[test]
fn the_cap_counts_the_raw_product() {
    assert_eq!(MAX_ALTERNATIVES, 64);
    let eight = "{a,b,c,d,e,f,g,h}";
    assert_eq!(parse(&format!("{eight}.{eight}"), '.').expect("64").len(), 64);
    // Repeats count before any drop.
    let same = "{a,a,a,a,a,a,a,a}";
    assert_eq!(parse(&format!("{same}.{same}"), '.').expect("64").len(), 64);
    let error = parse(&format!("{same}.{same}.{{a,a}}"), '.').expect_err("128");
    assert_eq!(error.to_string(), "braces expand to more than 64 alternatives");
}

#[test]
fn consecutive_stars_formed_by_expansion_stop_the_key() {
    for key in ["t.*{*,a}", "t.{a,b*}*", "t.{a*,b}{*,c}"] {
        assert_eq!(
            parse(key, '.').expect_err(key).to_string(),
            "consecutive * in a segment",
            "{key}"
        );
    }
    assert_eq!(expanded("t.*{a,b}*"), ["t.<glob>", "t.<glob>"]);
}
