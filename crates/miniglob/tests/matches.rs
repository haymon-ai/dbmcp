//! `matches` lets each `*` match any run of characters.

use dbmcp_miniglob::matches;

#[test]
fn matches_each_star_at_any_position() {
    let cases = [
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
        // head and tail may not overlap
        ("ab*ba", "aba", false),
        ("ab*ba", "abba", true),
        ("exact", "exact", true),
        ("exact", "other", false),
    ];
    for (pattern, name, matches_name) in cases {
        assert_eq!(matches(pattern, name), matches_name, "{pattern} {name}");
    }
}
