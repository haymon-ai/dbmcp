//! Per-character case folding for keys and names.

/// Lowercases a key segment or a name for matching.
#[must_use]
pub fn fold(segment: &str) -> String {
    segment.chars().flat_map(char::to_lowercase).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fold_lowercases_every_character() {
        assert_eq!(fold("Shop_Users"), "shop_users");
        assert_eq!(fold("ÄRZTE"), "ärzte");
    }
}
