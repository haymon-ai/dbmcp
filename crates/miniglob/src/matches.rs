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
