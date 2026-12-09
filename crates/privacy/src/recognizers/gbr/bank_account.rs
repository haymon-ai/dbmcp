//! `BANK_ACCOUNT_UK` recognizer (8 digits, keyword-context gated).

use crate::recognizers::families::{BANK_ACCOUNT_CONTEXT, BANK_ACCOUNT_WEAK_CONTEXT};
use crate::recognizers::prelude::*;

/// Country cues for UK bank account.
const CUES: &[&str] = &["sort code", "sortcode", "building society", "current account"];

/// Build the `BANK_ACCOUNT_UK` recognizer.
///
/// # Panics
///
/// Panics only if the bundled regex source or score literal is rejected at construction.
#[must_use]
pub fn bank_account_gbr() -> Recognizer {
    let pattern = Pattern::new("UK bank account (8 digits)", r"\b\d{8}\b", Score::from_static(0.05))
        .expect("static UK bank-account pattern compiles");
    Recognizer::new(Entity::BankAccountUk, vec![pattern])
        .expect("non-empty pattern list")
        .with_name("BankAccountGbrRecognizer")
        .with_category(Category::Financial)
        .with_context(BANK_ACCOUNT_CONTEXT)
        .with_cues(CUES)
        .with_weak_context(BANK_ACCOUNT_WEAK_CONTEXT)
}

#[cfg(test)]
mod tests {
    use super::bank_account_gbr;

    fn results(text: &str) -> Vec<(&str, f32)> {
        bank_account_gbr()
            .analyze(text)
            .into_iter()
            .map(|r| (&text[r.start..r.end], r.score.as_f32()))
            .collect()
    }

    #[test]
    fn recognizes_bank_account_gbr() {
        let cases: &[(&str, &[(&str, f32)])] = &[
            ("acct 12345678", &[("12345678", 0.05)]),
            ("IBAN account 12345678", &[("12345678", 0.05)]),
            ("12345678", &[("12345678", 0.05)]),
            ("44455512", &[("44455512", 0.05)]),
            ("900000000", &[]),
            ("1234567890", &[]),
            ("account 1234567", &[]),
            ("123456", &[]),
        ];
        for (input, expected) in cases {
            assert_eq!(results(input), expected.to_vec(), "input {input:?}");
        }
    }
}
