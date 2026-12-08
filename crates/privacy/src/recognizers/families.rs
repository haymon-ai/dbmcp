//! Generic context words shared by the members of one entity family.
//!
//! A generic word fits every member of the family, so it boosts all of them
//! the same; a tie then gives the family's neutral label. Country cues stay
//! with each member (`Recognizer::with_cues`).

/// Generic context words of the `PASSPORT` family.
pub(crate) const PASSPORT_CONTEXT: &[&str] = &["passport", "travel", "document"];

/// Generic context words of the `BANK_ACCOUNT` family.
pub(crate) const BANK_ACCOUNT_CONTEXT: &[&str] = &[
    "bank account",
    "account number",
    "account no",
    "acct",
    "bank",
    "iban",
    "savings",
    "debit",
];

/// Generic context words of US routing numbers in the `BANK_CODE` family.
pub(crate) const ROUTING_CONTEXT: &[&str] = &["aba", "routing", "abarouting", "bankrouting"];
