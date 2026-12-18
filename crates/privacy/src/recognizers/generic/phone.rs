//! `PHONE_NUMBER` recognizer.
//!
//! Matches an E.164 number: a `+` or IDD `00` prefix, a non-zero country code,
//! then 8–15 significant digits with optional punctuation. The required
//! international prefix keeps bare digit runs (timestamps, IDs, references) out.
//! A `00` number written as one digit run needs a context keyword.
//!
//! National formats (NANP, leading-`0` trunk numbers) score below `min_score`
//! and need a context keyword. A longer digit run that holds one but does not
//! split into whole numbers is matched whole, so none of it stays visible.

use crate::recognizers::prelude::*;

/// Context keywords used by the boost step.
const CONTEXT: &[&str] = &[
    "phone",
    "phonenumber",
    "telephone",
    "tel",
    "cell",
    "cellphone",
    "mobile",
    "call",
    "fax",
    "faxnummer",
    "telefax",
    "telefon",
    "telefonnummer",
    "handy",
    "handynummer",
    "mobil",
    "mobilnummer",
    "rufnummer",
    "festnetz",
    "telefono",
    "movil",
    "gsm",
    "whatsapp",
];

/// Start of a national number: not inside a word or a `+` number, and not
/// after a digit joined by `.`, `-` or `/`.
const START: &str = r"(?<![\w+])(?<!\d[.\-/])";

/// NANP: `(NNN) NNN-NNNN`, `NNN-NNN-NNNN`, optional `1` prefix.
const NANP: &str = r"(?:1[\s.\-]?)?(?:\(\d{3}\)[\s.\-]?|\d{3}[\s.\-])\d{3}[\s.\-]\d{4}";

/// Leading-zero trunk number, such as `030 12345678` or `06.12.34.56.78`.
const LEADING_ZERO: &str = concat!(
    r"(?=\(?0[1-9])",
    // Dates, also with a time after them.
    r"(?!\d{1,2}[./\-]\s?\d{1,2}[./\-]\s?\d{2,4}(?:[\sT\-]+\d{1,2}:\d{2}|(?![./\-]?\d)))",
    r"(?!\d{1,2}\s\d{1,2}\s(?:19|20)\d{2}(?!\d))",
    r"(?!(?<=\d\s)\d{1,2}\s(?:19|20)\d{2}(?!\d))",
    r"(?!0[1-9](?:0[1-9]|1[0-2])(?:19|20)\d{2}(?!\d))",
    // Time ranges such as opening hours.
    r"(?!\d{1,2}\.\d{2}\s*-\s*\d{1,2}\.\d{2}(?!\d))",
    r"\(?0[1-9]\d{0,4}\)?(?:[\s.\-/]{0,3}\d){5,9}",
);

/// One group of a digit run: digits joined by `.`, `-`, `/` or parentheses.
const GROUP: &str = r"[(\d](?:[\d().\-/]*[\d)])?";

/// Build the `PHONE_NUMBER` recognizer.
///
/// # Panics
///
/// Panics only if the bundled regex source or score constant is rejected at construction.
#[must_use]
pub fn phone_number() -> Recognizer {
    let pattern = Pattern::new(
        "intl-e164",
        r"(?<![\w+])(?!00\d+(?![\s.\-/()]*\d))(?:00|\+)[\s.\-/()]*+[1-9](?:[\s.\-/()]*+\d){7,14}",
        Score::from_static(0.4),
    )
    .expect("intl-e164 pattern compiles");
    let unseparated = Pattern::new(
        "intl-e164 (00, unseparated)",
        r"(?<![\w+])00[1-9]\d{7,14}(?![\s.\-/()]*\d)",
        Score::from_static(0.4),
    )
    .expect("unseparated intl-e164 pattern compiles")
    .requiring_context();
    let nanp = Pattern::new(
        "nanp",
        format!(r"{START}{NANP}(?!\w|[.\-]\d)"),
        Score::from_static(0.05),
    )
    .expect("nanp pattern compiles")
    .requiring_context();
    let leading_zero = Pattern::new(
        "national (leading 0)",
        format!(r"{START}{LEADING_ZERO}(?![.\-/]?\d)"),
        Score::from_static(0.05),
    )
    .expect("leading-zero pattern compiles")
    .requiring_context();
    // A run of digit groups with a national number in it that does not split
    // into whole national numbers, such as `087 123-456-7890`. Its national
    // match merges into this span, so no part of the run stays visible.
    let whole = format!(r"{START}(?:{NANP}|{LEADING_ZERO})(?!\w|[.\-/]\d)");
    let run = Pattern::new(
        "national (digit run)",
        format!(
            r"{START}(?<![\d)]\s)(?!(?:{whole}\s)*{whole}(?!\s[(\d]))(?=(?:{GROUP}\s)*(?:{NANP}|{LEADING_ZERO})){GROUP}(?:\s{GROUP})+(?!\w|\s[(\d]|[.\-/(]\d)"
        ),
        Score::from_static(0.05),
    )
    .expect("digit-run pattern compiles")
    .requiring_context();
    Recognizer::new(Entity::PhoneNumber, vec![pattern, unseparated, nanp, leading_zero, run])
        .expect("non-empty pattern list")
        .with_name("PhoneRecognizer")
        .with_category(Category::Contact)
        .with_context(CONTEXT)
}

#[cfg(test)]
mod tests {
    use super::phone_number;

    /// Matches after overlap resolution, as the redactor sees them.
    fn results(text: &str) -> Vec<(&str, f32)> {
        crate::overlap::resolve(text, phone_number().analyze(text))
            .into_iter()
            .map(|r| (&text[r.start..r.end], r.score.as_f32()))
            .collect()
    }

    #[test]
    fn recognizes_phone() {
        let cases: &[(&str, &[(&str, f32)])] = &[
            ("+14155552671", &[("+14155552671", 0.4)]),
            ("+44 20 7946 0958", &[("+44 20 7946 0958", 0.4)]),
            ("+49 30 12345678", &[("+49 30 12345678", 0.4)]),
            ("+43 12345678", &[("+43 12345678", 0.4)]),
            ("+49 36878 620-23924", &[("+49 36878 620-23924", 0.4)]),
            ("+43 5574 6706 0000", &[("+43 5574 6706 0000", 0.4)]),
            ("0049/5235/3-00", &[("0049/5235/3-00", 0.4)]),
            ("0033/1/34317000", &[("0033/1/34317000", 0.4)]),
            ("(415) 555-2671", &[("(415) 555-2671", 0.05)]),
            ("1-555-123-4567", &[("1-555-123-4567", 0.05)]),
            ("555.123.4567", &[("555.123.4567", 0.05)]),
            ("555-123-4567-89", &[]),
            ("12-555-123-4567", &[]),
            ("02012345678", &[("02012345678", 0.05)]),
            ("030 12345678", &[("030 12345678", 0.05)]),
            ("(0221) 123 45 67", &[("(0221) 123 45 67", 0.05)]),
            ("06.12.34.56.78", &[("06.12.34.56.78", 0.05)]),
            ("01.02.2024", &[]),
            ("2024-01-02", &[]),
            ("2021-10-04 09:07:51", &[]),
            ("900000000", &[]),
            ("4111111111111111", &[]),
            ("00012345", &[]),
            ("01022024", &[]),
            ("01 02 2024", &[]),
            ("01. 02. 2024", &[]),
            ("01.02.2024-10:30", &[]),
            ("08.00-17.00", &[]),
            ("09.00 - 18.00", &[]),
            ("06 12 34 56 78", &[("06 12 34 56 78", 0.05)]),
            (
                "555-123-4567 555-987-6543",
                &[("555-123-4567", 0.05), ("555-987-6543", 0.05)],
            ),
            (
                "030 12345678 0171 7654321",
                &[("030 12345678", 0.05), ("0171 7654321", 0.05)],
            ),
            (
                "555-123-4567 555-987-6543 555-111-2222",
                &[("555-123-4567", 0.05), ("555-987-6543", 0.05), ("555-111-2222", 0.05)],
            ),
            ("087 123-456-7890", &[("087 123-456-7890", 0.05)]),
            ("017-123 045-6789", &[("017-123 045-6789", 0.05)]),
            ("12 555-123-4567", &[("12 555-123-4567", 0.05)]),
            ("555-123-4567 89", &[("555-123-4567 89", 0.05)]),
            ("order 4711 030 12345678", &[("4711 030 12345678", 0.05)]),
            ("01 02 2024 12 34", &[]),
            ("01 02 2024 1234", &[]),
            ("01 02 2024 12:34", &[]),
        ];
        for (input, expected) in cases {
            assert_eq!(results(input), expected.to_vec(), "input {input:?}");
        }
    }
}
