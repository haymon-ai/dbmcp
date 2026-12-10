//! `PASSPORT_DE` recognizer (Reisepassnummer).
//!
//! The printed nine-character number has no check digit; the ten-character
//! form adds the ICAO check digit of the machine-readable zone. Both need a
//! context keyword.

use crate::recognizers::prelude::*;

/// Context keywords for DE Reisepass.
const CONTEXT: &[&str] = &[
    "reisepass",
    "passnummer",
    "reisepassnummer",
    "passport",
    "passport number",
    "pass-nr",
    "dokumentennummer",
    "bundesrepublik deutschland",
    "ausweisdokument",
    "mrz",
];

/// Build the `PASSPORT_DE` recognizer.
///
/// # Panics
///
/// Panics only if either bundled regex source or score literal is rejected at construction.
#[must_use]
pub fn passport_deu() -> Recognizer {
    let patterns = vec![
        Pattern::new(
            "DE Reisepassnummer",
            r"(?i)\b[CFGHJKLMNPRTVWXYZ][CFGHJKLMNPRTVWXYZ0-9]{8}\b",
            Score::from_static(0.1),
        )
        .expect("static DE passport pattern compiles")
        .requiring_context(),
        Pattern::new(
            "DE Reisepassnummer (ICAO check digit)",
            r"(?i)\b[CFGHJKLMNPRTVWXYZ][CFGHJKLMNPRTVWXYZ0-9]{8}[0-9]\b",
            Score::from_static(0.4),
        )
        .expect("static DE passport check-digit pattern compiles")
        .requiring_context(),
    ];
    Recognizer::new(Entity::PassportDe, patterns)
        .expect("non-empty pattern list")
        .with_name("PassportDeuRecognizer")
        .with_validator(Validator::IcaoCheckDigit)
        .with_category(Category::Government)
        .with_context(CONTEXT)
}

#[cfg(test)]
mod tests {
    use super::passport_deu;

    fn results(text: &str) -> Vec<(&str, f32)> {
        passport_deu()
            .analyze(text)
            .into_iter()
            .map(|r| (&text[r.start..r.end], r.score.as_f32()))
            .collect()
    }

    #[test]
    fn recognizes_passport_deu() {
        let cases: &[(&str, &[(&str, f32)])] = &[
            ("C01X00T47", &[("C01X00T47", 0.1)]),
            ("K34L6GT77", &[("K34L6GT77", 0.1)]),
            ("CZ6311T4Z", &[("CZ6311T4Z", 0.1)]),
            ("c01x00t47", &[("c01x00t47", 0.1)]),
            ("Reisepass C01X00T47 ausgestellt am 01.01.2020.", &[("C01X00T47", 0.1)]),
            ("C01X00T478", &[("C01X00T478", 1.0)]),
            ("CZ6311T472", &[("CZ6311T472", 1.0)]),
            ("C01X00T477", &[]),
            ("L01X00T47", &[("L01X00T47", 0.1)]),
            ("A01X00T47", &[]),
            ("C01O00T47", &[]),
            ("901234567", &[]),
            ("C0123456", &[]),
            ("C01X00T47A", &[]),
            ("C01X00T4781", &[]),
            ("", &[]),
        ];
        for (input, expected) in cases {
            assert_eq!(results(input), expected.to_vec(), "input {input:?}");
        }
    }
}
