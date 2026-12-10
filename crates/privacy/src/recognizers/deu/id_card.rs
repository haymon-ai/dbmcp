//! `ID_CARD_DE` recognizer (Personalausweisnummer).
//!
//! The printed nine-character number has no check digit; the ten-character
//! form adds the ICAO check digit of the machine-readable zone. Both need a
//! context keyword.

use crate::recognizers::prelude::*;

/// Context keywords for DE Personalausweis.
const CONTEXT: &[&str] = &[
    "personalausweis",
    "ausweis",
    "personalausweisnummer",
    "ausweisnummer",
    "ausweisdokument",
    "dokumentennummer",
    "npa",
    "neuer personalausweis",
    "personalausweisgesetz",
    "pauwsg",
    "bundespersonalausweis",
    "identity card",
    "national id",
];

/// Build the `ID_CARD_DE` recognizer.
///
/// # Panics
///
/// Panics only if either bundled regex source or score literal is rejected at construction.
#[must_use]
pub fn id_card_deu() -> Recognizer {
    let patterns = vec![
        Pattern::new(
            "DE Personalausweisnummer",
            r"(?i)\b[CFGHJKLMNPRTVWXYZ][CFGHJKLMNPRTVWXYZ0-9]{8}\b",
            Score::from_static(0.4),
        )
        .expect("static DE ID card pattern compiles")
        .requiring_context(),
        Pattern::new(
            "DE Personalausweisnummer (ICAO check digit)",
            r"(?i)\b[CFGHJKLMNPRTVWXYZ][CFGHJKLMNPRTVWXYZ0-9]{8}[0-9]\b",
            Score::from_static(0.4),
        )
        .expect("static DE ID card check-digit pattern compiles")
        .requiring_context(),
    ];
    Recognizer::new(Entity::IdCardDe, patterns)
        .expect("non-empty pattern list")
        .with_name("IdCardDeuRecognizer")
        .with_validator(Validator::IcaoCheckDigit)
        .with_category(Category::Government)
        .with_context(CONTEXT)
}

#[cfg(test)]
mod tests {
    use super::id_card_deu;

    fn results(text: &str) -> Vec<(&str, f32)> {
        id_card_deu()
            .analyze(text)
            .into_iter()
            .map(|r| (&text[r.start..r.end], r.score.as_f32()))
            .collect()
    }

    #[test]
    fn recognizes_id_card_deu() {
        let cases: &[(&str, &[(&str, f32)])] = &[
            ("L01X00T47", &[("L01X00T47", 0.4)]),
            ("WRNK9L4K9", &[("WRNK9L4K9", 0.4)]),
            ("M2XKV7RCZ", &[("M2XKV7RCZ", 0.4)]),
            ("T22000129", &[("T22000129", 0.4)]),
            ("l01x00t47", &[("l01x00t47", 0.4)]),
            ("Ausweis Nr. T22000129 gültig bis 2025.", &[("T22000129", 0.4)]),
            ("ZNK6C44H5", &[("ZNK6C44H5", 0.4)]),
            ("L01X00T471", &[("L01X00T471", 1.0)]),
            ("T220001293", &[("T220001293", 1.0)]),
            ("L01X00T477", &[]),
            ("C01X00T47", &[("C01X00T47", 0.4)]),
            ("A01X00T47", &[]),
            ("L01O00T47", &[]),
            ("123456789", &[]),
            ("T2200012", &[]),
            ("L01X00T47A", &[]),
            ("", &[]),
        ];
        for (input, expected) in cases {
            assert_eq!(results(input), expected.to_vec(), "input {input:?}");
        }
    }
}
