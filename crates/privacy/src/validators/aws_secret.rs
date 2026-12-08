//! AWS secret-access-key filter: rejects hex strings, low-entropy strings and AWS's example keys.

use super::prelude::*;

/// AWS's documented example secret access keys.
const EXAMPLE_KEYS: [&str; 2] = [
    "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
    "je7MtGbClwBF/2Zp9Utk/h3yCo8nvbEXAMPLEKEY",
];

/// Shannon entropy, in bits per character, below which a candidate is a repeated-character run.
///
/// Random 40-character base64 strings rarely fall below 4.1, so this floor
/// only catches runs such as `AAAA…`; hex strings are rejected on their own.
const MIN_ENTROPY: f64 = 3.5;

/// AWS secret-access-key validator.
///
/// `candidate` may hold JSON-escaped slashes (`\/`), which count as `/`.
/// Rejects all-hex candidates (SHA-1 hashes, git ids), candidates below
/// [`MIN_ENTROPY`] and [`EXAMPLE_KEYS`]; abstains on the rest. Never returns
/// [`ValidationOutcome::Valid`]: the context keyword decides.
pub(super) fn validate(candidate: &str) -> ValidationOutcome {
    let candidate = candidate.replace("\\/", "/");
    if EXAMPLE_KEYS.contains(&candidate.as_str())
        || candidate.bytes().all(|b| b.is_ascii_hexdigit())
        || entropy(&candidate) < MIN_ENTROPY
    {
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
    fn random_key_with_below_average_entropy_is_unknown() {
        // Entropy 4.19: a real key can score this low.
        assert_eq!(
            validate("5u44DS11fhed2u2SIa14HaIJ7O2iff5fJ5SR9zfz"),
            ValidationOutcome::Unknown
        );
    }

    #[test]
    fn json_escaped_slashes_count_as_slashes() {
        assert_eq!(
            validate(r"wJalrXUtnFEMI\/K7MDENG\/bPxRfiCYEXAMPLEKEY"),
            ValidationOutcome::Invalid
        );
        assert_eq!(
            validate(r"E894OSrUjap0KPCYnYh5iF7\/TawspYDuXPEiSoGE"),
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
