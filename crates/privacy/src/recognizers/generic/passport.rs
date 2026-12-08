//! `PASSPORT` recognizer for two letters and seven digits, keyword-context gated.
//!
//! Many countries use this shape, for example Ireland and Italy. No country
//! member of the `PASSPORT` family claims it, so it gets the neutral label.

use crate::recognizers::families::PASSPORT_CONTEXT;
use crate::recognizers::prelude::*;

/// Build the `PASSPORT` recognizer.
///
/// # Panics
///
/// Panics only if the bundled regex source or score literal is rejected at construction.
#[must_use]
pub fn passport() -> Recognizer {
    let pattern = Pattern::new("Passport (weak)", r"(?i)\b[A-Z]{2}\d{7}\b", Score::from_static(0.1))
        .expect("static passport pattern compiles");
    Recognizer::new(Entity::Passport, vec![pattern])
        .expect("non-empty pattern list")
        .with_name("PassportRecognizer")
        .with_category(Category::Government)
        .with_context(PASSPORT_CONTEXT)
}

#[cfg(test)]
mod tests {
    use super::passport;

    fn results(text: &str) -> Vec<(&str, f32)> {
        passport()
            .analyze(text)
            .into_iter()
            .map(|r| (&text[r.start..r.end], r.score.as_f32()))
            .collect()
    }

    #[test]
    fn recognizes_passport() {
        let cases: &[(&str, &[(&str, f32)])] = &[
            ("AB1234567", &[("AB1234567", 0.1)]),
            ("ab1234567", &[("ab1234567", 0.1)]),
            (
                "My passport number is CD7654321 and it expires soon",
                &[("CD7654321", 0.1)],
            ),
            ("A12345678", &[]),
            ("ABC123456", &[]),
            ("AB123456", &[]),
            ("AB12345678", &[]),
            ("123456789", &[]),
            ("AB 1234567", &[]),
            ("XYZAB1234567QRS", &[]),
            ("", &[]),
        ];
        for (input, expected) in cases {
            assert_eq!(results(input), expected.to_vec(), "input {input:?}");
        }
    }
}
