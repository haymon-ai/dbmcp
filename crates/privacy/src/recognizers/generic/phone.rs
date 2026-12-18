//! `PHONE_NUMBER` recognizer.
//!
//! Matches an E.164 number: a `+` or IDD `00` prefix, a non-zero country code,
//! then 8–15 significant digits with optional punctuation. The required
//! international prefix keeps bare digit runs (timestamps, IDs, references) out.
//! A `00` number written as one digit run needs a context keyword.
//!
//! National formats need a context keyword too: NANP (`(NNN) NNN-NNNN`,
//! `NNN-NNN-NNNN`, optional `1` prefix) and leading-zero trunk numbers
//! (`030 12345678`, `06.12.34.56.78`). Their base score is below `min_score`.
//! Guards keep dates (`01.02.2024`, `01 02 2024`, `01022024`) and time ranges
//! (`08.00-17.00`) out. Whitespace ends a national number when another number
//! follows, so two numbers in one cell are both matched. A national number
//! without separators (`4155552671`) is not matched.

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
        r"(?<![\w+])(?<!\d[.\-])(?:1[\s.\-]?)?(?:\(\d{3}\)[\s.\-]?|\d{3}[\s.\-])\d{3}[\s.\-]\d{4}(?!\w|[.\-]\d)",
        Score::from_static(0.05),
    )
    .expect("nanp pattern compiles")
    .requiring_context();
    let leading_zero = Pattern::new(
        "national (leading 0)",
        concat!(
            r"(?<![\w+])(?<!\d[.\-/])",
            // Dates, also with a time after them.
            r"(?!\d{1,2}[./\-]\s?\d{1,2}[./\-]\s?\d{2,4}(?:[\sT\-]+\d{1,2}:\d{2}|(?![./\-]?\d)))",
            r"(?!\d{1,2}\s\d{1,2}\s(?:19|20)\d{2}(?!\s?\d))",
            r"(?!(?:0[1-9]|[12]\d|3[01])(?:0[1-9]|1[0-2])(?:19|20)\d{2}(?!\d))",
            // Time ranges such as opening hours.
            r"(?!\d{1,2}\.\d{2}\s*-\s*\d{1,2}\.\d{2}(?!\d))",
            r"\(?0[1-9]\d{0,4}\)?(?:[\s.\-/]{0,3}\d){5,9}(?![.\-/]?\d)",
        ),
        Score::from_static(0.05),
    )
    .expect("leading-zero pattern compiles")
    .requiring_context();
    Recognizer::new(Entity::PhoneNumber, vec![pattern, unseparated, nanp, leading_zero])
        .expect("non-empty pattern list")
        .with_name("PhoneRecognizer")
        .with_category(Category::Contact)
        .with_context(CONTEXT)
}

#[cfg(test)]
mod tests {
    use super::phone_number;

    fn results(text: &str) -> Vec<(&str, f32)> {
        phone_number()
            .analyze(text)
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
            ("1.2.24", &[]),
            ("2024-01-02", &[]),
            ("2021-10-04 09:07:51", &[]),
            ("900000000", &[]),
            ("4111111111111111", &[]),
            ("0461234567", &[("0461234567", 0.05)]),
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
                "030 1234567\n0171 7654321",
                &[("030 1234567", 0.05), ("0171 7654321", 0.05)],
            ),
            (
                "030 12345678 0171 7654321",
                &[("030 12345678", 0.05), ("0171 7654321", 0.05)],
            ),
        ];
        for (input, expected) in cases {
            assert_eq!(results(input), expected.to_vec(), "input {input:?}");
        }
    }
}
