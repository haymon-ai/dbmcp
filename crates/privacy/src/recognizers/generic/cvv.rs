//! `CVV` recognizer, keyword-gated: 3–4 digits count only right after a card-security keyword.

use crate::recognizers::prelude::*;

/// Context keywords for card security codes.
///
/// Left out: `cid` (customer or client id), `card id`, and `verification
/// code` (one-time passcodes), which label far more non-CVV digits than CVVs.
const CONTEXT: &[&str] = &[
    "cvv",
    "cvv2",
    "cvc",
    "cvc2",
    "csc",
    "cvn",
    "security code",
    "card verification",
    "card validation",
    "card identification",
];

/// Words before a match the keyword may sit in (plus one, see [`crate::context`]).
///
/// Two reach `card verification value: 123` and `security code is 123`, but
/// not a year or id later in the same text (`cvv 123 exp 12/2027`).
const PREFIX_WORDS: u16 = 2;

/// SQL words after which a number is not the column's value.
///
/// Tool error messages quote SQL: in `cvv LIMIT 1000` or `cvv > 100 AND id =
/// 1234` the number belongs to the next clause or predicate.
const WINDOW_STOPS: &[&str] = &[
    "limit", "offset", "fetch", "top", "rows", "and", "or", "where", "from", "select", "by", "on", "join", "union",
    "having",
];

/// Build the `CVV` recognizer.
///
/// # Panics
///
/// Panics only if the bundled regex source or score literal is rejected at construction.
#[must_use]
pub fn cvv() -> Recognizer {
    let pattern = Pattern::new("CVV (3-4 digits)", r"\b\d{3,4}\b", Score::from_static(0.3))
        .expect("static CVV pattern compiles")
        .requiring_context();
    Recognizer::new(Entity::Cvv, vec![pattern])
        .expect("non-empty pattern list")
        .with_name("CvvRecognizer")
        .with_category(Category::Financial)
        .with_context(CONTEXT)
        .with_prefix_words(PREFIX_WORDS)
        .with_window_stops(WINDOW_STOPS)
}

#[cfg(test)]
mod tests {
    use super::cvv;

    fn results(text: &str) -> Vec<(&str, f32)> {
        cvv()
            .analyze(text)
            .into_iter()
            .map(|r| (&text[r.start..r.end], r.score.as_f32()))
            .collect()
    }

    #[test]
    fn recognizes_cvv() {
        let cases: &[(&str, &[(&str, f32)])] = &[
            ("cvv: 123", &[("123", 0.3)]),
            ("cvc 4567", &[("4567", 0.3)]),
            ("CSC=789", &[("789", 0.3)]),
            ("cvv 12", &[]),
        ];
        for (input, expected) in cases {
            assert_eq!(results(input), expected.to_vec(), "input {input:?}");
        }
    }
}
