//! US ABA routing-number checksum validator.

use super::prelude::*;

pub(super) fn validate(candidate: &str) -> ValidationOutcome {
    let Some(d) = collect_digits::<9>(candidate) else {
        return ValidationOutcome::Invalid;
    };
    let weights = [3u32, 7, 1, 3, 7, 1, 3, 7, 1];
    let sum: u32 = d.iter().zip(weights).map(|(x, w)| x * w).sum();
    ValidationOutcome::from_bool(sum.is_multiple_of(10))
}
