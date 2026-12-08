//! AWS secret-access-key filter: rejects low-entropy strings and AWS's example keys.

use super::prelude::*;

/// AWS's documented example secret access keys.
const EXAMPLE_KEYS: [&str; 2] = [
    "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
    "je7MtGbClwBF/2Zp9Utk/h3yCo8nvbEXAMPLEKEY",
];

/// Lowest Shannon entropy, in bits per character, a real secret access key has.
///
/// Hex strings top out at 4.0, so SHA-1 hashes and git ids fall below it.
const MIN_ENTROPY: f64 = 4.25;

/// AWS secret-access-key validator.
///
/// Rejects candidates below [`MIN_ENTROPY`] and [`EXAMPLE_KEYS`]; abstains on
/// the rest. Never returns [`ValidationOutcome::Valid`]: the context keyword decides.
pub(super) fn validate(candidate: &str) -> ValidationOutcome {
    if EXAMPLE_KEYS.contains(&candidate) || entropy(candidate) < MIN_ENTROPY {
        ValidationOutcome::Invalid
    } else {
        ValidationOutcome::Unknown
    }
}

/// Shannon entropy of `candidate`'s bytes, in bits per byte.
fn entropy(candidate: &str) -> f64 {
    let mut counts = [0_u32; 256];
    for byte in candidate.bytes() {
        counts[usize::from(byte)] += 1;
    }
    let len = f64::from(u32::try_from(candidate.len()).unwrap_or(u32::MAX));
    counts
        .iter()
        .filter(|&&count| count > 0)
        .map(|&count| {
            let p = f64::from(count) / len;
            -p * p.log2()
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::validate;
    use crate::ValidationOutcome;

    #[test]
    fn random_looking_key_is_unknown() {
        assert_eq!(
            validate("E894OSrUjap0KPCYnYh5iF7ZTawspYDuXPEiSoGE"),
            ValidationOutcome::Unknown
        );
    }

    #[test]
    fn hex_is_invalid() {
        assert_eq!(
            validate("da39a3ee5e6b4b0d3255bfef95601890afd80709"),
            ValidationOutcome::Invalid
        );
        assert_eq!(
            validate("DA39A3EE5E6B4B0D3255BFEF95601890AFD80709"),
            ValidationOutcome::Invalid
        );
    }

    #[test]
    fn aws_example_keys_are_invalid() {
        assert_eq!(
            validate("wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY"),
            ValidationOutcome::Invalid
        );
        assert_eq!(
            validate("je7MtGbClwBF/2Zp9Utk/h3yCo8nvbEXAMPLEKEY"),
            ValidationOutcome::Invalid
        );
    }

    #[test]
    fn low_entropy_base64_is_invalid() {
        assert_eq!(
            validate("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"),
            ValidationOutcome::Invalid
        );
    }
}
