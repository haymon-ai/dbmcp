//! `POSTCODE` recognizer (5-digit postcode or US ZIP+4, keyword context required).
//!
//! A bare 5-digit code is valid in dozens of countries (Germany, France, Spain,
//! Italy, the US, …), so a match is never tied to one country. Ties with
//! `POSTCODE_DE` are settled in `recognizers::all()`. The keyword list includes
//! the `POSTCODE_DE` keywords, so that a ZIP+4 near a German keyword is still one span.

use crate::recognizers::deu::POSTCODE_DE_CONTEXT;
use crate::recognizers::prelude::*;

const CONTEXT: &[&str] =
    &concat::<{ GENERIC_CONTEXT.len() + POSTCODE_DE_CONTEXT.len() }>(GENERIC_CONTEXT, POSTCODE_DE_CONTEXT);

/// Context keywords for a postcode of any country.
const GENERIC_CONTEXT: &[&str] = &[
    "zip",
    "postcode",
    "post code",
    "postal",
    "address",
    "adresse",
    "city",
    "delivery",
    "mailing",
    "shipping",
    "correspondence",
];

/// Join two keyword lists into one array of length `N`, `a` first.
const fn concat<const N: usize>(a: &[&'static str], b: &[&'static str]) -> [&'static str; N] {
    assert!(a.len() + b.len() == N, "N must equal the summed lengths");
    let mut out = [""; N];
    let mut i = 0;
    while i < N {
        out[i] = if i < a.len() { a[i] } else { b[i - a.len()] };
        i += 1;
    }
    out
}

/// Build the `POSTCODE` recognizer.
///
/// # Panics
///
/// Panics only if the bundled regex source or score literal is rejected at construction.
#[must_use]
pub fn postcode() -> Recognizer {
    // Every 5-digit code but `00000`, plus an optional ZIP+4 suffix after a dash, a
    // minus sign or a (no-break) space. No lookaround, so fancy-regex hands it to
    // the faster `regex` engine.
    let pattern = Pattern::new(
        "Postcode",
        r"\b(?:[1-9]\d{4}|0[1-9]\d{3}|00[1-9]\d{2}|000[1-9]\d|0000[1-9])(?:[-\x{2010}-\x{2014}\x{2212} \x{A0}]\d{4})?\b",
        Score::from_static(0.05),
    )
    .expect("static postcode pattern compiles")
    .requiring_context();
    Recognizer::new(Entity::Postcode, vec![pattern])
        .expect("non-empty pattern list")
        .with_name("PostcodeRecognizer")
        .with_category(Category::Contact)
        .with_context(CONTEXT)
}

#[cfg(test)]
mod tests {
    use super::postcode;

    fn results(text: &str) -> Vec<(&str, f32)> {
        postcode()
            .analyze(text)
            .into_iter()
            .map(|r| (&text[r.start..r.end], r.score.as_f32()))
            .collect()
    }

    #[test]
    fn recognizes_postcode() {
        let cases: &[(&str, &[(&str, f32)])] = &[
            ("75008", &[("75008", 0.05)]),
            ("00501", &[("00501", 0.05)]),
            ("01000", &[("01000", 0.05)]),
            ("99999", &[("99999", 0.05)]),
            ("12 rue X, 75008 Paris", &[("75008", 0.05)]),
            ("94105-1234", &[("94105-1234", 0.05)]),
            ("00501-0000", &[("00501-0000", 0.05)]),
            ("1 Main St, Springfield, IL 62704-1234", &[("62704-1234", 0.05)]),
            ("94105–1234", &[("94105–1234", 0.05)]),
            ("94105−1234", &[("94105−1234", 0.05)]),
            ("94105 1234", &[("94105 1234", 0.05)]),
            ("94105\u{a0}1234", &[("94105\u{a0}1234", 0.05)]),
            ("94105  1234", &[("94105", 0.05)]),
            ("94105_1234", &[]),
            ("94105-12345", &[("94105", 0.05), ("12345", 0.05)]),
            ("941051234", &[]),
            ("00000-1234", &[]),
            ("00000", &[]),
            ("750080", &[]),
            ("7500", &[]),
            ("", &[]),
        ];
        for (input, expected) in cases {
            assert_eq!(results(input), expected.to_vec(), "input {input:?}");
        }
    }
}
