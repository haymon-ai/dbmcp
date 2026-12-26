//! US DEA Certificate Number checksum (Luhn-variant over 7 trailing digits).
//!
//! The DEA number is `<letter><letter|9><7 digits>`. The last digit is a
//! check digit derived from the first six per Drug Enforcement Administration
//! spec; the first two characters are ignored by the math.

use super::prelude::*;

pub(super) fn validate(candidate: &str) -> ValidationOutcome {
    let Some(digits) = candidate.get(2..).and_then(collect_digits::<7>) else {
        return ValidationOutcome::Invalid;
    };
    let check = digits[6];
    let computed = (2 * (digits[1] + digits[3] + digits[5]) + (digits[0] + digits[2] + digits[4])) % 10;
    ValidationOutcome::from_bool(computed == check)
}

#[cfg(test)]
mod tests {
    use super::validate;
    use crate::ValidationOutcome;

    #[test]
    fn too_short_rejected() {
        assert_eq!(validate("AB"), ValidationOutcome::Invalid);
        assert_eq!(validate("AB12345"), ValidationOutcome::Invalid);
    }
}
