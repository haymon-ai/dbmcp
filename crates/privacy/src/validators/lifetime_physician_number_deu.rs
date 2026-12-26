//! German lifetime physician number (Lebenslange Arztnummer / LANR) checksum validator (KBV spec).
//!
//! The seventh of nine digits checks the first six. Digits 8 and 9 encode the
//! medical specialty and are not part of the checksum.

use super::prelude::*;

pub(super) fn validate(candidate: &str) -> ValidationOutcome {
    let Some(digits) = collect_digits::<9>(candidate) else {
        return ValidationOutcome::Invalid;
    };
    let weights = [4u32, 9, 4, 9, 4, 9];
    let sum: u32 = digits[..6].iter().zip(weights).map(|(d, w)| d * w).sum();
    let expected = (10 - sum % 10) % 10;
    ValidationOutcome::from_bool(digits[6] == expected)
}

#[cfg(test)]
mod tests {
    use super::validate;
    use crate::ValidationOutcome;

    #[test]
    fn wrong_length_rejected() {
        assert_eq!(validate("12345660"), ValidationOutcome::Invalid);
        assert_eq!(validate("1234566010"), ValidationOutcome::Invalid);
    }
}
