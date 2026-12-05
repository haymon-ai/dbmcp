//! German medical practice ID (Betriebsstättennummer / BSNR) structural validator.
//!
//! No published checksum exists. The validator enforces the structural
//! invariants documented by the Kassenärztliche Bundesvereinigung: exactly
//! nine digits and not the all-zero placeholder.

use super::prelude::*;

pub(super) fn validate(candidate: &str) -> ValidationOutcome {
    let Some(digits) = collect_digits::<9>(candidate) else {
        return ValidationOutcome::Invalid;
    };
    if digits.iter().all(|d| *d == 0) {
        return ValidationOutcome::Invalid;
    }
    ValidationOutcome::Unknown
}

#[cfg(test)]
mod tests {
    use super::validate;
    use crate::ValidationOutcome;

    #[test]
    fn wrong_length_rejected() {
        assert_eq!(validate("02123456"), ValidationOutcome::Invalid);
        assert_eq!(validate("0212345689"), ValidationOutcome::Invalid);
    }
}
