//! `PASSPORT_UK` recognizer (HMPO format: 9 digits, keyword-context gated).

use crate::recognizers::families::PASSPORT_CONTEXT;
use crate::recognizers::prelude::*;

/// Country cues for UK passport.
const CUES: &[&str] = &[
    "uk passport",
    "british passport",
    "hm passport",
    "hmpo",
    "her majesty",
    "his majesty",
    "united kingdom",
];

/// Build the `PASSPORT_UK` recognizer.
///
/// # Panics
///
/// Panics only if the bundled regex source or score literal is rejected at construction.
#[must_use]
pub fn passport_gbr() -> Recognizer {
    let pattern = Pattern::new("UK Passport (very weak)", r"\b\d{9}\b", Score::from_static(0.05))
        .expect("static UK passport pattern compiles");
    Recognizer::new(Entity::PassportUk, vec![pattern])
        .expect("non-empty pattern list")
        .with_name("PassportGbrRecognizer")
        .with_category(Category::Government)
        .with_context(PASSPORT_CONTEXT)
        .with_cues(CUES)
}

#[cfg(test)]
mod tests {
    use super::passport_gbr;

    fn results(text: &str) -> Vec<(&str, f32)> {
        passport_gbr()
            .analyze(text)
            .into_iter()
            .map(|r| (&text[r.start..r.end], r.score.as_f32()))
            .collect()
    }

    #[test]
    fn recognizes_passport_gbr() {
        let cases: &[(&str, &[(&str, f32)])] = &[
            ("123456789", &[("123456789", 0.05)]),
            (
                "My passport number is 912803456 and it expires soon",
                &[("912803456", 0.05)],
            ),
            (
                "Passports: 123456789 and 987654321",
                &[("123456789", 0.05), ("987654321", 0.05)],
            ),
            ("AB1234567", &[]),
            ("ab1234567", &[]),
            ("A12345678", &[]),
            ("12345678", &[]),
            ("1234567890", &[]),
            ("12345 6789", &[]),
            ("", &[]),
        ];
        for (input, expected) in cases {
            assert_eq!(results(input), expected.to_vec(), "input {input:?}");
        }
    }
}
