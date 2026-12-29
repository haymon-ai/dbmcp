//! `BANK_ACCOUNT_UK` recognizer (8 digits, keyword-context gated).

use crate::recognizers::families::{BANK_ACCOUNT_CONTEXT, BANK_ACCOUNT_WEAK_CONTEXT};
use crate::recognizers::prelude::*;

const CUES: &[&str] = &["sort code", "sortcode", "building society", "current account"];

/// Build the `BANK_ACCOUNT_UK` recognizer.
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
    use crate::recognizers::testing::assert_cases;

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
        assert_cases(&bank_account_gbr(), cases);
    }
}
