//! ICAO Doc 9303 document-number check digit.
//!
//! German passport and ID card numbers are nine characters with no check digit
//! of their own; the machine-readable zone appends one as a tenth. A ten-character
//! candidate is checked (weights `[7, 3, 1]`, letters `A=10 .. Z=35`, sum
//! modulo 10); any other length abstains.

use super::prelude::*;

pub(super) fn validate(candidate: &str) -> ValidationOutcome {
    let bytes = candidate.trim().as_bytes();
    if !bytes.is_ascii() {
        return ValidationOutcome::Invalid;
    }
    if bytes.len() != 10 {
        return ValidationOutcome::Unknown;
    }
    let (number, check) = (&bytes[..9], bytes[9]);
    if !check.is_ascii_digit() {
        return ValidationOutcome::Invalid;
    }
    let mut total: u32 = 0;
    for (b, weight) in number.iter().zip([7u32, 3, 1].into_iter().cycle()) {
        let value = match b.to_ascii_uppercase() {
            d @ b'0'..=b'9' => u32::from(d - b'0'),
            l @ b'A'..=b'Z' => u32::from(l - b'A') + 10,
            _ => return ValidationOutcome::Invalid,
        };
        total += value * weight;
    }
    ValidationOutcome::from_bool(total % 10 == u32::from(check - b'0'))
}

#[cfg(test)]
mod tests {
    use super::validate;
    use crate::ValidationOutcome;

    #[test]
    fn rejects_what_the_patterns_let_through() {
        assert_eq!(validate("L01X00T47A"), ValidationOutcome::Invalid);
        assert_eq!(validate("C01\u{212A}00T478"), ValidationOutcome::Invalid);
    }
}
