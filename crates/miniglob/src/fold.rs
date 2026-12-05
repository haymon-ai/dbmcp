//! Per-character case folding for keys and names.

/// Lowercases a key segment or a name for matching.
#[must_use]
pub fn fold(segment: &str) -> String {
    segment.chars().flat_map(char::to_lowercase).collect()
}

/// Reports whether two names fold to the same text, without allocating.
#[must_use]
pub fn eq_folded(a: &str, b: &str) -> bool {
    a.chars()
        .flat_map(char::to_lowercase)
        .eq(b.chars().flat_map(char::to_lowercase))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fold_lowercases_every_character() {
        assert_eq!(fold("Shop_Users"), "shop_users");
        assert_eq!(fold("ÄRZTE"), "ärzte");
    }

    #[test]
    fn eq_folded_ignores_case_only() {
        assert!(eq_folded("Shop_Users", "shop_USERS"));
        assert!(eq_folded("ÄRZTE", "ärzte"));
        assert!(!eq_folded("users", "user"));
    }
}
