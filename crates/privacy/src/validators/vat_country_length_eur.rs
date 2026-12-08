//! EU / UK VAT-number country-length validator, with the German check digit.

use super::prelude::*;

const VAT_COUNTRY_LENGTHS: &[([u8; 2], usize, usize)] = &[
    (*b"AT", 9, 9),
    (*b"BE", 10, 10),
    (*b"BG", 9, 10),
    (*b"CY", 9, 9),
    (*b"CZ", 8, 10),
    (*b"DE", 9, 9),
    (*b"DK", 8, 8),
    (*b"EE", 9, 9),
    (*b"EL", 9, 9), // Greece (alt code)
    (*b"GR", 9, 9),
    (*b"ES", 9, 9),
    (*b"FI", 8, 8),
    (*b"FR", 11, 11),
    (*b"GB", 9, 12),
    (*b"HR", 11, 11),
    (*b"HU", 8, 8),
    (*b"IE", 8, 9),
    (*b"IT", 11, 11),
    (*b"LT", 9, 12),
    (*b"LU", 8, 8),
    (*b"LV", 11, 11),
    (*b"MT", 8, 8),
    (*b"NL", 12, 12),
    (*b"PL", 10, 10),
    (*b"PT", 9, 9),
    (*b"RO", 2, 10),
    (*b"SE", 12, 12),
    (*b"SI", 8, 8),
    (*b"SK", 10, 10),
    (*b"XI", 9, 12), // Northern Ireland post-Brexit
];

/// EU / UK VAT validator: prefix, body length, digits, German check digit.
///
/// Format `<ISO2><alphanumeric>`. Returns [`ValidationOutcome::Valid`] only
/// when the prefix is in the EU / UK / XI table, the body length matches
/// the per-country window, the body contains at least one ASCII digit, and
/// the body does not start with four letters (no VAT format does; BICs do).
/// A `DE` body must also carry a valid ISO 7064 Mod 11, 10 check digit.
/// All other cases return [`ValidationOutcome::Invalid`]. Unknown prefixes
/// and digit-less bodies are rejected to avoid all-uppercase English words
/// (e.g. `CERTIFICATE`, `INFRASTRUCTURE`) being tagged as VAT identifiers.
pub(super) fn validate(candidate: &str) -> ValidationOutcome {
    // Candidate is the regex match: 9–14 ASCII uppercase alphanumeric bytes.
    let Some((prefix, body)) = candidate.as_bytes().split_first_chunk::<2>() else {
        return ValidationOutcome::Invalid;
    };
    let Some(&(_, lo, hi)) = VAT_COUNTRY_LENGTHS.iter().find(|(code, ..)| code == prefix) else {
        return ValidationOutcome::Invalid;
    };
    let has_digit = body.iter().any(u8::is_ascii_digit);
    let letter_led = body
        .get(..4)
        .is_some_and(|head| head.iter().all(u8::is_ascii_alphabetic));
    let shape_ok = has_digit && !letter_led && (lo..=hi).contains(&body.len());
    let check_ok = match prefix {
        b"DE" => candidate.get(2..).is_some_and(de_check_digit_ok),
        _ => true,
    };
    ValidationOutcome::from_bool(shape_ok && check_ok)
}

/// German USt-IdNr: nine digits, leading digit `1-9`, ISO 7064 Mod 11, 10
/// check digit over the first eight.
fn de_check_digit_ok(body: &str) -> bool {
    let Some(digits) = collect_digits::<9>(body) else {
        return false;
    };
    digits[0] != 0 && mod11_10_check_digit(&digits[..8]) == digits[8]
}

#[cfg(test)]
mod tests {
    use super::validate;
    use crate::ValidationOutcome;

    #[test]
    fn german_check_value_ten_maps_to_zero() {
        assert_eq!(validate("DE100000090"), ValidationOutcome::Valid);
        assert_eq!(validate("DE100000091"), ValidationOutcome::Invalid);
    }

    #[test]
    fn german_body_with_letter_rejected() {
        assert_eq!(validate("DE12345678A"), ValidationOutcome::Invalid);
    }

    #[test]
    fn german_wrong_length_rejected() {
        assert_eq!(validate("DE12345678"), ValidationOutcome::Invalid);
        assert_eq!(validate("DE1234567880"), ValidationOutcome::Invalid);
    }
}
