//! Star matching of one folded segment against a folded name.

/// Matches one folded key segment against a folded name.
///
/// Each `*` matches any run of characters: `*` matches every name,
/// `*_id` every name ending in `_id`, and `tenant_*` every one starting
/// with `tenant_`. No `*` means the name must be equal. Callers reject
/// `**`, which matches the same names as `*`.
#[must_use]
pub fn matches(pattern: &str, name: &str) -> bool {
    let Some((head, rest)) = pattern.split_once('*') else {
        return pattern == name;
    };
    // The first and last `*` bound the name; the parts between appear in order.
    let (middle, tail) = rest.rsplit_once('*').unwrap_or(("", rest));
    // The length check keeps head and tail from overlapping: `ab*ba` must not match `aba`.
    if name.len() < head.len() + tail.len() || !name.starts_with(head) || !name.ends_with(tail) {
        return false;
    }
    let mut inner = &name[head.len()..name.len() - tail.len()];
    for part in middle.split('*') {
        let Some(at) = inner.find(part) else {
            return false;
        };
        inner = &inner[at + part.len()..];
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
