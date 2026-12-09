//! Generic context words shared by the members of one entity family.
//!
//! A context word boosts every member of the family the same; a tie then gives
//! the family's neutral label. Country cues stay with each member
//! (`Recognizer::with_cues`) and only add to a context word, or support a
//! match together with a weak context word (`Recognizer::with_weak_context`).
//! A cue that names the entity itself (`checking`, `hmpo`) is a context word as well.

/// Generic context words of the `PASSPORT` family.
pub(crate) const PASSPORT_CONTEXT: &[&str] = &["passport", "travel", "document", "hmpo"];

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
    "checking",
    "current account",
    "building society",
];

/// Weak context words of the `BANK_ACCOUNT` family: too common to support a match without a country cue.
pub(crate) const BANK_ACCOUNT_WEAK_CONTEXT: &[&str] = &["account"];
