//! `API_KEY` recognizer (5 fixed-format providers + keyword-gated AWS secret).
//!
//! Per FR-204 / clarification 2026-05-06 Q5: five named providers only — AWS
//! access key, AWS secret access key, `GitHub` PAT, Stripe live keys, Google
//! API, `OpenAI`. No generic high-entropy fallback. AWS secret is weak on its
//! own (the regex alone matches any 40-char base64 run), so it counts only
//! after a secret-key keyword such as `aws_secret_access_key`, and its
//! validator skips low-entropy values and AWS's documented example keys.

use crate::recognizers::prelude::*;

/// Build the strongly-anchored `API_KEY` recognizer (AWS access, `GitHub`, Stripe, Google, `OpenAI`).
///
/// # Panics
///
/// Panics only if any bundled regex source or score literal is rejected at construction.
#[must_use]
pub fn api_key_strong() -> Recognizer {
    let s = Score::from_static(0.6);
    let patterns = vec![
        Pattern::new("AWS access", r"\bAKIA[A-Z2-7]{16}\b", s).expect("AWS access compiles"),
        Pattern::new("GitHub PAT", r"\bgh[pousr]_[A-Za-z0-9]{36}\b", s).expect("GitHub PAT compiles"),
        Pattern::new("Stripe live", r"\b(?:sk|pk)_live_[A-Za-z0-9]{24,}\b", s).expect("Stripe compiles"),
        Pattern::new("Google API", r"\bAIza[0-9A-Za-z_\-]{35}\b", s).expect("Google API compiles"),
        Pattern::new("OpenAI", r"\bsk-[A-Za-z0-9]{48}\b", s).expect("OpenAI compiles"),
    ];
    Recognizer::new(Entity::ApiKey, patterns)
        .expect("non-empty pattern list")
        .with_name("ApiKeyRecognizer")
        .with_category(Category::DigitalIdentity)
}

/// Context keywords for AWS secret access keys.
///
/// Underscored forms match inline text such as `AWS_SECRET_ACCESS_KEY=…`
/// (text words keep `_`); spaced forms match column names, JSON keys and
/// prose; glued forms match camelCase text such as `aws.secretKey=…` (text
/// words are not split at camelCase) and all-lowercase column names.
const AWS_SECRET_CONTEXT: &[&str] = &[
    "aws_secret_access_key",
    "secret_access_key",
    "secretaccesskey",
    "secret access key",
    "aws_secret_key",
    "awssecretkey",
    "secret_key",
    "secretkey",
    "secret key",
    "aws_secret",
    "aws secret",
];

/// Build the weak-pattern AWS secret-access-key recognizer.
///
/// AWS secrets are 40-char base64 runs, too weak alone: the pattern requires
/// a secret-key keyword (such as `aws_secret_access_key`) in the
/// [context window](crate::context), and a match without one is dropped.
/// [`Validator::AwsSecret`] rejects low-entropy values (hex hashes included)
/// and AWS's example keys. A JSON-escaped slash (`\/`, as MariaDB and SQLite
/// JSON text may hold) counts as one character of the run.
///
/// # Panics
///
/// Panics only if the bundled regex source or score literal is rejected at construction.
#[must_use]
pub fn api_key_aws_secret() -> Recognizer {
    let pattern = Pattern::new(
        "AWS secret",
        r"(?<![A-Za-z0-9+/\\])(?:[A-Za-z0-9+/]|\\/){40}(?![A-Za-z0-9+/]|\\/)",
        Score::from_static(0.3),
    )
    .expect("AWS secret pattern compiles")
    .requiring_context();
    Recognizer::new(Entity::ApiKey, vec![pattern])
        .expect("non-empty pattern list")
        .with_name("ApiKeyAwsSecretRecognizer")
        .with_category(Category::DigitalIdentity)
        .with_validator(Validator::AwsSecret)
        .with_context(AWS_SECRET_CONTEXT)
}

#[cfg(test)]
mod tests {
    use super::{api_key_aws_secret, api_key_strong};

    fn results_strong(text: &str) -> Vec<(&str, f32)> {
        api_key_strong()
            .analyze(text)
            .into_iter()
            .map(|r| (&text[r.start..r.end], r.score.as_f32()))
            .collect()
    }

    fn results_secret(text: &str) -> Vec<(&str, f32)> {
        api_key_aws_secret()
            .analyze(text)
            .into_iter()
            .map(|r| (&text[r.start..r.end], r.score.as_f32()))
            .collect()
    }

    #[test]
    fn recognizes_api_key_strong() {
        let cases: &[(&str, &[(&str, f32)])] = &[
            (
                "aws_access_key_id=AKIAIOSFODNN7EXAMPLE",
                &[("AKIAIOSFODNN7EXAMPLE", 0.6)],
            ),
            (
                "GH_TOKEN=ghp_aBcDeFgHiJkLmNoPqRsTuVwXyZ0123456789",
                &[("ghp_aBcDeFgHiJkLmNoPqRsTuVwXyZ0123456789", 0.6)],
            ),
            (
                "STRIPE=sk_live_aBcDeFgHiJkLmNoPqRsTuVwX",
                &[("sk_live_aBcDeFgHiJkLmNoPqRsTuVwX", 0.6)],
            ),
            (
                "GOOGLE_API_KEY=AIzaAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
                &[("AIzaAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA", 0.6)],
            ),
            (
                "OPENAI=sk-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                &[("sk-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", 0.6)],
            ),
            ("AKIA0OSFODNN7EXAMPLE", &[]),
            ("AKIAIOSFODNN8EXAMPLE", &[]),
            ("GH_TOKEN=ghp_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", &[]),
            ("CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC", &[]),
            ("", &[]),
        ];
        for (input, expected) in cases {
            assert_eq!(results_strong(input), expected.to_vec(), "input {input:?}");
        }
    }

    #[test]
    fn recognizes_api_key_aws_secret() {
        let cases: &[(&str, &[(&str, f32)])] = &[
            (
                "aws_secret_access_key=E894OSrUjap0KPCYnYh5iF7ZTawspYDuXPEiSoGE",
                &[("E894OSrUjap0KPCYnYh5iF7ZTawspYDuXPEiSoGE", 0.3)],
            ),
            (
                "E894OSrUjap0KPCYnYh5iF7ZTawspYDuXPEiSoGE",
                &[("E894OSrUjap0KPCYnYh5iF7ZTawspYDuXPEiSoGE", 0.3)],
            ),
            (
                r#"{"SecretAccessKey":"E894OSrUjap0KPCYnYh5iF7\/TawspYDuXPEiSoGE"}"#,
                &[(r"E894OSrUjap0KPCYnYh5iF7\/TawspYDuXPEiSoGE", 0.3)],
            ),
            (r"E894OSrUjap0KPCYnYh5iF7\/TawspYDuXPEiSoGEx", &[]),
            (r"ab\/E894OSrUjap0KPCYnYh5iF7ZTawspYDuXPEiSoGE", &[]),
            ("ab/E894OSrUjap0KPCYnYh5iF7ZTawspYDuXPEiSoGE", &[]),
            ("E894OSrUjap0KPCYnYh5iF7ZTawspYDuXPEiSoGE+cd", &[]),
            ("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA", &[]),
            ("", &[]),
        ];
        for (input, expected) in cases {
            assert_eq!(results_secret(input), expected.to_vec(), "input {input:?}");
        }
    }
}
