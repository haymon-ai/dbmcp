//! `PASSPORT_US` recognizer (9-digit weak + Next Generation [letter + 8 digits]).

use crate::recognizers::families::PASSPORT_CONTEXT;
use crate::recognizers::prelude::*;

/// Country cues for US passport.
const CUES: &[&str] = &["us passport", "u s passport", "usa passport", "united states"];

/// Build the `PASSPORT_US` recognizer.
///
/// # Panics
///
/// Panics only if either bundled regex source or score literal is rejected at construction.
#[must_use]
pub fn passport_usa() -> Recognizer {
    let patterns = vec![
        Pattern::new("Passport (very weak)", r"\b\d{9}\b", Score::from_static(0.05))
            .expect("static US passport (9-digit) pattern compiles"),
        Pattern::new(
            "Passport Next Generation (very weak)",
            r"(?i)\b[A-Z]\d{8}\b",
            Score::from_static(0.1),
        )
        .expect("static US passport (next-gen) pattern compiles"),
    ];
    Recognizer::new(Entity::PassportUs, patterns)
        .expect("non-empty pattern list")
        .with_name("PassportUsaRecognizer")
        .with_category(Category::Government)
        .with_context(PASSPORT_CONTEXT)
        .with_cues(CUES)
}

#[cfg(test)]
mod tests {
    use super::passport_usa;

    fn results(text: &str) -> Vec<(&str, f32)> {
        passport_usa()
            .analyze(text)
            .into_iter()
            .map(|r| (&text[r.start..r.end], r.score.as_f32()))
            .collect()
    }

    #[test]
    fn recognizes_passport_usa() {
        let cases: &[(&str, &[(&str, f32)])] = &[
            ("912803456", &[("912803456", 0.05)]),
            ("Z12803456", &[("Z12803456", 0.1)]),
            ("A12803456", &[("A12803456", 0.1)]),
            ("900000000", &[("900000000", 0.05)]),
            ("my travel document is A12803456", &[("A12803456", 0.1)]),
            ("my travel passport is A12803456", &[("A12803456", 0.1)]),
            ("12345678", &[]),
            ("1234567890", &[]),
            ("AB12803456", &[]),
            ("", &[]),
        ];
        for (input, expected) in cases {
            assert_eq!(results(input), expected.to_vec(), "input {input:?}");
        }
    }
}
