//! JWT header structural validator (signature NOT verified).

use base64::Engine;
use serde::Deserialize;

use super::prelude::*;

#[derive(Deserialize)]
struct Header {
    alg: Option<String>,
}

pub(super) fn validate(candidate: &str) -> ValidationOutcome {
    let mut parts = candidate.split('.');
    let (Some(header), Some(_), Some(_), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return ValidationOutcome::Invalid;
    };
    let Ok(decoded) = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(header) else {
        return ValidationOutcome::Invalid;
    };
    let Ok(parsed) = serde_json::from_slice::<Header>(&decoded) else {
        return ValidationOutcome::Invalid;
    };
    ValidationOutcome::from_bool(parsed.alg.is_some())
}
