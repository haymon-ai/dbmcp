//! Shared helpers for the PII benches: sample PII values and payload
//! synthesis on top of them.

#![allow(dead_code)]

use dbmcp_privacy::{AnalyzeOptions, Analyzer, RecognizerResult};

/// Input sizes (bytes) swept by the throughput benches.
pub const SIZES: &[usize] = &[1024, 8 * 1024, 64 * 1024, 512 * 1024];

/// Sample credit card numbers.
pub const CREDIT_CARD: &[&str] = &[
    "4111-1111-1111-1111",
    "4111111111111111",
    "5500 0000 0000 0004",
    "6011000000000004",
];

/// Sample email addresses.
pub const EMAIL: &[&str] = &[
    "jane.doe@example.com",
    "support+tickets@haymon.ai",
    "foo_bar.baz@sub.domain.co",
];

/// Sample IBANs.
pub const IBAN: &[&str] = &[
    "DE89370400440532013000",
    "GB82WEST12345698765432",
    "FR1420041010050500013M02606",
];

/// Sample IPv4 and IPv6 addresses.
pub const IP: &[&str] = &["192.168.1.1", "10.0.0.1", "2001:db8::1", "::1"];

/// Sample URLs.
pub const URL: &[&str] = &[
    "https://example.com",
    "http://localhost:8080/path?q=1",
    "https://sub.domain.co.uk/very/deep/path",
];

const FILLER: &str = "the quick brown fox jumps over the lazy dog while logs ship and metrics tick along the wire ";

/// Build a deterministic payload of approximately `size_bytes` bytes by
/// interleaving filler prose with `positives` modulo the input slice.
#[must_use]
pub fn synth_payload(size_bytes: usize, positives: &[String]) -> String {
    assert!(!positives.is_empty(), "positives must not be empty");
    let mut out = String::with_capacity(size_bytes + 256);
    let mut cycle = positives.iter().cycle();
    while out.len() < size_bytes {
        out.push_str(FILLER);
        out.push_str(cycle.next().expect("positives non-empty"));
        out.push(' ');
    }
    out
}

/// Build a mixed payload using samples of every entity above.
#[must_use]
pub fn mixed_payload(size_bytes: usize) -> String {
    synth_payload(size_bytes, &pii_pool(&[EMAIL, CREDIT_CARD, IBAN, IP, URL]))
}

/// Concatenate the samples of each set into a single pool.
#[must_use]
pub fn pii_pool(sets: &[&[&str]]) -> Vec<String> {
    sets.iter()
        .flat_map(|set| set.iter().map(|v| (*v).to_owned()))
        .collect()
}

/// Pre-compute analyzer results for `text` so anonymizer benches don't pay
/// recognition cost on the hot path.
#[must_use]
pub fn sample_results(analyzer: &Analyzer, text: &str) -> Vec<RecognizerResult> {
    analyzer.analyze(text, &AnalyzeOptions::default())
}
