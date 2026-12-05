//! Per-character case folding for keys and names.

/// Folds a key segment or a name for matching.
///
/// Keys match case-insensitively, so callers fold both the key and the
/// name with it before comparing.
#[must_use]
pub fn fold(segment: &str) -> String {
    segment.chars().flat_map(char::to_lowercase).collect()
}
