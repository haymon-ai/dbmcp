//! ISO 7064 check-digit algorithms shared by validators.

/// ISO 7064 Mod 11, 10 check digit for `digits` (each `0-9`).
pub(crate) fn mod11_10_check_digit(digits: &[u32]) -> u32 {
    let mut product: u32 = 10;
    for d in digits {
        let mut total = (d + product) % 10;
        if total == 0 {
            total = 10;
        }
        product = (total * 2) % 11;
    }
    (11 - product) % 10
}
