//! US routing recognizers, both keyword-context gated:
//!
//! - `ROUTING_NUMBER_US` (`routing_number_usa`): 9 digits that pass the ABA checksum.
//! - `BANK_CODE` (`bank_code_usa`): 9 digits with no checksum; a value that
//!   fails the checksum gets this label, because `ROUTING_NUMBER_US` drops it.

use crate::recognizers::families::ROUTING_CONTEXT;
use crate::recognizers::prelude::*;

/// Build the `ROUTING_NUMBER_US` recognizer.
///
/// # Panics
///
/// Panics only if the bundled regex source or score literal is rejected at construction.
#[must_use]
pub fn routing_number_usa() -> Recognizer {
    let pattern = Pattern::new("US ABA routing", r"\b\d{9}\b", Score::from_static(0.4))
        .expect("static ABA routing pattern compiles")
        .requiring_context();
    Recognizer::new(Entity::RoutingNumberUs, vec![pattern])
        .expect("non-empty pattern list")
        .with_name("RoutingNumberUsaRecognizer")
        .with_validator(Validator::AbaRoutingUsa)
        .with_category(Category::Financial)
        .with_context(ROUTING_CONTEXT)
}

/// Words that end the `BANK_CODE` keyword window: a 9-digit value after them is an account number.
const BANK_CODE_WINDOW_STOPS: &[&str] = &["account", "acct"];

/// Build the `BANK_CODE` recognizer for routing-shaped values with no ABA checksum.
///
/// # Panics
///
/// Panics only if the bundled regex source or score literal is rejected at construction.
#[must_use]
pub fn bank_code_usa() -> Recognizer {
    let pattern = Pattern::new("US routing (unvalidated)", r"\b\d{9}\b", Score::from_static(0.1))
        .expect("static unvalidated routing pattern compiles")
        .requiring_context();
    Recognizer::new(Entity::BankCode, vec![pattern])
        .expect("non-empty pattern list")
        .with_name("BankCodeUsaRecognizer")
        .with_category(Category::Financial)
        .with_context(ROUTING_CONTEXT)
        .with_window_stops(BANK_CODE_WINDOW_STOPS)
}

#[cfg(test)]
mod tests {
    use super::{bank_code_usa, routing_number_usa};

    fn results(text: &str) -> Vec<(&str, f32)> {
        routing_number_usa()
            .analyze(text)
            .into_iter()
            .map(|r| (&text[r.start..r.end], r.score.as_f32()))
            .collect()
    }

    #[test]
    fn recognizes_routing_number_usa() {
        let cases: &[(&str, &[(&str, f32)])] = &[
            ("bank routing 021000021", &[("021000021", 1.0)]),
            ("aba 021000021", &[("021000021", 1.0)]),
            ("rtn=021000021", &[("021000021", 1.0)]),
            ("version 021000021", &[("021000021", 1.0)]),
            ("bank routing 021000020", &[]),
            ("bank routing 121000021", &[]),
            ("bank routing 12345678", &[]),
            ("", &[]),
        ];
        for (input, expected) in cases {
            assert_eq!(results(input), expected.to_vec(), "input {input:?}");
        }
    }

    #[test]
    fn recognizes_bank_code_usa() {
        let results = |text: &'static str| -> Vec<(&str, f32)> {
            bank_code_usa()
                .analyze(text)
                .into_iter()
                .map(|r| (&text[r.start..r.end], r.score.as_f32()))
                .collect()
        };
        let cases: &[(&str, &[(&str, f32)])] = &[
            ("bank routing 123456789", &[("123456789", 0.1)]),
            ("bank routing 021000021", &[("021000021", 0.1)]),
            ("aba 021000020", &[("021000020", 0.1)]),
            ("bank routing 12345678", &[]),
            ("bank routing 1234567890", &[]),
            ("", &[]),
        ];
        for (input, expected) in cases {
            assert_eq!(results(input), expected.to_vec(), "input {input:?}");
        }
    }
}
