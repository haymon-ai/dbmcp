//! `API_KEY` recognizer (5 fixed-format providers + keyword-gated AWS secret).
//!
//! Named providers only: there is no generic high-entropy fallback.

use crate::recognizers::prelude::*;

/// Build the strongly-anchored `API_KEY` recognizer.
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

/// Spaced forms match column names, JSON keys, prose, and snake case or
/// camelCase text such as `AWS_SECRET_ACCESS_KEY=…` or `aws.secretKey=…`;
/// glued forms match all-lowercase column names and text.
const AWS_SECRET_CONTEXT: &[&str] = &[
    "secretaccesskey",
    "secret access key",
    "awssecretkey",
    "secretkey",
    "secret key",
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
    use crate::recognizers::testing::assert_cases;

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
        assert_cases(&api_key_strong(), cases);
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
        assert_cases(&api_key_aws_secret(), cases);
    }
}
