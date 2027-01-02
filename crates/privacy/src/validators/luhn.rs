//! Luhn checksum validator for credit-card numbers.

use super::prelude::*;

pub(super) fn validate(candidate: &str) -> ValidationOutcome {
    let digits = || {
        candidate
            .bytes()
            .filter(u8::is_ascii_digit)
            .map(|b| u32::from(b - b'0'))
    };
    ValidationOutcome::from_bool((12..=19).contains(&digits().count()) && luhn_passes(digits()))
}

pub(super) fn luhn_passes<I: IntoIterator<Item = u32>>(digits: I) -> bool
where
    I::IntoIter: DoubleEndedIterator,
{
    let sum: u32 = digits
        .into_iter()
        .rev()
        .enumerate()
        .map(|(i, d)| {
            if i.is_multiple_of(2) {
                d
            } else {
                let n = d * 2;
                if n > 9 { n - 9 } else { n }
            }
        })
        .sum();
    sum.is_multiple_of(10)
}

#[cfg(test)]
mod tests {
    use super::validate;
    use crate::ValidationOutcome;

    #[test]
    fn luhn_valid_visa() {
        assert_eq!(validate("4111-1111-1111-1111"), ValidationOutcome::Valid);
    }

    #[test]
    fn luhn_invalid_visa() {
        assert_eq!(validate("4111-1111-1111-1112"), ValidationOutcome::Invalid);
    }

    #[test]
    fn luhn_rejects_short() {
        assert_eq!(validate("4111111"), ValidationOutcome::Invalid);
    }
}
